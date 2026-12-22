//! Face ID the Mac can check, through the real `routes::configure`: enrolment
//! at pairing, the signed proof, and which actions a phone needs it for.
//! Contract: `docs/design/PAIRED_DEVICE_ACCESS_AND_FACE_ID_2026-12-22.md`, Part 2.

use std::time::{Duration, Instant};

use axum::body::{to_bytes, Body};
use axum::extract::Extension;
use axum::http::{Request, StatusCode};
use axum::routing::post;
use axum::Router;
use base64::{engine::general_purpose::STANDARD, Engine};
use p256::ecdsa::Signature;
use permagent::sqlx::{Pool, Sqlite};
use permagent_daemon as daemon;
use permagent_daemon::device_registry::DeviceRegistry;
use permagent_daemon::middleware::approval::{
    enrolment_proof_ok, parse_approval_key, signature_ok, signed_bytes, OwnerPresence,
    NONCE_HEADER, PROOF_REFUSAL, SIGNATURE_HEADER,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tower::ServiceExt;

#[path = "support/phone.rs"]
mod phone;
#[path = "support/wire.rs"]
mod wire;

#[test]
fn the_shared_vector() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../ios/PermagentMobile/PermagentMobileTests/Fixtures/approval_proof_vector.json"
    );
    let vector: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let field = |name: &str| vector[name].as_str().unwrap().to_string();

    let message = signed_bytes(
        &field("hub_id"),
        &field("device_id"),
        &field("nonce"),
        &field("method"),
        &field("path"),
        &STANDARD.decode(field("body_base64")).unwrap(),
    );
    assert_eq!(
        String::from_utf8(message.clone()).unwrap(),
        field("signed_string")
    );

    let key = parse_approval_key(&field("public_key")).expect("the vector's key");
    assert!(signature_ok(&key, &message, &field("signature")));
    assert!(!signature_ok(&key, b"something else", &field("signature")));

    // Both forms of the same signature: CryptoKit produces either.
    let bytes = {
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;
        URL_SAFE_NO_PAD.decode(field("signature")).unwrap()
    };
    let signature = Signature::from_slice(&bytes).unwrap();
    let (r, s) = signature.split_scalars();
    let other = Signature::from_scalars(r.to_bytes(), (-*s).to_bytes()).unwrap();
    assert_ne!(
        signature.normalize_s().is_some(),
        other.normalize_s().is_some(),
        "one of the two is high-s"
    );
    assert!(signature_ok(&key, &message, &phone::signature_text(&other)));

    let secret = {
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;
        URL_SAFE_NO_PAD.decode(field("enrol_secret")).unwrap()
    };
    let (code, approval_key) = (field("enrol_code"), field("enrol_approval_key"));
    assert!(enrolment_proof_ok(
        &secret,
        &code,
        &approval_key,
        &field("enrol_proof")
    ));
    assert!(!enrolment_proof_ok(
        &secret,
        "another-code",
        &approval_key,
        &field("enrol_proof")
    ));
    assert_eq!(
        phone::enrol_proof(&field("enrol_secret"), &code, &approval_key),
        field("enrol_proof")
    );
}

struct Answer {
    status: StatusCode,
    body: String,
    wire: wire::Exchange,
}

impl Answer {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or(Value::Null)
    }
    fn needs_face_id(&self) -> bool {
        self.status == StatusCode::PRECONDITION_REQUIRED
            && self.json()["code"] == "face_id_required"
    }
    fn proof_refused(&self) -> bool {
        self.status == StatusCode::FORBIDDEN
            && self.json() == json!({"code": "approval_refused", "message": PROOF_REFUSAL})
    }
}

