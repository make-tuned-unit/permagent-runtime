//! Device registry routes (#628): per-device pairing tokens.
//!
//! Protected (bearer — master or device token):
//! - `GET  /api/devices`              — list devices (NEVER token material)
//! - `POST /api/devices/pair`         — MASTER ONLY: mint a one-time claim code
//!   for a named device; the pairing URL carries `#claim=<code>` instead of a
//!   raw token
//! - `PATCH /api/devices/{id}`        — rename (master, or the device itself)
//! - `POST /api/devices/{id}/revoke`  — revoke (master, or the device itself);
//!   persisted immediately
//!
//! Authority (2026-11-06, QA flow-tests Area 6 / SUMMARY #4, fix F2): a paired
//! device token used to hold master-equivalent rights over this registry — a
//! lost phone could mint a durable new device and revoke the user's others.
//! Only the master token (the hub's own app) may now pair or touch another
//! device; a device may still rename or revoke ITSELF (a phone "unpair").
//!
//! Public:
//! - `POST /pair/claim` — exchange a claim code for a fresh device token. The
//!   claiming companion holds no credential yet, so this endpoint cannot be
//!   bearer-protected; safety comes from the code being 128-bit random,
//!   single-use, and short-lived (10 min), plus the origin guard that fronts
//!   every route. The response is the ONE place a device token value ever
//!   appears; it is never echoed by any list endpoint.

use std::sync::Arc;

