//! Device registry routes (#628): per-device pairing tokens.
//!
//! Protected (bearer — master or device token):
//! - `GET  /api/devices`              — list devices (NEVER token material)
//! - `POST /api/devices/pair`         — MASTER ONLY: mint a one-time claim code
//!   for a named device and an enrolment secret; the pairing URL carries
//!   `#claim=<code>&k=<secret>` instead of a raw token
//! - `POST /api/devices/me/approval-challenge` — a paired phone with an
//!   approval key gets a one-time nonce to sign (Face ID)
//! - `PATCH /api/devices/{id}`        — rename (master, or the device itself)
//! - `POST /api/devices/{id}/revoke`  — revoke (master, or the device itself);
//!   persisted immediately
//! - `POST /api/devices/{id}/watch-credential` — a paired phone (or the master
//!   token) mints a `voice_only` credential for ITS OWN watch: a separate
//!   device identity named "<phone name> Watch", 30-day expiry (a phone's
//!   mint is capped at 30 days; the master may choose 1 to 365), revocable
//!   like any device, accepted ONLY by the `/voice` socket. Returns the raw
//!   token once, plus the LAN gateway URL and certificate pin. Re-minting
//!   rotates (revokes the previous watch credential).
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
//!   appears; it is never echoed by any list endpoint. It is also the only way
//!   to enrol a phone's approval key.

use std::sync::Arc;
use std::time::Instant;

use axum::{
    body::Bytes,
    extract::{Extension, Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, patch, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};

use crate::device_registry::{DeviceView, APPROVAL_NONCE_TTL};
use crate::middleware::auth::AuthPrincipal;
use crate::routes::errors::ErrorResponse;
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
    /// Rides the pairing URL as `&k=`: the phone proves its approval key with
    /// it and never sends it.
    enrolment_secret: String,
}

#[derive(Serialize)]
struct ChallengeResponse {
    nonce: String,
    expires_at: String,
}

#[derive(Deserialize)]
struct RenameRequest {
    name: String,
}

#[derive(Deserialize)]
struct ClaimRequest {
    code: String,
    #[serde(default)]
    approval_key: Option<String>,
    #[serde(default)]
    approval_key_proof: Option<String>,
}

#[derive(Serialize)]
struct ClaimResponse {
    /// The freshly minted device bearer token. Shown ONCE — never stored in
    /// clear, never listed again.
    token: String,
    device: DeviceView,
    /// This hub's persisted install id (`instance_id.rs`): a UUID minted once,
    /// stable across restarts, different for every Mac. NOT a secret. A paired
    /// phone stores it with the pairing so it can tell "the same Mac" from "a
    /// different Mac" even when an address or a device id changes.
    hub_id: String,
    /// Whether this Mac now holds the phone's approval key.
    approval_key_enrolled: bool,
}

#[derive(Serialize)]
struct HubIdentityResponse {
    /// Same value `ClaimResponse.hub_id` carries; lets a phone paired before
    /// this field existed learn it without re-pairing.
    hub_id: String,
}

#[derive(Deserialize, Default)]
struct WatchCredentialRequest {
    /// Shared conversation to bind the credential to. Omitted = the watch
    /// claims the first `session_id` it opens.
    #[serde(default)]
    conversation_id: Option<String>,
}

#[derive(Serialize)]
struct WatchCredentialResponse {
    /// `wss://host:port` of the LAN voice gateway (path `/voice`).
    hub_url_lan: String,
    /// The `voice_only` bearer token. Shown ONCE; never listed again.
    voice_token: String,
    conversation_id: Option<String>,
    /// RFC 3339 expiry.
    expires_at: String,
    /// SHA-256 of the gateway's leaf certificate (colon-separated hex) for pinning.
    cert_sha256: String,
    device: DeviceView,
}

/// Who may mint a watch credential for device `target`: the master token, or
/// the device itself (a phone mints for ITS OWN watch only).
pub(crate) fn watch_mint_allowed(principal: &AuthPrincipal, target: &str) -> bool {
    match principal {
        AuthPrincipal::Master => true,
        AuthPrincipal::Device(id) => id == target,
    }
}

/// Longest watch credential a paired phone may mint for its own watch. The
/// master may still choose 1 to 365 days (`credential_ttl_days`).
pub(crate) const DEVICE_MINTED_WATCH_MAX_TTL_DAYS: i64 = 30;