type Headers = Vec<(&'static str, String)>;

/// JSON bodies only; an empty body carries no content type.
async fn send(
    app: &Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    headers: &Headers,
    body: &[u8],
) -> Answer {
    let mut request = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    for (name, value) in headers {
        request = request.header(*name, value);
    }
    if !body.is_empty() {
        request = request.header("content-type", "application/json");
    }
    let mut sent: Vec<(String, String)> = Vec::new();
    sent.extend(token.map(|t| ("authorization".to_string(), format!("Bearer {t}"))));
    sent.extend(headers.iter().map(|(n, v)| (n.to_string(), v.clone())));
    if !body.is_empty() {
        sent.push(("content-type".to_string(), "application/json".to_string()));
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::from(body.to_vec())).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let response_headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), 8 << 20).await.unwrap();
    let text = String::from_utf8_lossy(&bytes).into_owned();
    Answer {
        status,
        wire: wire::Exchange {
            method: method.to_string(),
            path: uri.to_string(),
            request_headers: sent,
            request_body: body.to_vec(),
            status: status.as_u16(),
            response_headers,
            response_body: text.clone(),
        },
        body: text,
    }
}

/// What a signer puts into the proof. Each negative case changes one field.
#[derive(Clone)]
struct Claimed {
    seed: u8,
    hub: String,
    device: String,
    nonce: String,
    method: &'static str,
    path: String,
    body: Vec<u8>,
}

impl Claimed {
    fn headers(&self) -> Headers {
        let message = signed_bytes(
            &self.hub,
            &self.device,
            &self.nonce,
            self.method,
            &self.path,
            &self.body,
        );
        vec![
            (NONCE_HEADER, self.nonce.clone()),
            (
                SIGNATURE_HEADER,
                phone::signature(&phone::key(self.seed), &message),
            ),
        ]
    }
}

const UPSERT: &str = "/config/upsert";
const TURN_ON: &[u8] = br#"{"key":"initiative_enabled","value":true,"is_secret":false}"#;
const TURN_OFF: &[u8] = br#"{"key":"initiative_enabled","value":false,"is_secret":false}"#;

fn nonce_at(registry: &DeviceRegistry, device: &str, at: Instant) -> String {
    registry
        .issue_approval_nonce(device, at)
        .expect("a keyed device")
}

fn claimed(registry: &DeviceRegistry, device: &str, path: &str, body: &[u8]) -> Claimed {
    Claimed {
        seed: 7,
        hub: permagent::instance_id::get_instance_id().to_string(),
        device: device.to_string(),
        nonce: nonce_at(registry, device, Instant::now()),
        method: "POST",
        path: path.to_string(),
        body: body.to_vec(),
    }
}

