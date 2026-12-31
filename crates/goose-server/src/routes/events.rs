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
use crate::middleware::loopback::is_direct_local_request;

pub fn routes(state: Arc<crate::state::AppState>) -> Router {
    // The event bus itself is global; AppState is needed only to validate the
    // daemon token on upgrade.
    Router::new()
        .route("/events", get(ws_handler))
        .with_state(state)
}

/// What a socket says about itself.
#[derive(serde::Deserialize)]
struct EventOptions {
    /// Browser requests have a waiting caller and are valid only once. Their
    /// dedicated sockets opt out of both history and unrelated live traffic.
    browser_bridge: Option<BrowserBridge>,
    /// `mac_app` from a window of the Mac's own app. A claim, not a proof:
    /// see [`is_mac_app`].
    client: Option<String>,
}

/// Whether a socket counts as the Mac's own app: it says so, holds the Mac's
/// own credential and is on this machine. A paired device is never believed,
/// and a socket that says nothing (the CLI, a browser tab) is not the app even
/// on the master token.
fn is_mac_app(client: Option<&str>, own_credential: bool, on_this_mac: bool) -> bool {
    client == Some("mac_app") && own_credential && on_this_mac
}

#[derive(Clone, Copy, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum BrowserBridge {
    Act,
    Content,
}

impl BrowserBridge {
    fn accepts(self, event: &events::PermagentEventType) -> bool {
        use events::PermagentEventType::*;
        match self {
            Self::Act => matches!(event, BrowserActRequested | BrowserSnapshotRequested),
            Self::Content => matches!(event, BrowserContentRequested),
        }
    }

    fn panel(self) -> events::BrowserPanel {
        match self {
            Self::Act => events::BrowserPanel::Act,
            Self::Content => events::BrowserPanel::Content,
        }
    }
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
    Query(options): Query<EventOptions>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
    request: axum::extract::Request,
) -> Result<impl IntoResponse, axum::http::StatusCode> {
    let on_this_mac = is_direct_local_request(&request);
    let provided = bearer_token(&headers).or(query.token.as_deref());
    let admitted = authenticate_stream_token(&state, provided, query.token.as_deref());
    audit_events_upgrade(admitted.as_ref().map_err(|status| *status), provided).await;
    let principal = admitted?;
    let scoped_by_master = query
        .token
        .as_deref()
        .is_some_and(|token| state.stream_tokens.minted_by_master(token));
    let mac_app = is_mac_app(
        options.client.as_deref(),
        super::voice::on_owner_credential(&principal, scoped_by_master),
        on_this_mac,
    );
    let device = match principal {
        StreamPrincipal::Long(AuthPrincipal::Device(id)) => Some(id),
        _ => None,
    };
    Ok(ws.on_upgrade(move |socket| async move {
        // Revocation is looked at first, so nothing published after it is sent.
        tokio::select! {
            biased;
            () = state.device_registry.until_revoked(device.as_deref()) => {}
            () = handle_socket(socket, options.browser_bridge, mac_app) => {}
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

async fn handle_socket(socket: WebSocket, browser_bridge: Option<BrowserBridge>, mac_app: bool) {
    // Subscribe before advertising a live browser. A request arriving during
    // the usual resume window must reach the bridge as a live frame.
    let live_browser = browser_bridge.map(|_| events::subscribe());
    let (mut sender, mut receiver) = socket.split();

    debug!("WebSocket client connected to /events");

    // Wait briefly for an optional resume_from message from client.
    // If the client sends {"resume_from": "<id>"} within 500ms, replay from that point.
    let first_message = if browser_bridge.is_some() {
        None
    } else {
        tokio::time::timeout(std::time::Duration::from_millis(500), receiver.next())
            .await
            .ok()
            .flatten()
    };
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
    } else if browser_bridge.is_none() {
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
    let mut rx = live_browser.unwrap_or_else(events::subscribe);

    // Counted only from here on, when a request sent now is heard live: one
    // that arrives as a replay is never acted on. Dropped on every exit path,
    // including a lost connection.
    let _mac_app =
        mac_app.then(|| events::MacAppGuard::register(browser_bridge.map(BrowserBridge::panel)));

    // Stream live events. Also listen for client disconnect via the receiver half.
    loop {
        tokio::select! {
            result = rx.recv() => {
                match result {
                    Ok(event) => {
                        if browser_bridge.is_some_and(|bridge| !bridge.accepts(&event.event_type)) {
                            continue;
                        }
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
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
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

    #[test]
    fn browser_streams_are_opt_in_and_disjoint() {
        use events::PermagentEventType::*;
        for (url, expected) in [
            ("/events?token=fixture", None),
            (
                "/events?token=fixture&browser_bridge=act",
                Some([true, true, false, false]),
            ),
            (
                "/events?browser_bridge=content&token=fixture",
                Some([false, false, true, false]),
            ),
        ] {
            let Query(options) =
                Query::<EventOptions>::try_from_uri(&url.parse().unwrap()).unwrap();
            assert_eq!(
                options.browser_bridge.map(|bridge| {
                    [
                        BrowserActRequested,
                        BrowserSnapshotRequested,
                        BrowserContentRequested,
                        BrowserNavigateRequested,
                    ]
                    .map(|event| bridge.accepts(&event))
                }),
                expected
            );
        }
    }

    /// What each socket may count as goes through the real route in
    /// `tests/browser_presence.rs`; this is the rule for the tailnet case, which
    /// a loopback test client cannot produce.
    #[test]
    fn only_the_macs_own_app_on_this_mac_counts() {
        assert!(is_mac_app(Some("mac_app"), true, true));
        assert!(!is_mac_app(Some("mac_app"), false, true));
        assert!(!is_mac_app(Some("mac_app"), true, false));
        assert!(!is_mac_app(None, true, true));
        assert!(!is_mac_app(Some("ios_app"), true, true));
    }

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