/// The TTL, in days, for a watch credential minted by `principal`. A device
/// holds a weaker credential than the hub, so what it mints lives at most
/// [`DEVICE_MINTED_WATCH_MAX_TTL_DAYS`]; the master keeps the 1 to 365 clamp.
pub(crate) fn watch_credential_ttl_days(principal: &AuthPrincipal, configured: i64) -> i64 {
    match principal {
        AuthPrincipal::Master => configured.clamp(1, 365),
        AuthPrincipal::Device(_) => configured.clamp(1, DEVICE_MINTED_WATCH_MAX_TTL_DAYS),
    }
}

async fn mint_watch_credential(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<AuthPrincipal>,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Json<WatchCredentialResponse>, StatusCode> {
    if !watch_mint_allowed(&principal, &id) {
        return Err(StatusCode::FORBIDDEN);
    }
    let req: WatchCredentialRequest = if body.is_empty() {
        WatchCredentialRequest::default()
    } else {
        serde_json::from_slice(&body).map_err(|_| StatusCode::BAD_REQUEST)?
    };
    let conversation_id = match req.conversation_id.as_deref().map(str::trim) {
        Some("") | None => None,
        Some(c) => Some(
            // Same shape rule `/voice` enforces, so a bad id fails here, not later.
            crate::voice_gateway::authorize_session(None, Some(c))
                .map_err(|_| StatusCode::BAD_REQUEST)?,
        ),
    };
    let settings = crate::voice_gateway::settings();
    let facts =
        crate::voice_gateway::provisioning(&settings, &crate::voice_gateway::default_cert_dir())
            // Gateway off / no LAN host: nothing reachable to hand the watch.
            .map_err(|_| StatusCode::CONFLICT)?;
    let ttl_days = watch_credential_ttl_days(&principal, settings.credential_ttl_days);
    let ttl = chrono::Duration::days(ttl_days);
    let (voice_token, device) = state
        .device_registry
        .mint_voice_credential(&id, conversation_id.as_deref(), ttl, chrono::Utc::now())
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::NOT_FOUND)?;
    tracing::info!(
        target: "permagentd::voice_gateway",
        event = "watch_credential_minted",
        phone = id.as_str(),
        watch = device.id.as_str(),
        minted_by = match &principal {
            AuthPrincipal::Master => "master",
            AuthPrincipal::Device(_) => "device",
        },
        ttl_days,
        "watch credential minted (token not logged)"
    );
    Ok(Json(WatchCredentialResponse {
        hub_url_lan: facts.hub_url_lan,
        voice_token,
        conversation_id: device.conversation_id.clone(),
        expires_at: device.expires_at.clone().unwrap_or_default(),
        cert_sha256: facts.cert_sha256,
        device,
    }))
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
    let claim = state.device_registry.create_claim(name);
    Ok(Json(PairResponse {
        claim_code: claim.code,
        expires_at: claim.expires_at.to_rfc3339(),
        enrolment_secret: claim.secret,
    }))
}

/// A refusal is 403, never 404 or 405: the phone reads those as a Mac too old
/// to check approvals and would send the request unsigned.
async fn approval_challenge(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<AuthPrincipal>,
) -> Response {
    let nonce = match &principal {
        AuthPrincipal::Device(id) => state
            .device_registry
            .issue_approval_nonce(id, Instant::now()),
        AuthPrincipal::Master => None,
    };
    let Some(nonce) = nonce else {
        return ErrorResponse::coded(
            StatusCode::FORBIDDEN,
            "approval_key_missing",
            "Only a phone paired for Face ID can approve. Pair it again from your Mac.",
        )
        .into_response();
    };
    Json(ChallengeResponse {
        nonce,
        expires_at: (chrono::Utc::now() + APPROVAL_NONCE_TTL).to_rfc3339(),
    })
    .into_response()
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
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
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
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .map(Json)
        .ok_or(StatusCode::NOT_FOUND)
}

async fn claim(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ClaimRequest>,
) -> Result<Json<ClaimResponse>, StatusCode> {
    // Unknown and expired codes answer identically (404): no oracle for
    // whether a guessed code once existed.
    let approval = body
        .approval_key
        .as_deref()
        .zip(body.approval_key_proof.as_deref());
    state
        .device_registry
        .claim(&body.code, approval)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .map(|(token, device, approval_key_enrolled)| {
            Json(ClaimResponse {
                token,
                device,
                hub_id: permagent::instance_id::get_instance_id().to_string(),
                approval_key_enrolled,
            })
        })
        .ok_or(StatusCode::NOT_FOUND)
}