async fn open_decision(pool: &Pool<Sqlite>) -> String {
    permagent::decisions::create_decision(
        pool,
        permagent::decisions::NewDecision {
            kind: "malformed".to_string(),
            headline: Some("Face ID probe".to_string()),
            payload: json!({}),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .id
}

async fn decision_status(pool: &Pool<Sqlite>, id: &str) -> String {
    permagent::decisions::get_decision(pool, id)
        .await
        .unwrap()
        .unwrap()
        .status
}

/// Start a pairing on the Mac: `(code, secret)`.
async fn pairing_link(app: &Router, master: &str, name: &str) -> (String, String) {
    let answer = send(
        app,
        "POST",
        "/api/devices/pair",
        Some(master),
        &Vec::new(),
        json!({ "name": name }).to_string().as_bytes(),
    )
    .await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    let json = answer.json();
    (
        json["claim_code"].as_str().unwrap().to_string(),
        json["enrolment_secret"].as_str().unwrap().to_string(),
    )
}

async fn claim(app: &Router, body: Value) -> Answer {
    send(
        app,
        "POST",
        "/pair/claim",
        None,
        &Vec::new(),
        body.to_string().as_bytes(),
    )
    .await
}

const CHALLENGE: &str = "/api/devices/me/approval-challenge";

/// One test function: the config and session stores are per-process singletons.
#[tokio::test(flavor = "multi_thread")]
async fn a_phone_proves_the_owner_and_only_then_acts() {
    let tmp = tempfile::tempdir().unwrap();
    std::env::set_var("PERMAGENT_PATH_ROOT", tmp.path());
    std::env::set_var("ANTHROPIC_API_KEY", "fixture-not-a-key");
    std::env::remove_var(permagent_daemon::middleware::peer_identity::PEER_VERIFICATION_ENV);

    // A registry written before approval keys existed.
    let registry_path = DeviceRegistry::default_path();
    std::fs::create_dir_all(registry_path.parent().unwrap()).unwrap();
    std::fs::write(
        &registry_path,
        json!({"devices": [{
            "id": "old-device", "name": "Old phone",
            "token_hash": hex::encode(Sha256::digest(b"old-token")),
            "created": "2026-12-01T00:00:00Z", "last_seen": null, "revoked": false,
        }]})
        .to_string(),
    )
    .unwrap();

    let state = permagent_daemon::state::AppState::new(true).await.unwrap();
    let master = state.daemon_token.clone().unwrap();
    let m = Some(master.as_str());
    let registry = &state.device_registry;
    let pool = state.session_manager().pool_clone().await.unwrap();
    let app = permagent_daemon::routes::configure(state.clone());
    let none = Vec::new();
    wire::hide(&master, "<master token>");
    wire::hide_folder(tmp.path());

    let old = send(&app, "POST", UPSERT, Some("old-token"), &none, TURN_ON).await;
    assert!(
        old.needs_face_id(),
        "old device: {} {}",
        old.status,
        old.body
    );
    let old = send(&app, "POST", CHALLENGE, Some("old-token"), &none, b"").await;
    assert_eq!(old.status, StatusCode::FORBIDDEN, "{}", old.body);
    assert_eq!(old.json()["code"], "approval_key_missing");
    assert!(old.json()["message"].is_string(), "{}", old.body);

    // ── Enrolment ────────────────────────────────────────────────────────────
    let public = phone::public_key(&phone::key(7));
    let attacker = phone::public_key(&phone::key(9));

    let (code, secret) = pairing_link(&app, &master, "Good phone").await;
    let good_proof = phone::enrol_proof(&secret, &code, &public);
    let good_claim = json!({"code": code, "approval_key": public,
                            "approval_key_proof": good_proof});
    let answer = claim(&app, good_claim.clone()).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    assert_eq!(answer.json()["approval_key_enrolled"], true);
    assert!(!answer.body.contains(&public), "the key is not echoed");
    let token = answer.json()["token"].as_str().unwrap().to_string();
    let device = answer.json()["device"]["id"].as_str().unwrap().to_string();
    // The phone signs with the ids in this answer: they must be the ones checked.
    assert_eq!(
        answer.json()["hub_id"],
        permagent::instance_id::get_instance_id()
    );
    phone::adopt(&token, &device);
    wire::hide(&token, "<device token>");
    wire::label("pair-claim", &answer.wire);
    let d = Some(token.as_str());
    assert_eq!(claim(&app, good_claim).await.status, StatusCode::NOT_FOUND);

    let off_curve = phone::base64url(&{
        let mut point = [1u8; 65];
        point[0] = 4;
        point
    });
    let compressed = phone::base64url(
        phone::key(7)
            .verifying_key()
            .to_encoded_point(true)
            .as_bytes(),
    );
    let mut enrolled_wrongly = Vec::new();
    for case in [
        "no fields",
        "no proof",
        "no key",
        "wrong secret",
        "replayed proof",
        "swapped key",
        "off the curve",
        "compressed",
    ] {
        let (code, secret) = pairing_link(&app, &master, case).await;
        let proof_of = |key: &str| phone::enrol_proof(&secret, &code, key);
        let mut body = json!({ "code": code });
        let (key, proof) = match case {
            "no fields" => (None, None),
            "no proof" => (Some(public.clone()), None),
            "no key" => (None, Some(proof_of(&public))),
            "wrong secret" => (
                Some(public.clone()),
                Some(phone::enrol_proof(
                    &phone::base64url(&[3; 32]),
                    &code,
                    &public,
                )),
            ),
            "replayed proof" => (Some(public.clone()), Some(good_proof.clone())),
            "swapped key" => (Some(attacker.clone()), Some(proof_of(&public))),
            "off the curve" => (Some(off_curve.clone()), Some(proof_of(&off_curve))),
            _ => (Some(compressed.clone()), Some(proof_of(&compressed))),
        };
        if let Some(key) = key {
            body["approval_key"] = json!(key);
        }
        if let Some(proof) = proof {
            body["approval_key_proof"] = json!(proof);
        }
        let answer = claim(&app, body).await;
        assert_eq!(answer.status, StatusCode::OK, "{case}: {}", answer.body);
        let token = answer.json()["token"].as_str().unwrap().to_string();
        let challenge = send(&app, "POST", CHALLENGE, Some(&token), &none, b"").await;
        if answer.json()["approval_key_enrolled"] != false
            || challenge.status != StatusCode::FORBIDDEN
        {
            enrolled_wrongly.push(case);
        }
    }
    assert!(enrolled_wrongly.is_empty(), "{enrolled_wrongly:?}");

    // The list never shows the key or the secret; the file keeps only the key.
    let listed = send(&app, "GET", "/api/devices", m, &none, b"").await;
    assert!(!listed.body.contains(&public) && !listed.body.contains("approval"));
    let stored = std::fs::read_to_string(&registry_path).unwrap();
    assert!(stored.contains(&public));
    assert!(!stored.contains(&secret) && !stored.contains(&attacker));
    assert!(DeviceRegistry::load(registry_path.clone())
        .issue_approval_nonce(&device, Instant::now())
        .is_some());

    // ── The challenge ────────────────────────────────────────────────────────
    let by_master = send(&app, "POST", CHALLENGE, m, &none, b"").await;
    assert_eq!(
        by_master.status,
        StatusCode::FORBIDDEN,
        "{}",
        by_master.body
    );
    // No body and no Content-Type: `send` sets neither for an empty one.
    let challenge = send(&app, "POST", CHALLENGE, d, &none, b"").await;
    assert_eq!(challenge.status, StatusCode::OK, "{}", challenge.body);
    wire::label("approval-challenge", &challenge.wire);
    let challenge = challenge.json();
    assert_eq!(challenge["nonce"].as_str().unwrap().len(), 43, "32 bytes");
    let expires = chrono::DateTime::parse_from_rfc3339(challenge["expires_at"].as_str().unwrap())
        .unwrap()
        .timestamp();
    let left = expires - chrono::Utc::now().timestamp();
    assert!((100..=120).contains(&left), "{left}");

    // ── Proofs ───────────────────────────────────────────────────────────────
    let (_, other) = phone::pair(registry, "Second phone");
    let unsigned = send(&app, "POST", UPSERT, d, &none, TURN_ON).await;
    assert!(unsigned.needs_face_id(), "{}", unsigned.body);

    let good = claimed(registry, &device, UPSERT, TURN_ON);
    let answer = send(&app, "POST", UPSERT, d, &good.headers(), TURN_ON).await;
    assert_eq!(answer.status, StatusCode::OK, "valid: {}", answer.body);

    let fresh = || claimed(registry, &device, UPSERT, TURN_ON);
    let mut cases: Vec<(&str, Headers)> = vec![("reused nonce", good.headers())];
    let mut case = |name, change: &dyn Fn(&mut Claimed)| {
        let mut claim = fresh();
        change(&mut claim);
        cases.push((name, claim.headers()));
    };
    case("wrong key", &|c| c.seed = 9);
    case("wrong body", &|c| c.body = TURN_OFF.to_vec());
    case("wrong path", &|c| c.path = "/config/model-route".into());
    case("wrong method", &|c| c.method = "PUT");
    case("wrong hub", &|c| c.hub = "another-mac".into());
    case("wrong device in the message", &|c| {
        c.device = other.id.clone()
    });
    case("another device's nonce", &|c| {
        c.nonce = nonce_at(registry, &other.id, Instant::now())
    });
    case("expired nonce", &|c| {
        let past = Instant::now()
            .checked_sub(Duration::from_secs(121))
            .unwrap();
        c.nonce = nonce_at(registry, &device, past)
    });
    case("unknown nonce", &|c| c.nonce = phone::base64url(&[5; 32]));
    let pair = fresh().headers();
    cases.push(("nonce only", vec![pair[0].clone()]));
    cases.push(("signature only", vec![pair[1].clone()]));
    let mut twice = fresh().headers();
    twice.push(twice[1].clone());
    cases.push(("repeated header", twice));
    let mut garbled = fresh().headers();
    garbled[1].1 = "not a signature".into();
    cases.push(("garbled signature", garbled));

    let mut admitted = Vec::new();
    for (name, headers) in &cases {
        let answer = send(&app, "POST", UPSERT, d, headers, TURN_ON).await;
        if !answer.proof_refused() {
            admitted.push(format!("{name}: {} {}", answer.status, answer.body));
        }
    }
    assert!(admitted.is_empty(), "{admitted:#?}");

    // A bad proof on something that needs none is still refused, not ignored.
    let mut bad = fresh();
    bad.seed = 9;
    bad.body = TURN_OFF.to_vec();
    let answer = send(&app, "POST", UPSERT, d, &bad.headers(), TURN_OFF).await;
    assert!(answer.proof_refused(), "{} {}", answer.status, answer.body);

    // Each refusal is audited against the device.
    let audited: i64 = permagent::sqlx::query_scalar(
        "SELECT COUNT(*) FROM daemon_auth_audit WHERE path = ? AND principal = ? \
         AND outcome = 'denied' AND status = 403",
    )
    .bind(UPSERT)
    .bind(&device)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(audited, cases.len() as i64 + 1);

    // The nonce is spent by a failed try too.
    let mut first = fresh();
    first.seed = 9;
    let second = Claimed {
        seed: 7,
        ..first.clone()
    };
    assert!(send(&app, "POST", UPSERT, d, &first.headers(), TURN_ON)
        .await
        .proof_refused());
    assert!(send(&app, "POST", UPSERT, d, &second.headers(), TURN_ON)
        .await
        .proof_refused());

    // A nonce near the end of its life still works.
    let mut late = fresh();
    late.nonce = nonce_at(
        registry,
        &device,
        Instant::now()
            .checked_sub(Duration::from_secs(100))
            .unwrap(),
    );
    let answer = send(&app, "POST", UPSERT, d, &late.headers(), TURN_ON).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);

    // At most 8 open: the ninth drops the oldest.
    let nine: Vec<Claimed> = (0..9).map(|_| fresh()).collect();
    let answer = send(&app, "POST", UPSERT, d, &nine[0].headers(), TURN_ON).await;
    assert!(answer.proof_refused(), "oldest: {}", answer.status);
    for claim in &nine[1..] {
        let answer = send(&app, "POST", UPSERT, d, &claim.headers(), TURN_ON).await;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    }

    // Two requests racing with one nonce: exactly one wins.
    for round in 0..25 {
        let headers = fresh().headers();
        let tasks: Vec<_> = (0..2)
            .map(|_| {
                let (app, token, headers) = (app.clone(), token.clone(), headers.clone());
                tokio::spawn(async move {
                    send(&app, "POST", UPSERT, Some(&token), &headers, TURN_ON)
                        .await
                        .status
                })
            })
            .collect();
        let mut statuses = Vec::new();
        for task in tasks {
            statuses.push(task.await.unwrap());
        }
        statuses.sort();
        assert_eq!(
            statuses,
            vec![StatusCode::OK, StatusCode::FORBIDDEN],
            "round {round}"
        );
    }

    // ── The path, exactly as sent ────────────────────────────────────────────
    let encoded = "/api/decisions/no%20such%20one/answer";
    let decoded = "/api/decisions/no such one/answer";
    let approve: &[u8] = br#"{"answer":"approve"}"#;
    let ok = claimed(registry, &device, encoded, approve);
    let answer = send(&app, "POST", encoded, d, &ok.headers(), approve).await;
    assert!(
        answer.status != StatusCode::FORBIDDEN && !answer.needs_face_id(),
        "{} {}",
        answer.status,
        answer.body
    );
    let wrong = claimed(registry, &device, decoded, approve);
    let answer = send(&app, "POST", encoded, d, &wrong.headers(), approve).await;
    assert!(answer.proof_refused(), "{} {}", answer.status, answer.body);
    // A query is not signed.
    let ok = claimed(registry, &device, UPSERT, TURN_ON);
    let with_query = format!("{UPSERT}?x=1");
    let answer = send(&app, "POST", &with_query, d, &ok.headers(), TURN_ON).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);

    // A nested router strips its prefix from the URI; the proof covers it all.
    let nested = Router::new().nest(
        "/api",
        Router::new()
            .route(
                "/decisions/{id}/answer",
                post(|presence: Option<Extension<OwnerPresence>>| async move {
                    if presence.is_some() {
                        "present"
                    } else {
                        "absent"
                    }
                }),
            )
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                daemon::middleware::auth::require_bearer_token,
            )),
    );
    let uri = "/api/decisions/nested/answer";
    let ok = claimed(registry, &device, uri, approve);
    let answer = send(&nested, "POST", uri, d, &ok.headers(), approve).await;
    assert_eq!(
        (answer.status, answer.body.as_str()),
        (StatusCode::OK, "present")
    );
    let answer = send(&nested, "POST", uri, d, &none, approve).await;
    assert_eq!(
        (answer.status, answer.body.as_str()),
        (StatusCode::OK, "absent")
    );

    // ── All three middlewares check a proof ──────────────────────────────────
    let half = vec![(NONCE_HEADER, "x".to_string())];
    for (method, uri) in [
        ("GET", "/sessions/no-such-id/events"),
        ("POST", "/sessions/no-such-id/reply"),
        ("GET", "/api/hub/identity"),
    ] {
        let answer = send(&app, method, uri, d, &half, b"").await;
        assert!(answer.proof_refused(), "{uri}: {}", answer.status);
    }

    // ── How much is buffered ─────────────────────────────────────────────────
    let text = |bytes: usize| {
        json!({"request_id": uuid::Uuid::new_v4().to_string(), "user_message": {
            "role": "user", "created": 0,
            "content": [{"type": "text", "text": "a".repeat(bytes)}],
            "metadata": {"userVisible": true, "agentVisible": true}}})
        .to_string()
        .into_bytes()
    };
    for (uri, size, fits) in [
        // The reply route takes 50 MiB, well past axum's 2 MiB default.
        ("/sessions/no-such-id/reply", 3 << 20, true),
        ("/sessions/no-such-id/private-media/reply", 129 << 10, false),
        ("/api/dictation/transcribe", 3 << 20, true),
        ("/api/captures", 257 << 10, false),
        (UPSERT, 3 << 20, false),
    ] {
        let body = text(size);
        let ok = claimed(registry, &device, uri, &body);
        let answer = send(&app, "POST", uri, d, &ok.headers(), &body).await;
        assert_eq!(
            !answer.proof_refused(),
            fits,
            "{uri}: {} {:.200}",
            answer.status,
            answer.body
        );
    }

    // The master's headers are not read at all.
    let answer = send(&app, "POST", UPSERT, m, &half, TURN_ON).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);

    // ── What needs Face ID ───────────────────────────────────────────────────
    let route = br#"{"role":"chat","provider":"anthropic","model":"fixture-model"}"#;
    let actions: &[(&str, &str, &[u8])] = &[
        ("POST", "/api/decisions/no-such-id/answer", approve),
        (
            "POST",
            "/api/decisions/no-such-id/answer",
            br#"{"answer":"Reject"}"#,
        ),
        ("POST", "/schedule/no-such-id/run_now", b""),
        ("POST", "/schedule/no-such-id/unpause", b""),
        ("POST", UPSERT, TURN_ON),
        ("POST", "/config/model-route", route),
        ("DELETE", "/api/sessions/no-such-id", b""),
    ];
    let mut wrong = Vec::new();
    for (method, uri, body) in actions {
        let bare = send(&app, method, uri, d, &none, body).await;
        if !bare.needs_face_id() {
            wrong.push(format!(
                "unsigned {method} {uri}: {} {}",
                bare.status, bare.body
            ));
        }
        let headers = phone::sign(&app, &token, method, uri, body).await;
        for (who, answer) in [
            ("signed", send(&app, method, uri, d, &headers, body).await),
            ("master", send(&app, method, uri, m, &none, body).await),
        ] {
            if answer.status == StatusCode::PRECONDITION_REQUIRED
                || answer.status == StatusCode::FORBIDDEN
            {
                wrong.push(format!(
                    "{who} {method} {uri}: {} {}",
                    answer.status, answer.body
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");

    // Stopping things never needs it.
    for (uri, body) in [
        (
            "/api/decisions/no-such-id/answer",
            br#"{"answer":"reject"}"#.as_slice(),
        ),
        ("/schedule/no-such-id/pause", b""),
        ("/schedule/no-such-id/kill", b""),
        (UPSERT, TURN_OFF),
    ] {
        let answer = send(&app, "POST", uri, d, &none, body).await;
        assert!(
            answer.status != StatusCode::PRECONDITION_REQUIRED
                && answer.status != StatusCode::FORBIDDEN,
            "{uri}: {} {}",
            answer.status,
            answer.body
        );
    }

    // Nothing changes on the refusal, and the proof does the real thing.
    let decision = open_decision(&pool).await;
    let uri = format!("/api/decisions/{decision}/answer");
    let answer = send(&app, "POST", &uri, d, &none, approve).await;
    assert!(answer.needs_face_id(), "{}", answer.body);
    wire::label("face-id-required", &answer.wire);
    assert_eq!(decision_status(&pool, &decision).await, "open");
    let headers = phone::sign(&app, &token, "POST", &uri, approve).await;
    let answer = send(&app, "POST", &uri, d, &headers, approve).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    assert_eq!(decision_status(&pool, &decision).await, "answered");

    let created = send(&app, "POST", "/api/sessions", d, &none, b"{}").await;
    let session = created.json()["id"].as_str().unwrap().to_string();
    let uri = format!("/api/sessions/{session}");
    assert!(send(&app, "DELETE", &uri, d, &none, b"")
        .await
        .needs_face_id());
    let kept = send(&app, "GET", &uri, m, &none, b"").await;
    assert_eq!(kept.status, StatusCode::OK);
    let headers = phone::sign(&app, &token, "DELETE", &uri, b"").await;
    let answer = send(&app, "DELETE", &uri, d, &headers, b"").await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);

    // A router that authenticates nobody has no principal: that is not the Mac.
    let bare = daemon::routes::schedule::routes(state.clone())
        .merge(daemon::routes::session::routes(state.clone()))
        .merge(daemon::routes::config_management::routes(state.clone()));
    for (method, uri, body) in &actions[2..] {
        let answer = send(&bare, method, uri, None, &none, body).await;
        assert!(answer.needs_face_id(), "{method} {uri}: {}", answer.status);
    }

    // A revoked phone gets nothing, proof or not.
    registry.revoke(&device).unwrap();
    assert!(registry
        .issue_approval_nonce(&device, Instant::now())
        .is_none());
    let answer = send(&app, "POST", UPSERT, d, &none, TURN_ON).await;
    assert_eq!(answer.status, StatusCode::UNAUTHORIZED);
}
