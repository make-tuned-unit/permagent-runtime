//! Emits activity events to the daemon bus.
//!
//! Frontend surfaces (browser, terminal, file viewer, project picker) call
//! `emit_activity` instead of POSTing to the daemon directly. This centralizes
//! auth token management, event construction, and session context in one place.
//! Rust itself uses `send_activity`: the commands of a terminal come from
//! `shell_marks.rs`.

use serde::{Deserialize, Serialize};

fn read_daemon_token() -> Option<String> {
    crate::daemon::read_daemon_token().ok()
}

#[derive(Serialize)]
struct EmitPayload {
    event_id: String,
    event_type: String,
    source_surface: String,
    timestamp: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    project_id: Option<String>,
    payload: serde_json::Value,
    tier: String,
}

#[derive(Deserialize, Serialize)]
pub struct EmitResult {
    pub accepted: bool,
    #[serde(default)]
    pub event_id: String,
    #[serde(default)]
    pub error: Option<String>,
}

#[tauri::command(rename_all = "snake_case")]
pub async fn emit_activity(
    event_type: String,
    source_surface: String,
    payload: serde_json::Value,
    session_id: Option<String>,
    project_id: Option<String>,
) -> Result<EmitResult, String> {
    send_activity(event_type, source_surface, payload, session_id, project_id).await
}

pub async fn send_activity(
    event_type: String,
    source_surface: String,
    payload: serde_json::Value,
    session_id: Option<String>,
    project_id: Option<String>,
) -> Result<EmitResult, String> {
    let token = read_daemon_token().ok_or("failed to read daemon token")?;

    let event = EmitPayload {
        event_id: uuid::Uuid::new_v4().to_string(),
        event_type,
        source_surface,
        timestamp: chrono::Utc::now().to_rfc3339(),
        session_id,
        project_id,
        payload,
        tier: "ephemeral".to_string(),
    };

    // Loopback, with the daemon token: never through an environment proxy.
    let client = crate::daemon::daemon_client(None)?;
    let resp = client
        .post(crate::runtime_target::target().url("/activity/emit"))
        .bearer_auth(&token)
        .json(&event)
        .send()
        .await
        .map_err(|e| format!("daemon request failed: {e}"))?;

    if resp.status().is_success() {
        let result: EmitResult = resp
            .json()
            .await
            .map_err(|e| format!("invalid response: {e}"))?;
        Ok(result)
    } else {
        let status = resp.status().as_u16();
        let body = resp.text().await.unwrap_or_default();
        Err(format!("daemon returned {status}: {body}"))
    }
}
