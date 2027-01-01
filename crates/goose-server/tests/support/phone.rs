//! A paired phone with an approval key, for tests. Included by the integration
//! tests and by the lib tests; `daemon` is the crate under test in each.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use axum::Router;
use hmac::{Hmac, KeyInit, Mac};
use p256::ecdsa::{signature::Signer, Signature, SigningKey};
use tower::ServiceExt;

use super::daemon::device_registry::{DeviceRegistry, DeviceView};
pub use super::daemon::middleware::approval::base64url;
use super::daemon::middleware::approval::{signed_bytes, NONCE_HEADER, SIGNATURE_HEADER};

/// Device token -> device id, for the phones paired here.
static PHONES: LazyLock<Mutex<HashMap<String, String>>> = LazyLock::new(Default::default);

pub fn key(seed: u8) -> SigningKey {
    SigningKey::from_bytes(&[seed; 32].into()).expect("a fixed test scalar")
}

pub fn public_key(key: &SigningKey) -> String {
    base64url(key.verifying_key().to_encoded_point(false).as_bytes())
}

pub fn enrol_proof(secret: &str, code: &str, key: &str) -> String {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    let secret = URL_SAFE_NO_PAD.decode(secret).unwrap();
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(&secret).unwrap();
    mac.update(format!("permagent-enrol-v1\n{code}\n{key}").as_bytes());
    base64url(&mac.finalize().into_bytes())
}

#[allow(dead_code)]
pub fn signature(key: &SigningKey, message: &[u8]) -> String {
    signature_text(&key.sign(message))
}

#[allow(dead_code)]
pub fn signature_text(signature: &Signature) -> String {
    base64url(&signature.to_bytes())
}

/// Let [`sign`] sign for a phone that paired over HTTP with `key(7)`.
#[allow(dead_code)]
pub fn adopt(token: &str, device_id: &str) {
    PHONES
        .lock()
        .unwrap()
        .insert(token.to_string(), device_id.to_string());
}

/// Pair the way a phone does: a claim code, the secret, a proven key.
pub fn pair(registry: &DeviceRegistry, name: &str) -> (String, DeviceView) {
    let claim = registry.create_claim(name);
    let public = public_key(&key(7));
    let proof = enrol_proof(&claim.secret, &claim.code, &public);
    let (token, view, enrolled) = registry
        .claim(&claim.code, Some((&public, &proof)))
        .unwrap()
        .expect("a fresh code");
    assert!(enrolled);
    PHONES
        .lock()
        .unwrap()
        .insert(token.clone(), view.id.clone());
    (token, view)
}

/// The approval headers for this exact request, through the real challenge
/// route. Empty for a token that is not a phone paired here.
#[allow(dead_code)]
pub async fn sign(
    app: &Router,
    token: &str,
    method: &str,
    uri: &str,
    body: &[u8],
) -> Vec<(&'static str, String)> {
    let Some(device_id) = PHONES.lock().unwrap().get(token).cloned() else {
        return Vec::new();
    };
    let request = Request::post("/api/devices/me/approval-challenge")
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK, "approval challenge");
    let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
    let challenge: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let nonce = challenge["nonce"].as_str().unwrap().to_string();
    let path = uri.split('?').next().unwrap();
    let message = signed_bytes(
        permagent::instance_id::get_instance_id(),
        &device_id,
        &nonce,
        method,
        path,
        body,
    );
    let signed = signature(&key(7), &message);
    vec![(NONCE_HEADER, nonce), (SIGNATURE_HEADER, signed)]
}