/// `GET /api/hub/identity` (bearer: master or device): which hub am I talking to.
async fn hub_identity() -> Json<HubIdentityResponse> {
    Json(HubIdentityResponse {
        hub_id: permagent::instance_id::get_instance_id().to_string(),
    })
}

/// Bearer-protected registry management (mounted under the auth middleware).
pub fn routes(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/api/hub/identity", get(hub_identity))
        .route("/api/devices", get(list_devices))
        .route("/api/devices/pair", post(create_pairing))
        .route(
            "/api/devices/me/push-token",
            post(super::media_push::register).delete(super::media_push::unregister),
        )
        .route(
            "/api/devices/me/approval-challenge",
            post(approval_challenge),
        )
        .route(
            "/api/devices/me/latest-conversation-alert",
            get(super::media_push::latest),
        )
        .route("/api/devices/{id}", patch(rename_device))
        .route("/api/devices/{id}/revoke", post(revoke_device))
        .route(
            "/api/devices/{id}/watch-credential",
            post(mint_watch_credential),
        )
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
    fn phone_mints_only_for_itself_master_for_anyone() {
        let phone = AuthPrincipal::Device("phone-1".into());
        assert!(watch_mint_allowed(&phone, "phone-1"));
        assert!(!watch_mint_allowed(&phone, "phone-2"));
        assert!(watch_mint_allowed(&AuthPrincipal::Master, "phone-2"));
    }

    #[test]
    fn device_minted_watch_credentials_are_capped_at_30_days() {
        let phone = AuthPrincipal::Device("phone-1".into());
        for (configured, device, master) in [
            (-5, 1, 1),
            (0, 1, 1),
            (7, 7, 7),
            (30, 30, 30),
            (31, 30, 31),
            (90, 30, 90),
            (365, 30, 365),
            (10_000, 30, 365),
        ] {
            assert_eq!(
                watch_credential_ttl_days(&phone, configured),
                device,
                "device {configured}"
            );
            assert_eq!(
                watch_credential_ttl_days(&AuthPrincipal::Master, configured),
                master,
                "master {configured}"
            );
        }
    }

    #[test]
    fn device_view_lists_scope_without_token_material() {
        let dir = tempfile::tempdir().unwrap();
        let reg = crate::device_registry::DeviceRegistry::load(dir.path().join("d.json"));
        let (_t, phone) = reg.pair("Phone").unwrap();
        let (tok, _w) = reg
            .mint_voice_credential(
                &phone.id,
                Some("c1"),
                chrono::Duration::days(30),
                chrono::Utc::now(),
            )
            .unwrap()
            .expect("phone may mint");
        let listed = serde_json::to_string(&reg.list()).unwrap();
        assert!(listed.contains("\"scope\":\"voice_only\""));
        assert!(listed.contains("\"scope\":\"full\""));
        assert!(!listed.contains(&tok));
        assert!(!listed.contains("token_hash"));
        let _ = crate::device_registry::DeviceScope::VoiceOnly;
    }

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

    /// F2 (QA 2026-11-06 Area 6): a device token keeps the access the phone app
    /// uses but can neither mint devices nor touch another device; the master
    /// can; a device may revoke itself. Since the 2026-12-22 device route list it
    /// can neither list nor rename devices, itself included: the app does neither.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn device_tokens_cannot_pair_or_revoke_other_devices() {
        crate::test_support::test_root();
        let state = AppState::new(true).await.unwrap();
        let master = state.daemon_token.clone().unwrap();
        let (token_a, a) = state.device_registry.pair("F2 test A").unwrap();
        let (token_b, b) = state.device_registry.pair("F2 test B").unwrap();
        let (_token_c, c) = state.device_registry.pair("F2 test C").unwrap();
        let app = crate::routes::configure(state.clone());
        let pair_body = Some(r#"{"name":"F2 planted"}"#);
        let rename_body = Some(r#"{"name":"renamed"}"#);

        // The phone's own reads still work; the device list is the Mac's.
        assert_eq!(
            call(&app, "GET", "/api/hub/identity", &token_a, None).await,
            StatusCode::OK
        );
        assert_eq!(
            call(&app, "GET", "/api/devices", &token_a, None).await,
            StatusCode::FORBIDDEN
        );

        // A device cannot mint, rename or revoke others (or probe unknown ids).
        assert_eq!(
            call(&app, "POST", "/api/devices/pair", &token_a, pair_body).await,
            StatusCode::FORBIDDEN
        );
        let revoke_b = format!("/api/devices/{}/revoke", b.id);
        assert_eq!(
            call(&app, "POST", &revoke_b, &token_a, None).await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            call(
                &app,
                "PATCH",
                &format!("/api/devices/{}", b.id),
                &token_a,
                rename_body
            )
            .await,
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
        assert_eq!(
            call(&app, "POST", &revoke_c, &master, None).await,
            StatusCode::OK
        );
        assert!(state.device_registry.get(&c.id).unwrap().revoked);

        // A device may revoke itself, not rename; afterwards its token is dead.
        assert_eq!(
            call(
                &app,
                "PATCH",
                &format!("/api/devices/{}", b.id),
                &token_b,
                rename_body
            )
            .await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            call(&app, "POST", &revoke_b, &token_b, None).await,
            StatusCode::OK
        );
        assert!(state.device_registry.get(&b.id).unwrap().revoked);
        assert_eq!(
            call(&app, "GET", "/api/devices", &token_b, None).await,
            StatusCode::UNAUTHORIZED
        );
        assert!(!state.device_registry.get(&a.id).unwrap().revoked);
    }

    /// Owner decision 2026-11-24: when a phone re-pairs with the SAME Mac, its OLD
    /// device entry is revoked with the OLD bearer token (proof of possession). The hub
    /// already lets a device revoke ITSELF and only itself, which is all that needs. This
    /// pins the properties the phone relies on: the new entry keeps working, nobody but the
    /// old token can retire the old entry, an id in a request body is never obeyed, and a
    /// repeat with the dead token is a plain 401 that changes nothing.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn an_old_device_entry_revokes_itself_and_leaves_its_replacement_working() {
        crate::test_support::test_root();
        let state = AppState::new(true).await.unwrap();
        let (old_token, old) = state
            .device_registry
            .pair("Capture re-pair: old entry")
            .unwrap();
        let (new_token, new) = state
            .device_registry
            .pair("Capture re-pair: new entry")
            .unwrap();
        let app = crate::routes::configure(state.clone());
        let revoke_old = format!("/api/devices/{}/revoke", old.id);
        let revoke_new = format!("/api/devices/{}/revoke", new.id);
        // A watch credential under each phone entry, to see the cascade.
        let now = chrono::Utc::now();
        let ttl = chrono::Duration::hours(1);
        let (old_watch, _) = state
            .device_registry
            .mint_voice_credential(&old.id, None, ttl, now)
            .unwrap()
            .expect("phone may mint");
        let (new_watch, _) = state
            .device_registry
            .mint_voice_credential(&new.id, None, ttl, now)
            .unwrap()
            .expect("phone may mint");

        // The adversarial case: the OLD token tries to revoke the NEW entry's id (403, and
        // nothing changes). Only a device may retire itself.
        assert_eq!(
            call(&app, "POST", &revoke_new, &old_token, None).await,
            StatusCode::FORBIDDEN
        );
        assert!(!state.device_registry.get(&new.id).unwrap().revoked);

        // The NEW token is another device: it cannot retire the old entry (403).
        assert_eq!(
            call(&app, "POST", &revoke_old, &new_token, None).await,
            StatusCode::FORBIDDEN
        );
        assert!(!state.device_registry.get(&old.id).unwrap().revoked);

        // The OLD token revokes itself. A body naming the OTHER device is ignored: the hub
        // revokes only the id in the path, and only when it is the caller's own.
        let body = format!(r#"{{"id":"{}","device_id":"{}"}}"#, new.id, new.id);
        assert_eq!(
            call(&app, "POST", &revoke_old, &old_token, Some(body.as_str())).await,
            StatusCode::OK
        );
        assert!(state.device_registry.get(&old.id).unwrap().revoked);
        assert!(
            !state.device_registry.get(&new.id).unwrap().revoked,
            "the replacement is untouched"
        );

        // The old token is dead; the new one still works.
        assert_eq!(
            call(&app, "GET", "/api/devices", &old_token, None).await,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            call(&app, "GET", "/api/hub/identity", &new_token, None).await,
            StatusCode::OK
        );

        // The old entry's watch credential died with it; the new entry's still verifies.
        assert!(state
            .device_registry
            .verify_voice(&old_watch, chrono::Utc::now())
            .is_none());
        assert!(state
            .device_registry
            .verify_voice(&new_watch, chrono::Utc::now())
            .is_some());

        // Repeating the call with the dead token is a plain 401 and changes nothing.
        assert_eq!(
            call(&app, "POST", &revoke_old, &old_token, None).await,
            StatusCode::UNAUTHORIZED
        );
        assert!(!state.device_registry.get(&new.id).unwrap().revoked);
    }
}
