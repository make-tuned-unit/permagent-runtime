use anyhow::{ensure, Context, Result};
use permagent::conversation::message::Message;
use permagent_daemon::state::AppState;
use reqwest::RequestBuilder;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

use permagent_daemon as daemon;

#[path = "phone.rs"]
pub mod phone;

pub async fn private_response(response: RequestBuilder) -> Result<Value> {
    let response = response.send().await?.error_for_status()?;
    ensure!(
        response
            .headers()
            .get("x-permagent-private-media")
            .is_some_and(|v| v == "1"),
        "the hub did not acknowledge private media"
    );
    Ok(response.json().await?)
}

/// A turn from a phone with Face ID: it may queue a download, and says which
/// chat it saw.
pub async fn send_turn(
    request: RequestBuilder,
    device: &str,
    state: &Arc<AppState>,
    session: &str,
    text: &str,
    history: RequestBuilder,
) -> Result<String> {
    let id = uuid::Uuid::now_v7().to_string();
    let seen = history
        .try_clone()
        .context("a history request that can be sent twice")?
        .send()
        .await?
        .error_for_status()?;
    let chat_state = seen.headers()["x-permagent-chat-state"].to_str()?;
    let body = serde_json::to_vec(&json!({"request_id":id,
        "user_message":Message::user().with_text(text), "chat_state":chat_state}))?;
    let app = daemon::routes::configure(state.clone());
    let path = format!("/sessions/{session}/private-media/reply");
    let mut request = request.header("content-type", "application/json");
    for (name, value) in phone::sign(&app, device, "POST", &path, &body).await {
        request = request.header(name, value);
    }
    let ack = request.body(body).send().await?.error_for_status()?;
    ensure!(
        ack.json::<Value>().await?["request_id"] == id,
        "unexpected turn acknowledgement"
    );
    let bus = state.get_or_create_event_bus(session).await;
    tokio::time::timeout(Duration::from_secs(190), async {
        while bus.active_request_ids().await.contains(&id) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await?;
    let transcript = private_response(history).await?;
    let last = transcript["conversation"]
        .as_array()
        .and_then(|m| m.last())
        .context("empty transcript")?;
    ensure!(last["role"] == "assistant", "missing assistant reply");
    Ok(serde_json::from_value::<Message>(last.clone())?.as_concat_text())
}
