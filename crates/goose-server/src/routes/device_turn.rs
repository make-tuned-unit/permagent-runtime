//! A paired device's typed chat: what its message may carry, what needs Face ID
//! first, and which chat it saw. Contract:
//! `docs/design/PAIRED_DEVICE_ACCESS_AND_FACE_ID_2026-12-22.md`, "Typed chat"
//! and "Where the two sides must agree". The tool limits of the turn itself are
//! `permagent::security::owner_gate`.

use axum::http::StatusCode;
use permagent::conversation::message::{Message, MessageContent};
use permagent::security::owner_gate;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::routes::errors::ErrorResponse;

/// One blocked call the owner approved with Face ID.
#[derive(Debug, Clone, Deserialize, Serialize, utoipa::ToSchema)]
pub struct ApprovedAction {
    pub id: String,
    pub sha256: String,
}

/// Who is sending, when it is not the Mac's own app.
pub(super) struct Device {
    pub(super) id: String,
    /// The request carried a Face ID proof.
    pub(super) proved: bool,
}

pub(super) fn face_id_required(message: &str) -> ErrorResponse {
    ErrorResponse::coded(
        StatusCode::PRECONDITION_REQUIRED,
        "face_id_required",
        message,
    )
}

pub(super) fn chat_on_mac_only() -> ErrorResponse {
    ErrorResponse::coded(
        StatusCode::FORBIDDEN,
        "chat_on_mac_only",
        "Continue this chat on your Mac.",
    )
}

pub(super) fn approval_expired() -> ErrorResponse {
    ErrorResponse::coded(
        StatusCode::CONFLICT,
        "approval_expired",
        "That approval is no longer valid. Ask again.",
    )
}

pub(super) fn chat_moved() -> ErrorResponse {
    ErrorResponse::coded(
        StatusCode::CONFLICT,
        "chat_moved",
        "This chat changed on your Mac. Check it, then send again.",
    )
}

/// Installed phones match on the sentence, so it stays as it was.
pub(super) fn busy() -> ErrorResponse {
    ErrorResponse::coded(
        StatusCode::BAD_REQUEST,
        "busy",
        "Session already has an active request. Cancel it first.",
    )
}

/// The message as the Mac takes it: the device's plain text and pictures and
/// nothing else, as the user, visible, under an id of the Mac's choosing.
pub(super) fn rebuild(sent: &Message) -> Result<Message, ErrorResponse> {
    let mut message = Message::user().with_id(format!("msg_{}", uuid::Uuid::new_v4()));
    for content in &sent.content {
        message = match content {
            MessageContent::Text(text) => {
                message.with_text(owner_gate::drop_stray_selectors(&text.text))
            }
            MessageContent::Image(image) => {
                message.with_image(image.data.clone(), image.mime_type.clone())
            }
            _ => {
                return Err(ErrorResponse::bad_request(
                    "From a paired device you can only send text and pictures.",
                ))
            }
        };
    }
    Ok(message)
}

/// An opaque value over everything stored in a chat, as a device's reply saw
/// it: for each message in order its id, role, content and the three flags.
/// Titles and token counts are not in it.
pub(crate) fn chat_state(messages: &[Message]) -> String {
    let covered: Vec<Value> = messages
        .iter()
        .map(|m| {
            serde_json::json!([
                m.id,
                m.role,
                m.content,
                m.metadata.user_visible,
                m.metadata.agent_visible,
                m.metadata.from_device,
            ])
        })
        .collect();
    let mut hash = Sha256::new();
    hash.update(canonical(&Value::Array(covered)).as_bytes());
    hex::encode(hash.finalize())
}

/// JSON with every object's keys sorted: content holds maps whose order is not
/// the same from one read to the next.
fn canonical(value: &Value) -> String {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let fields: Vec<String> = keys
                .into_iter()
                .map(|k| format!("{}:{}", Value::String(k.clone()), canonical(&map[k])))
                .collect();
            format!("{{{}}}", fields.join(","))
        }
        Value::Array(items) => {
            let items: Vec<String> = items.iter().map(canonical).collect();
            format!("[{}]", items.join(","))
        }
        other => other.to_string(),
    }
}