use axum::{
    extract::{Extension, Path, State},
    http::StatusCode,
    routing::{get, patch, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};

use crate::device_registry::DeviceView;
use crate::middleware::auth::AuthPrincipal;
use crate::state::AppState;

/// May `principal` manage device `target_id` (rename/revoke)? The master may
/// manage any device; a device only itself. A device naming any other id —
/// known or not — gets 403 before any lookup, so it learns nothing about
/// which ids exist.
fn may_manage(principal: &AuthPrincipal, target_id: &str) -> Result<(), StatusCode> {
    match principal {
        AuthPrincipal::Master => Ok(()),
        AuthPrincipal::Device(own) if own == target_id => Ok(()),
        AuthPrincipal::Device(_) => Err(StatusCode::FORBIDDEN),
    }
}

#[derive(Deserialize)]
struct PairRequest {
    name: String,
}

#[derive(Serialize)]
struct PairResponse {
    /// One-time claim code — rides the pairing URL as `#claim=<code>`.
    claim_code: String,
    /// RFC 3339 expiry of the code.
    expires_at: String,
}

#[derive(Deserialize)]
struct RenameRequest {
    name: String,
}

#[derive(Deserialize)]
struct ClaimRequest {
    code: String,
}

#[derive(Serialize)]
struct ClaimResponse {
    /// The freshly minted device bearer token. Shown ONCE — never stored in
    /// clear, never listed again.
    token: String,
    device: DeviceView,
}

async fn list_devices(State(state): State<Arc<AppState>>) -> Json<Vec<DeviceView>> {
    Json(state.device_registry.list())
}

async fn create_pairing(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<AuthPrincipal>,
    Json(body): Json<PairRequest>,
) -> Result<Json<PairResponse>, StatusCode> {
    // Minting a new credential is the hub owner's act alone (F2).
    if principal != AuthPrincipal::Master {
        return Err(StatusCode::FORBIDDEN);
    }
    let name = body.name.trim();
    if name.is_empty() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let (claim_code, expires_at) = state.device_registry.create_claim(name);
    Ok(Json(PairResponse {
        claim_code,
        expires_at: expires_at.to_rfc3339(),
    }))
}

async fn rename_device(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<AuthPrincipal>,
    Path(id): Path<String>,
    Json(body): Json<RenameRequest>,
) -> Result<Json<DeviceView>, StatusCode> {
    may_manage(&principal, &id)?;
    let name = body.name.trim();
    if name.is_empty() {
        return Err(StatusCode::BAD_REQUEST);
    }
    state
        .device_registry
        .rename(&id, name)
        .map(Json)
        .ok_or(StatusCode::NOT_FOUND)
}

async fn revoke_device(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<AuthPrincipal>,
    Path(id): Path<String>,
) -> Result<Json<DeviceView>, StatusCode> {
    may_manage(&principal, &id)?;
    state
        .device_registry
        .revoke(&id)
        .map(Json)
        .ok_or(StatusCode::NOT_FOUND)
}

async fn claim(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ClaimRequest>,
) -> Result<Json<ClaimResponse>, StatusCode> {
    // Unknown and expired codes answer identically (404): no oracle for
    // whether a guessed code once existed.
    state
        .device_registry
        .claim(&body.code)
        .map(|(token, device)| Json(ClaimResponse { token, device }))
        .ok_or(StatusCode::NOT_FOUND)
}

/// Bearer-protected registry management (mounted under the auth middleware).
pub fn routes(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/api/devices", get(list_devices))
        .route("/api/devices/pair", post(create_pairing))
        .route("/api/devices/{id}", patch(rename_device))
        .route("/api/devices/{id}/revoke", post(revoke_device))
        .with_state(state)
}

/// The public claim exchange (the claiming device has no credential yet).
pub fn public_routes(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/pair/claim", post(claim))
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use serial_test::serial;
    use tower::ServiceExt;

    use super::*;

    #[test]
    fn may_manage_master_any_device_self_only() {
        assert_eq!(may_manage(&AuthPrincipal::Master, "x"), Ok(()));
        assert_eq!(may_manage(&AuthPrincipal::Device("a".into()), "a"), Ok(()));
        assert_eq!(
            may_manage(&AuthPrincipal::Device("a".into()), "b"),
            Err(StatusCode::FORBIDDEN)
        );
    }

    async fn call(
        app: &Router,
        method: &str,
        uri: &str,
        token: &str,
        body: Option<&str>,
    ) -> StatusCode {
        let builder = Request::builder()
            .uri(uri)
            .method(method)
            .header("authorization", format!("Bearer {token}"));
        let req = match body {
            Some(b) => builder
                .header("content-type", "application/json")
                .body(Body::from(b.to_string())),
            None => builder.body(Body::empty()),
        }
        .unwrap();
        app.clone().oneshot(req).await.unwrap().status()
    }

    /// F2 (QA 2026-11-06 Area 6): a device token keeps ordinary access but can
    /// neither mint devices nor touch another device; the master can; a device
    /// may revoke itself.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn device_tokens_cannot_pair_or_revoke_other_devices() {
        crate::test_support::test_root();
        let state = AppState::new(true).await.unwrap();
        let master = state.daemon_token.clone().unwrap();
        let (token_a, a) = state.device_registry.pair("F2 test A");
        let (token_b, b) = state.device_registry.pair("F2 test B");
        let (_token_c, c) = state.device_registry.pair("F2 test C");
        let app = crate::routes::configure(state.clone());
        let pair_body = Some(r#"{"name":"F2 planted"}"#);
        let rename_body = Some(r#"{"name":"renamed"}"#);

        // Ordinary read access still works for a device.
        assert_eq!(call(&app, "GET", "/api/devices", &token_a, None).await, StatusCode::OK);

        // A device cannot mint, rename or revoke others (or probe unknown ids).
        assert_eq!(
            call(&app, "POST", "/api/devices/pair", &token_a, pair_body).await,
            StatusCode::FORBIDDEN
        );
        let revoke_b = format!("/api/devices/{}/revoke", b.id);
        assert_eq!(call(&app, "POST", &revoke_b, &token_a, None).await, StatusCode::FORBIDDEN);
        assert_eq!(
            call(&app, "PATCH", &format!("/api/devices/{}", b.id), &token_a, rename_body).await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            call(&app, "POST", "/api/devices/nope/revoke", &token_a, None).await,
            StatusCode::FORBIDDEN
        );
        assert!(!state.device_registry.get(&b.id).unwrap().revoked);

        // The master can pair and revoke any device.
        assert_eq!(
            call(&app, "POST", "/api/devices/pair", &master, pair_body).await,
            StatusCode::OK
        );
        let revoke_c = format!("/api/devices/{}/revoke", c.id);
        assert_eq!(call(&app, "POST", &revoke_c, &master, None).await, StatusCode::OK);
        assert!(state.device_registry.get(&c.id).unwrap().revoked);

        // A device may rename and revoke itself; afterwards its token is dead.
        assert_eq!(
            call(&app, "PATCH", &format!("/api/devices/{}", b.id), &token_b, rename_body).await,
            StatusCode::OK
        );
        assert_eq!(call(&app, "POST", &revoke_b, &token_b, None).await, StatusCode::OK);
        assert!(state.device_registry.get(&b.id).unwrap().revoked);
        assert_eq!(
            call(&app, "GET", "/api/devices", &token_b, None).await,
            StatusCode::UNAUTHORIZED
        );
        assert!(!state.device_registry.get(&a.id).unwrap().revoked);
    }
}
