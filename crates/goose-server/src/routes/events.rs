//! WebSocket endpoint at GET /events for the Permagent event bus.
//!
//! Upgrades to WebSocket, streams all [`PermagentEvent`]s as JSON.
//! Supports event replay via `{"resume_from": "<event_id>"}` on connect.
//!
//! Replay honesty (#770 follow-up): every frame re-delivered from the replay
//! buffer — the full-buffer backfill on a plain connect AND the `resume_from`
//! replay — is stamped `"replayed": true` server-side (`into_replayed`), so
//! clients can tell history from a live instruction without inferring it from
//! timestamps. Live frames omit the field entirely (byte-identical to the
//! pre-marker wire). What gets buffered/replayed is unchanged — frames are
//! only *marked*.

use axum::{
    extract::ws::{Message, WebSocket, WebSocketUpgrade},
    extract::{Query, State},
    http::HeaderMap,
    response::IntoResponse,
    routing::get,
    Router,
};
use futures::{SinkExt, StreamExt};
use permagent::events;
use std::sync::Arc;
use tracing::{debug, warn};

use crate::middleware::auth::{
    audit_events_upgrade, authenticate_stream_token, bearer_token, AuthPrincipal, StreamPrincipal,
    TokenQuery,
};

pub fn routes(state: Arc<crate::state::AppState>) -> Router {
    // The event bus itself is global; AppState is needed only to validate the
    // daemon token on upgrade.
    Router::new()
        .route("/events", get(ws_handler))
        .with_state(state)
}

/// Token-gated upgrade (C2 launch audit): the bus carries live agent/session
/// activity, so the upgrade requires the daemon token — via the bearer header
/// (native clients: the CLI's `activity tail`) or `?token=` (browser
/// `WebSocket` cannot set headers). Validated fail-closed and constant-time
/// (`middleware::auth`) BEFORE the upgrade completes: without a valid token
/// the handshake gets 401/503 instead of 101.
async fn ws_handler(
    State(state): State<Arc<crate::state::AppState>>,
    Query(query): Query<TokenQuery>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<impl IntoResponse, axum::http::StatusCode> {
    let provided = bearer_token(&headers).or(query.token.as_deref());
    let admitted = authenticate_stream_token(&state, provided, query.token.as_deref());
    audit_events_upgrade(admitted.as_ref().map_err(|status| *status), provided).await;
    let device = match admitted? {
        StreamPrincipal::Long(AuthPrincipal::Device(id)) => Some(id),
        _ => None,
    };
    Ok(ws.on_upgrade(move |socket| async move {
        // Revocation is looked at first, so nothing published after it is sent.
        tokio::select! {
            biased;
            () = state.device_registry.until_revoked(device.as_deref()) => {}
            () = handle_socket(socket) => {}
        }
    }))
}

fn handle_client_control_message(text: &str) -> bool {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
        return false;
    };
    let Some(ack) = value.get("navigation_ack") else {
        return false;
    };
    let (Some(event_id), Some(accepted)) = (
        ack.get("event_id").and_then(serde_json::Value::as_str),
        ack.get("accepted").and_then(serde_json::Value::as_bool),
    ) else {
        return false;
    };
    events::acknowledge_app_navigation(event_id, accepted)
}

