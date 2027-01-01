//! Captures synced from the phone (iOS Share Extension).
//!
//! Endpoints (bearer: master or a paired device; revoked devices and
//! `voice_only` credentials never get past the auth middleware):
//!   POST /api/captures — store one capture, idempotent on `idempotency_key`
//!   GET  /api/captures — list, newest received first, with filters
//!
//! A capture is saved material, never a command. The hub validates it, stores
//! it, and does nothing else: no server-side fetch of the URL, no model call, no
//! task. `user_note`/`intent` are the owner's words; `shared_text`/`quoted_text`
//! and the URLs are someone else's and stay in their own fields (see
//! [`permagent::captures`]). Route class: an unmatched POST is `Mutate`, a GET is
//! `Read` (`auth_audit::classify`), so every write is audited.
//!
//! Responses to POST:
//!   201 {"status":"created","capture":{…}}      first time this key is seen
//!   200 {"status":"duplicate","capture":{…}}    same key, same content: a retry
//!   409                                         same key, different content
//!   400                                         invalid field (message names it)
//!   413                                         body larger than 256 KiB

use crate::middleware::auth::AuthPrincipal;
use crate::routes::errors::ErrorResponse;
use crate::state::AppState;
use axum::{
    extract::{DefaultBodyLimit, Extension, Query, State},
    http::StatusCode,
    routing::get,
    Json, Router,
};
use permagent::captures::{self, CaptureFilter, CaptureList, IncomingCapture, InsertOutcome};
use serde_json::{json, Value};
use std::sync::Arc;

/// A real capture is a few KiB; the biggest legal one is about 35 KiB. This is
/// the HTTP-level ceiling, checked before any JSON parsing.
pub(crate) const MAX_BODY_BYTES: usize = 256 * 1024;

fn principal_id(principal: &AuthPrincipal) -> String {
    match principal {
        AuthPrincipal::Master => "master".to_string(),
        AuthPrincipal::Device(id) => id.clone(),
    }
}

async fn create_capture_handler(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<AuthPrincipal>,
    Json(incoming): Json<IncomingCapture>,
) -> Result<(StatusCode, Json<Value>), ErrorResponse> {
    let new = captures::validate(incoming).map_err(|e| ErrorResponse::bad_request(e.0))?;
    let pool = state
        .session_manager()
        .pool_clone()
        .await
        .map_err(|e| ErrorResponse::internal(e.to_string()))?;
    match captures::insert_capture(&pool, &principal_id(&principal), &new)
        .await
        .map_err(ErrorResponse::internal)?
    {
        InsertOutcome::Created(capture) => Ok((
            StatusCode::CREATED,
            Json(json!({ "status": "created", "capture": capture })),
        )),
        InsertOutcome::Duplicate(capture) => Ok((
            StatusCode::OK,
            Json(json!({ "status": "duplicate", "capture": capture })),
        )),
        InsertOutcome::Conflict => Err(ErrorResponse::conflict(
            "a capture with this idempotency_key already exists with different content",
        )),
    }
}

async fn list_captures_handler(
    State(state): State<Arc<AppState>>,
    Query(filter): Query<CaptureFilter>,
) -> Result<Json<CaptureList>, ErrorResponse> {
    let pool = state
        .session_manager()
        .pool_clone()
        .await
        .map_err(|e| ErrorResponse::internal(e.to_string()))?;
    let list = captures::list_captures(&pool, &filter)
        .await
        .map_err(ErrorResponse::internal)?;
    Ok(Json(list))
}

pub fn routes(state: Arc<AppState>) -> Router {
    Router::new()
        .route(
            "/api/captures",
            get(list_captures_handler).post(create_capture_handler),
        )
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(state)
}
