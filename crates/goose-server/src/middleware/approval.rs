//! Face ID the Mac can check: the phone signs a request, the Mac verifies it.
//! Contract, to the byte: `docs/design/PAIRED_DEVICE_ACCESS_AND_FACE_ID_2026-12-22.md`,
//! Part 2. The phone's half is `ApprovalProof.swift`; both sides check
//! `PermagentMobileTests/Fixtures/approval_proof_vector.json`.
//!
//! The check runs inside the authentication middlewares (`auth.rs`), straight
//! after the device route list, so a router that authenticates cannot forget it.

use std::time::Instant;

use axum::{
    body::{to_bytes, Body},
    extract::{Extension, MatchedPath, OriginalUri, Request},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use hmac::{Hmac, KeyInit, Mac};
use p256::ecdsa::{signature::Verifier, Signature, VerifyingKey};
use sha2::{Digest, Sha256};

use crate::middleware::auth::{is_mac_app, AuthPrincipal};
use crate::routes::errors::ErrorResponse;
use crate::routes::{captures, dictation, session_events};
use crate::state::AppState;

pub const NONCE_HEADER: &str = "x-permagent-approval-nonce";
pub const SIGNATURE_HEADER: &str = "x-permagent-approval-signature";

/// The body of a refused proof. A bad proof is never treated as no proof.
pub const PROOF_REFUSAL: &str = "The Face ID approval was not accepted. Try again.";

/// The owner passed Face ID for exactly this request. The field is private, so
/// only [`check_proof`] can make one, and nothing a client sends becomes one.
#[derive(Debug, Clone)]
pub struct OwnerPresence(());

/// The Mac's own app, or a device with a proof. A missing principal is neither.
pub fn owner_approved(
    principal: Option<&AuthPrincipal>,
    presence: Option<&Extension<OwnerPresence>>,
) -> bool {
    is_mac_app(principal) || presence.is_some()
}

/// 428: what a device is told when an action needs a proof it did not send.
pub fn face_id_required() -> Response {
    ErrorResponse::coded(
        StatusCode::PRECONDITION_REQUIRED,
        "face_id_required",
        "Approve this with Face ID on your phone, or do it on your Mac.",
    )
    .into_response()
}

/// 403: a bad, stale or reused proof.
pub fn approval_refused() -> Response {
    ErrorResponse::coded(StatusCode::FORBIDDEN, "approval_refused", PROOF_REFUSAL).into_response()
}

pub fn base64url(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

/// An uncompressed (65-byte) point on P-256, and nothing else.
pub fn parse_approval_key(text: &str) -> Option<VerifyingKey> {
    let bytes = URL_SAFE_NO_PAD.decode(text).ok()?;
    if bytes.len() != 65 || bytes[0] != 4 {
        return None;
    }
    VerifyingKey::from_sec1_bytes(&bytes).ok()
}

/// Whether the phone holds the secret from the Mac's screen. `verify_slice`
/// compares in constant time.
pub fn enrolment_proof_ok(secret: &[u8], code: &str, key: &str, proof: &str) -> bool {
    let Ok(proof) = URL_SAFE_NO_PAD.decode(proof) else {
        return false;
    };
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(secret) else {
        return false;
    };
    mac.update(format!("permagent-enrol-v1\n{code}\n{key}").as_bytes());
    mac.verify_slice(&proof).is_ok()
}

/// What the phone signs. `path` is as sent, percent-encoding included, no query.
pub fn signed_bytes(
    hub_id: &str,
    device_id: &str,
    nonce: &str,
    method: &str,
    path: &str,
    body: &[u8],
) -> Vec<u8> {
    let hash = hex::encode(Sha256::digest(body));
    format!("permagent-approval-v1\n{hub_id}\n{device_id}\n{nonce}\n{method}\n{path}\n{hash}")
        .into_bytes()
}

/// ECDSA P-256 / SHA-256 over `r || s`. High `s` is accepted: CryptoKit does not
/// normalise it.
pub fn signature_ok(key: &VerifyingKey, message: &[u8], signature: &str) -> bool {
    URL_SAFE_NO_PAD
        .decode(signature)
        .ok()
        .and_then(|bytes| Signature::from_slice(&bytes).ok())
        .is_some_and(|signature| key.verify(message, &signature).is_ok())
}

/// How much of a signed request is buffered to hash it. The routes' own
/// `DefaultBodyLimit` layers sit inside the authentication layer, so they are
/// not on the request yet; these are the same constants.
fn body_limit(matched: Option<&str>) -> usize {
    match matched {
        Some("/sessions/{id}/reply") => session_events::REPLY_BODY_LIMIT,
        Some("/sessions/{id}/private-media/reply") => session_events::PRIVATE_REPLY_BODY_LIMIT,
        Some("/api/dictation/transcribe") => dictation::BODY_LIMIT,
        Some("/api/captures") => captures::MAX_BODY_BYTES,
        // axum's default.
        _ => 2 * 1024 * 1024,
    }
}

/// The one value of a header, or `None` when it is repeated or not text.
fn single<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(value)
}

/// A request with no approval header passes untouched, without presence. With
/// either one, a device's request is verified or refused (`Err`).
pub async fn check_proof(
    state: &AppState,
    principal: &AuthPrincipal,
    request: Request,
) -> Result<Request, ()> {
    let AuthPrincipal::Device(device_id) = principal else {
        return Ok(request);
    };
    let headers = request.headers();
    if !headers.contains_key(NONCE_HEADER) && !headers.contains_key(SIGNATURE_HEADER) {
        return Ok(request);
    }
    let nonce = single(headers, NONCE_HEADER).ok_or(())?.to_string();
    let signature = single(headers, SIGNATURE_HEADER).ok_or(())?.to_string();
    // The nonce is spent first, whatever the rest turns out to be.
    let registry = &state.device_registry;
    if !registry.consume_approval_nonce(device_id, &nonce, Instant::now()) {
        return Err(());
    }
    let key = registry.approval_key(device_id).ok_or(())?;
    let method = request.method().as_str().to_owned();
    // A nested router strips its prefix from `uri()`; the phone signed it all.
    let path = request
        .extensions()
        .get::<OriginalUri>()
        .map_or(request.uri(), |original| &original.0)
        .path()
        .to_owned();
    let limit = body_limit(
        request
            .extensions()
            .get::<MatchedPath>()
            .map(MatchedPath::as_str),
    );
    let (mut parts, body) = request.into_parts();
    let body = to_bytes(body, limit).await.map_err(|_| ())?;
    let message = signed_bytes(
        permagent::instance_id::get_instance_id(),
        device_id,
        &nonce,
        &method,
        &path,
        &body,
    );
    if !signature_ok(&key, &message, &signature) {
        return Err(());
    }
    parts.extensions.insert(OwnerPresence(()));
    Ok(Request::from_parts(parts, Body::from(body)))
}