async fn handle_socket(socket: WebSocket) {
    // Marks a real UI as attached for as long as this socket lives, so the
    // browser/terminal bridges can refuse honestly when nothing is listening.
    // Dropped on every exit path, including a lost connection.
    let _ui_client = permagent::events::UiClientGuard::register();
    let (mut sender, mut receiver) = socket.split();

    debug!("WebSocket client connected to /events");

    // Wait briefly for an optional resume_from message from client.
    // If the client sends {"resume_from": "<id>"} within 500ms, replay from that point.
    let first_message =
        tokio::time::timeout(std::time::Duration::from_millis(500), receiver.next())
            .await
            .ok()
            .flatten();
    let resume_from = match first_message {
        Some(Ok(Message::Text(text))) => {
            if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&text) {
                if let Some(id) = parsed.get("resume_from").and_then(|v| v.as_str()) {
                    Some(id.to_string())
                } else {
                    // A fast app-navigation acknowledgement may be the first
                    // client frame after connection. Consume it here instead
                    // of silently dropping it during the resume handshake.
                    handle_client_control_message(&text);
                    None
                }
            } else {
                None
            }
        }
        _ => None,
    };

    // Handle replay
    if let Some(ref resume_id) = resume_from {
        match events::buffered_events_after(resume_id) {
            Some(replay_events) => {
                debug!(
                    "Replaying {} events after {}",
                    replay_events.len(),
                    resume_id
                );
                for event in replay_events {
                    // Buffer re-delivery → stamp the replay marker.
                    if let Ok(json) = serde_json::to_string(&event.into_replayed()) {
                        if sender.send(Message::Text(json.into())).await.is_err() {
                            return; // Client disconnected
                        }
                    }
                }
            }
            None => {
                // resume_from ID not in buffer — send gap notification
                let gap_msg = serde_json::json!({
                    "type": "resume_gap",
                    "message": "resume_from ID not found in buffer, streaming live only"
                });
                let _ = sender
                    .send(Message::Text(
                        serde_json::to_string(&gap_msg).unwrap().into(),
                    ))
                    .await;
            }
        }
    } else {
        // No resume requested — send all buffered events, each stamped as a
        // replay so the client never mistakes backfill for a live instruction.
        let buffered = events::buffered_events();
        for event in buffered {
            if let Ok(json) = serde_json::to_string(&event.into_replayed()) {
                if sender.send(Message::Text(json.into())).await.is_err() {
                    return;
                }
            }
        }
    }

    // Subscribe to live events
    let mut rx = events::subscribe();

    // Stream live events. Also listen for client disconnect via the receiver half.
    loop {
        tokio::select! {
            result = rx.recv() => {
                match result {
                    Ok(event) => {
                        if let Ok(json) = serde_json::to_string(&event) {
                            if sender.send(Message::Text(json.into())).await.is_err() {
                                break; // Client disconnected
                            }
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                        warn!("WebSocket client lagged, missed {} events", n);
                        // Continue streaming — client can reconnect with resume_from
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        break; // Channel closed (shouldn't happen with global singleton)
                    }
                }
            }
            msg = receiver.next() => {
                match msg {
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(Message::Ping(data))) => {
                        let _ = sender.send(Message::Pong(data)).await;
                    }
                    Some(Ok(Message::Text(text))) => {
                        handle_client_control_message(&text);
                    }
                    _ => {} // Ignore unrecognized control messages
                }
            }
        }
    }

    debug!("WebSocket client disconnected from /events");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn navigation_ack_control_requires_exact_pending_id_and_boolean_result() {
        let event_id = uuid::Uuid::now_v7().to_string();
        let waiter = events::register_app_navigation_ack(&event_id).expect("unique request id");
        assert!(!handle_client_control_message(
            r#"{"navigation_ack":{"event_id":"wrong","accepted":true}}"#
        ));
        assert!(!handle_client_control_message(&format!(
            r#"{{"navigation_ack":{{"event_id":"{event_id}","accepted":"yes"}}}}"#
        )));
        assert!(handle_client_control_message(&format!(
            r#"{{"navigation_ack":{{"event_id":"{event_id}","accepted":true}}}}"#
        )));
        assert!(!handle_client_control_message(&format!(
            r#"{{"navigation_ack":{{"event_id":"{event_id}","accepted":true}}}}"#
        )));
        assert_eq!(
            waiter.wait(std::time::Duration::from_millis(5)).await,
            Some(true)
        );
        assert!(!handle_client_control_message(&format!(
            r#"{{"navigation_ack":{{"event_id":"{event_id}","accepted":true}}}}"#
        )));
    }
}
