//! What a paired device may do, through the real `routes::configure`, plus the
//! manifest check that keeps the list and the phone app in step.
//! Design: `docs/design/PAIRED_DEVICE_ACCESS_AND_FACE_ID_2026-12-22.md`, Part 1.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use axum::body::{to_bytes, Body};
use axum::http::{Method, Request, StatusCode};
use axum::Router;
use permagent::sqlx::{Pool, Row, Sqlite};
use permagent_daemon::middleware::device_allowlist::{
    device_route_allowed, DEVICE_REFUSAL, DEVICE_ROUTES,
};
use serde_json::{json, Value};
use tower::ServiceExt;

use permagent_daemon as daemon;
#[path = "support/phone.rs"]
mod phone;

/// A response body is read only for refusals and small JSON answers: an admitted
/// event stream never ends.
struct Answer {
    status: StatusCode,
    body: String,
}

impl Answer {
    fn list_refused(&self) -> bool {
        self.status == StatusCode::FORBIDDEN && self.body == DEVICE_REFUSAL
    }
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or(Value::Null)
    }
}

async fn call(
    app: &Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> Answer {
    let mut request = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    // Without a JSON content type a `Json` extractor rejects the request before
    // the handler runs: that is how the "is it admitted?" probes stay harmless.
    let body = match body {
        Some(value) => {
            request = request.header("content-type", "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    let response = app
        .clone()
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let event_stream = response
        .headers()
        .get("content-type")
        .is_some_and(|v| v.as_bytes().starts_with(b"text/event-stream"));
    let body = if event_stream {
        String::new()
    } else {
        String::from_utf8_lossy(&to_bytes(response.into_body(), 8 << 20).await.unwrap())
            .into_owned()
    };
    Answer { status, body }
}

/// A request carrying the phone's Face ID proof.
async fn approved(app: &Router, uri: &str, token: &str, body: &Value) -> Answer {
    let bytes = body.to_string();
    let mut request = Request::post(uri)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json");
    for (name, value) in phone::sign(app, token, "POST", uri, bytes.as_bytes()).await {
        request = request.header(name, value);
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::from(bytes)).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), 8 << 20).await.unwrap();
    Answer {
        status,
        body: String::from_utf8_lossy(&body).into_owned(),
    }
}

/// Send one chat message. A session takes one turn at a time, so wait while the
/// previous one is still running.
async fn say(app: &Router, uri: &str, token: Option<&str>) -> Answer {
    let message = user_message();
    for _ in 0..200 {
        let body = json!({
            "request_id": uuid::Uuid::new_v4().to_string(),
            "user_message": message,
        });
        let answer = call(app, "POST", uri, token, Some(body)).await;
        let busy = answer.status == StatusCode::BAD_REQUEST && answer.body.contains("\"busy\"");
        if answer.status != StatusCode::CONFLICT && !busy {
            return answer;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("{uri}: the previous turn never finished");
}

fn user_message() -> Value {
    json!({"role": "user", "created": 0,
        "content": [{"type": "text", "text": "hello"}],
        "metadata": {"userVisible": true, "agentVisible": true}})
}

/// `/api/projects/{id}` with every parameter filled by an id that names nothing.
fn concrete(template: &str) -> String {
    template
        .split('/')
        .map(|part| {
            if part.starts_with('{') {
                "no-such-id"
            } else {
                part
            }
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// Listed routes whose handler would reach the network with no id or body to
/// stop it. Asserted on the pure function only.
const PURE_ONLY: &[(&str, &str)] = &[("POST", "/voice/speaker/models/download")];

/// Requests a paired device must never make. Each names a real route. The master
/// side of the same request carries no body and unknown ids, so nothing happens.
const DANGEROUS: &[(&str, &str)] = &[
    ("POST", "/reply"),
    ("POST", "/sse-token"),
    ("GET", "/api/devices"),
    ("POST", "/api/devices/pair"),
    ("PATCH", "/api/devices/no-such-id"),
    ("POST", "/api/voice/confirm/no-such-id"),
    ("POST", "/api/voice/briefs/no-such-id/approve"),
    ("POST", "/sessions/no-such-id/cancel"),
    ("POST", "/api/projects"),
    ("PATCH", "/api/projects/no-such-id"),
    ("DELETE", "/api/projects/no-such-id"),
    ("PUT", "/api/projects/no-such-id/verification-approval"),
    ("PATCH", "/api/projects/no-such-id/cards/no-such-id"),
    ("DELETE", "/api/projects/no-such-id/cards/no-such-id"),
    ("POST", "/api/projects/no-such-id/cards/no-such-id/approve"),
    (
        "POST",
        "/api/projects/no-such-id/cards/no-such-id/auto-approve",
    ),
    ("POST", "/config/extensions"),
    ("POST", "/config/extensions/probe"),
    ("DELETE", "/config/extensions/no-such-id"),
    ("POST", "/config/remove"),
    ("POST", "/config/set_provider"),
    ("POST", "/config/secret-sources"),
    ("POST", "/config/check_provider"),
    ("POST", "/agent/update_provider"),
    ("POST", "/schedule/create"),
    ("PUT", "/schedule/no-such-id"),
    ("DELETE", "/schedule/delete/no-such-id"),
    ("POST", "/api/sessions/import"),
    ("POST", "/api/sessions/no-such-id/fork"),
    ("GET", "/api/sessions/no-such-id/export"),
    ("PUT", "/api/agent/identity"),
    ("POST", "/api/agents/no-such-id/grants"),
    ("POST", "/api/agents/no-such-id/secrets"),
    ("PUT", "/api/meetings/settings"),
    ("HEAD", "/api/projects"),
];

async fn audit_rows(pool: &Pool<Sqlite>, path: &str) -> Vec<(String, String, String, i64)> {
    permagent::sqlx::query(
        "SELECT outcome, COALESCE(principal, '') AS principal, credential, status \
         FROM daemon_auth_audit WHERE path = ?",
    )
    .bind(path)
    .fetch_all(pool)
    .await
    .unwrap()
    .iter()
    .map(|r| {
        (
            r.get("outcome"),
            r.get("principal"),
            r.get("credential"),
            r.get("status"),
        )
    })
    .collect()
}

/// One test function: the config and session stores are per-process singletons.
#[tokio::test(flavor = "multi_thread")]
async fn a_paired_device_gets_the_list_and_the_field_rules_and_nothing_else() {
    let tmp = tempfile::tempdir().unwrap();
    std::env::set_var("PERMAGENT_PATH_ROOT", tmp.path());
    // Makes one provider "configured" without any real credential.
    std::env::set_var("ANTHROPIC_API_KEY", "fixture-not-a-key");
    std::env::remove_var(permagent_daemon::middleware::peer_identity::PEER_VERIFICATION_ENV);

    let state = permagent_daemon::state::AppState::new(true).await.unwrap();
    let master = state.daemon_token.clone().unwrap();
    let (device_token, device) = phone::pair(&state.device_registry, "Test phone");
    let pool = state.session_manager().pool_clone().await.unwrap();
    let app = permagent_daemon::routes::configure(state.clone());
    let m = Some(master.as_str());
    let d = Some(device_token.as_str());

    // ── The list, before anything can change the store ───────────────────────
    for (method, template) in DANGEROUS {
        let uri = concrete(template);
        let refused = call(&app, method, &uri, d, None).await;
        assert_eq!(
            refused.status,
            StatusCode::FORBIDDEN,
            "device {method} {uri}"
        );
        // A HEAD reply has no body to read.
        if *method != "HEAD" {
            assert_eq!(refused.body, DEVICE_REFUSAL, "device {method} {uri}");
        }

        let allowed = call(&app, method, &uri, m, None).await;
        assert!(
            !matches!(
                allowed.status,
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::METHOD_NOT_ALLOWED
            ),
            "master {method} {uri} answered {}: {}",
            allowed.status,
            allowed.body
        );
    }

    // The refusal is audited against the device, once, and never as admitted.
    assert_eq!(
        audit_rows(&pool, "/config/extensions/probe")
            .await
            .into_iter()
            .filter(|row| row.2 == "device")
            .collect::<Vec<_>>(),
        vec![(
            "denied".to_string(),
            device.id.clone(),
            "device".into(),
            403
        )]
    );

    for uri in ["/api/no-such-route", "/no-such-route"] {
        let answer = call(&app, "GET", uri, d, None).await;
        assert!(
            matches!(answer.status, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
            "{uri}: {}",
            answer.status
        );
    }

    // The query-token transport of the session control plane is covered too.
    // The stream middleware applies the list too. Its one real route is listed,
    // so this mounts one that is not.
    let probe = Router::new()
        .route("/unlisted", axum::routing::get(|| async { "reached" }))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            daemon::middleware::auth::require_token_header_or_query,
        ));
    let refused = call(&probe, "GET", "/unlisted", d, None).await;
    assert!(refused.list_refused(), "{}", refused.status);
    assert_eq!(
        call(&probe, "GET", "/unlisted", m, None).await.status,
        StatusCode::OK
    );

    let cancel = call(
        &app,
        "POST",
        &format!("/sessions/no-such-id/cancel?token={device_token}"),
        None,
        None,
    )
    .await;
    assert!(cancel.list_refused(), "{} {}", cancel.status, cancel.body);
    let reply = call(
        &app,
        "POST",
        &format!("/sessions/no-such-id/reply?token={device_token}"),
        None,
        None,
    )
    .await;
    assert_eq!(reply.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);

    for (method, template) in DEVICE_ROUTES {
        assert!(
            device_route_allowed(&method.parse::<Method>().unwrap(), Some(template)),
            "{method} {template}"
        );
        if PURE_ONLY.contains(&(*method, *template)) {
            continue;
        }
        let uri = concrete(template);
        let answer = call(&app, method, &uri, d, None).await;
        assert!(
            !answer.list_refused(),
            "the list refused its own entry {method} {uri}"
        );
        assert_ne!(
            answer.status,
            StatusCode::METHOD_NOT_ALLOWED,
            "{method} {uri} is listed but not routed"
        );
        assert_ne!(answer.status, StatusCode::UNAUTHORIZED, "{method} {uri}");
    }

    // ── /config/upsert: worker switches, booleans, nothing else ──────────────
    for gate in permagent::agents::self_knowledge::worker_gate_keys() {
        for value in [true, false] {
            let body = json!({"key": gate, "value": value, "is_secret": false});
            let bare = call(&app, "POST", "/config/upsert", d, Some(body.clone())).await;
            // On needs Face ID; off never does.
            let expected = if value {
                StatusCode::PRECONDITION_REQUIRED
            } else {
                StatusCode::OK
            };
            assert_eq!(bare.status, expected, "{gate}={value}: {}", bare.body);
            let answer = approved(&app, "/config/upsert", &device_token, &body).await;
            assert_eq!(answer.status, StatusCode::OK, "{gate}: {}", answer.body);
        }
    }
    for body in [
        json!({"key": "GOOSE_MODE", "value": "auto", "is_secret": false}),
        json!({"key": "GOOSE_MODE", "value": true, "is_secret": false}),
        json!({"key": "ANTHROPIC_API_KEY", "value": "x", "is_secret": true}),
        json!({"key": "initiative_enabled", "value": true, "is_secret": true}),
        json!({"key": "initiative_enabled", "value": "true", "is_secret": false}),
        json!({"key": "INITIATIVE_ENABLED", "value": true, "is_secret": false}),
    ] {
        let answer = call(&app, "POST", "/config/upsert", d, Some(body.clone())).await;
        assert_eq!(answer.status, StatusCode::FORBIDDEN, "{body}");
        assert!(!answer.list_refused(), "{body}");
    }
    let by_master = call(
        &app,
        "POST",
        "/config/upsert",
        m,
        Some(json!({"key": "device_rule_probe", "value": "x", "is_secret": false})),
    )
    .await;
    assert_eq!(by_master.status, StatusCode::OK, "{}", by_master.body);

    // ── /config/read: never a credential ─────────────────────────────────────
    let flag = call(
        &app,
        "POST",
        "/config/read",
        d,
        Some(json!({"key": "initiative_enabled", "is_secret": false})),
    )
    .await;
    assert_eq!((flag.status, flag.json()), (StatusCode::OK, json!(false)));
    for body in [
        json!({"key": "ANTHROPIC_API_KEY", "is_secret": true}),
        // The non-secret read path looks at the environment first.
        json!({"key": "ANTHROPIC_API_KEY", "is_secret": false}),
        json!({"key": "anthropic_api_key", "is_secret": false}),
        json!({"key": "AWS_ACCESS_KEY_ID", "is_secret": false}),
    ] {
        let answer = call(&app, "POST", "/config/read", d, Some(body.clone())).await;
        assert_eq!(answer.status, StatusCode::FORBIDDEN, "{body}");
        assert!(!answer.body.contains("fixture-not-a-key"), "{body}");
    }

    // ── /config/model-route: chat or voice, configured provider ──────────────
    for body in [
        json!({"role": "chat", "provider": "anthropic", "model": "fixture-model"}),
        json!({"role": "voice", "provider": "anthropic", "model": "fixture-model"}),
        json!({"role": "voice", "provider": "session", "model": "session"}),
        json!({"role": "voice", "provider": "off", "model": ""}),
        json!({"role": "chat", "provider": "none", "model": "none"}),
    ] {
        let bare = call(&app, "POST", "/config/model-route", d, Some(body.clone())).await;
        assert_eq!(bare.status, StatusCode::PRECONDITION_REQUIRED, "{body}");
        let answer = approved(&app, "/config/model-route", &device_token, &body).await;
        assert_eq!(answer.status, StatusCode::OK, "{body}: {}", answer.body);
    }
    for body in [
        json!({"role": "harness", "provider": "anthropic", "model": "fixture-model"}),
        json!({"role": "chat", "provider": "no-such-provider", "model": "fixture-model"}),
        // A "disabled" model must not carry an arbitrary provider through.
        json!({"role": "chat", "provider": "no-such-provider", "model": "off"}),
    ] {
        let answer = call(&app, "POST", "/config/model-route", d, Some(body.clone())).await;
        assert_eq!(answer.status, StatusCode::FORBIDDEN, "{body}");
    }
    let by_master = call(
        &app,
        "POST",
        "/config/model-route",
        m,
        Some(json!({"role": "harness", "provider": "anthropic", "model": "fixture-model"})),
    )
    .await;
    assert_eq!(by_master.status, StatusCode::OK, "{}", by_master.body);

    // ── Cards: a plain to-do by the user ─────────────────────────────────────
    let cards = format!(
        "/api/projects/{}/cards",
        permagent::projects::PERSONAL_PROJECT_ID
    );
    for body in [
        // Exactly what the phone sends.
        json!({"title": "a", "cardType": "standard", "createdBy": "user",
               "metadataJson": {"source": "permagent.note.dictation", "note_id": "n"}}),
        json!({"title": "b"}),
    ] {
        let answer = call(&app, "POST", &cards, d, Some(body.clone())).await;
        assert_eq!(
            answer.status,
            StatusCode::CREATED,
            "{body}: {}",
            answer.body
        );
    }
    let refused = [
        json!({"title": "x", "cardType": "goal"}),
        json!({"title": "x", "cardType": "social_post"}),
        json!({"title": "x", "createdBy": "henry"}),
        json!({"title": "x", "metadataJson": {"completion_checks": []}}),
        json!({"title": "x", "metadataJson": {"dispatch_evidence": {}}}),
        json!({"title": "x", "metadataJson": {"auto_approve": true}}),
        json!({"title": "x", "metadataJson": {"source": "s", "auto_approve": true}}),
        json!({"title": "x", "metadataJson": ["auto_approve"]}),
    ];
    for body in refused {
        let answer = call(&app, "POST", &cards, d, Some(body.clone())).await;
        assert_eq!(answer.status, StatusCode::FORBIDDEN, "{body}");
    }
    let written: i64 =
        permagent::sqlx::query_scalar("SELECT COUNT(*) FROM cards WHERE title = 'x'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(written, 0, "a refused card must not be written");
    let by_master = call(
        &app,
        "POST",
        &cards,
        m,
        Some(json!({"title": "c", "metadataJson": {"auto_approve": true}})),
    )
    .await;
    assert_eq!(by_master.status, StatusCode::CREATED, "{}", by_master.body);

    // ── New chats: /tmp or nothing ───────────────────────────────────────────
    for body in [
        json!({"workingDir": "/tmp"}),
        json!({}),
        Value::Null,
        json!({"workingDir": "/tmp", "privateMedia": true}),
    ] {
        let answer = call(&app, "POST", "/api/sessions", d, Some(body.clone())).await;
        assert_eq!(answer.status, StatusCode::OK, "{body}: {}", answer.body);
    }
    for dir in ["/", "/tmp/..", "/tmp/elsewhere", "/Users"] {
        let answer = call(
            &app,
            "POST",
            "/api/sessions",
            d,
            Some(json!({"workingDir": dir})),
        )
        .await;
        assert_eq!(answer.status, StatusCode::FORBIDDEN, "{dir}");
    }

    // ── Replies: the handler knows it is a device ────────────────────────────
    let with_override = json!({
        "request_id": uuid::Uuid::new_v4().to_string(),
        "user_message": user_message(),
        "override_conversation": [],
    });
    for route in ["reply", "private-media/reply"] {
        let uri = format!("/sessions/no-such-id/{route}");
        let refused = call(&app, "POST", &uri, d, Some(with_override.clone())).await;
        assert_eq!(refused.status, StatusCode::FORBIDDEN, "{route}");
        assert!(!refused.list_refused(), "{route}");
        let allowed = call(&app, "POST", &uri, m, Some(with_override.clone())).await;
        assert_eq!(allowed.status, StatusCode::NOT_FOUND, "{route}");
    }

    // A private chat records which device spoke first. That is only possible if
    // the principal reached the reply handler on the session control router.
    for (route, token, expected) in [
        ("reply", d, Some(device.id.clone())),
        ("private-media/reply", d, Some(device.id.clone())),
        // Opened on the Mac first: a phone joining later does not take it over.
        ("reply", m, None),
    ] {
        let created = call(
            &app,
            "POST",
            "/api/sessions",
            m,
            Some(json!({"workingDir": "/tmp", "privateMedia": true})),
        )
        .await;
        let session = created.json()["id"].as_str().unwrap().to_string();
        for token in [token, d] {
            let sent = say(&app, &format!("/sessions/{session}/{route}"), token).await;
            assert_eq!(sent.status, StatusCode::OK, "{route}: {}", sent.body);
        }
        let origin: Option<String> = permagent::sqlx::query_scalar(
            "SELECT device_id FROM henry_media_origins WHERE session_id = ?",
        )
        .bind(&session)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(origin, expected, "{route}");
    }

    // A re-paired phone is a new id. The old id is revoked, keeps the chat's
    // origin and receives nothing; the reply itself still works.
    let created = call(
        &app,
        "POST",
        "/api/sessions",
        d,
        Some(json!({"workingDir": "/tmp", "privateMedia": true})),
    )
    .await;
    let session = created.json()["id"].as_str().unwrap().to_string();
    let reply_uri = format!("/sessions/{session}/reply");
    assert_eq!(say(&app, &reply_uri, d).await.status, StatusCode::OK);
    state.device_registry.revoke(&device.id).unwrap();
    let (again, _) = state.device_registry.pair("Test phone").unwrap();
    let sent = say(&app, &reply_uri, Some(&again)).await;
    assert_eq!(sent.status, StatusCode::OK, "{}", sent.body);
}

// ── The list against the phone app ──────────────────────────────────────────

/// Swift calls the scanner cannot read a method from, or that build a path in
/// pieces: `(file, literal with every \(..) written {}, calls)`. A helper call
/// such as `get("/x")` or `send("/x", method: "PUT")` needs no row.
type Composed = (
    &'static str,
    &'static str,
    &'static [(&'static str, &'static str)],
);
const COMPOSED: &[Composed] = &[
    ("PairingFlow.swift", "/status", &[("GET", "/status")]),
    (
        "PairingFlow.swift",
        "/api/henry/status",
        &[("GET", "/api/henry/status")],
    ),
    (
        "PermagentApp.swift",
        "/api/hub/identity",
        &[("GET", "/api/hub/identity")],
    ),
    (
        "PermagentApp.swift",
        "/pair/claim",
        &[("POST", "/pair/claim")],
    ),
    // ApprovalSigning.swift sends it.
    (
        "ApprovalProof.swift",
        "/api/devices/me/approval-challenge",
        &[("POST", "/api/devices/me/approval-challenge")],
    ),
    // revokeOldDevice: "/api/devices" + id + "revoke".
    (
        "PermagentApp.swift",
        "/api/devices",
        &[("POST", "/api/devices/{}/revoke")],
    ),
    (
        "DevicePush.swift",
        "/api/devices/me/push-token",
        &[
            ("POST", "/api/devices/me/push-token"),
            ("DELETE", "/api/devices/me/push-token"),
        ],
    ),
    (
        "ConversationNotifications.swift",
        "/api/devices/me/latest-conversation-alert",
        &[("GET", "/api/devices/me/latest-conversation-alert")],
    ),
    (
        "CaptureDrainLive.swift",
        "/api/captures",
        &[("POST", "/api/captures")],
    ),
    ("HubEvents.swift", "/events", &[("GET", "/events")]),
    ("VoiceView.swift", "/voice", &[("GET", "/voice")]),
    ("WatchVoiceCredential.swift", "/voice", &[("GET", "/voice")]),
    (
        "ChatStream.swift",
        "/api/decisions",
        &[("GET", "/api/decisions")],
    ),
    (
        "ChatStream.swift",
        "/api/decisions/{}/answer",
        &[("POST", "/api/decisions/{}/answer")],
    ),
    // One URL builder: listed with GET, submitted with POST.
    (
        "ChatStream.swift",
        "/api/voice/requests",
        &[
            ("GET", "/api/voice/requests"),
            ("POST", "/api/voice/requests"),
        ],
    ),
    (
        "APIClient.swift",
        "/api/dictation/transcribe",
        &[("POST", "/api/dictation/transcribe")],
    ),
    (
        "APIClient.swift",
        "/sessions/{}/events",
        &[("GET", "/sessions/{}/events")],
    ),
    // saveWatchNote, through meetingData with a body.
    (
        "APIClient.swift",
        "/api/projects/{}/recordings/{}/note",
        &[("POST", "/api/projects/{}/recordings/{}/note")],
    ),
    (
        "APIClient.swift",
        "/api/projects",
        &[("GET", "/api/projects")],
    ),
    (
        "APIClient.swift",
        "/api/projects/{}/people",
        &[("GET", "/api/projects/{}/people")],
    ),
    // fileRecording reads the project, then posts to path + "/notes".
    (
        "APIClient.swift",
        "/api/projects/{}",
        &[("GET", "/api/projects/{}")],
    ),
    (
        "APIClient.swift",
        "/notes",
        &[("POST", "/api/projects/{}/notes")],
    ),
    (
        "APIClient.swift",
        "/api/projects/{}/recordings/{}/triage",
        &[("GET", "/api/projects/{}/recordings/{}/triage")],
    ),
    (
        "APIClient.swift",
        "/api/meetings/{}",
        &[("GET", "/api/meetings/{}")],
    ),
    (
        "MeetingQueue.swift",
        "/api/projects/{}/recordings/{}/note",
        &[("POST", "/api/projects/{}/recordings/{}/note")],
    ),
    // PrivateMediaChat.replyPath: "/sessions/<id>/" + one of two endings.
    (
        "PrivateMediaChat.swift",
        "/sessions/{}/",
        &[
            ("POST", "/sessions/{}/reply"),
            ("POST", "/sessions/{}/private-media/reply"),
        ],
    ),
    // The verb is a variable; `SCHEDULE_VERBS` pins its values.
    (
        "SchedulesView.swift",
        "/schedule/{}/{}",
        &[
            ("POST", "/schedule/{}/run_now"),
            ("POST", "/schedule/{}/pause"),
            ("POST", "/schedule/{}/unpause"),
            ("POST", "/schedule/{}/kill"),
        ],
    ),
];

/// `COMPOSED` literals the app uses more than once: `(file, literal, uses)`.
const REPEATED: &[(&str, &str, usize)] = &[
    // Dictation is uploaded from two places (transcribe and transcribeSegment), both POST.
    ("APIClient.swift", "/api/dictation/transcribe", 2),
    // The live turn and a reattach, both GET.
    ("APIClient.swift", "/sessions/{}/events", 2),
    // The project list, read two ways, both GET.
    ("APIClient.swift", "/api/projects", 2),
];

const SCHEDULE_VERBS: &[&str] = &["run_now", "pause", "unpause", "kill"];

/// Listed before this checkout's app calls them, because that build of the phone
/// app is still on its own branch. Delete a row when its app lands here.
const AHEAD_OF_THE_APP: &[(&str, &str)] = &[];

/// Routes the phone calls that never reach the three middlewares, so they are
/// not on the list: public ones, and two sockets that authenticate in-handler.
const OUTSIDE_THE_LIST: &[(&str, &str)] = &[
    ("GET", "/status"),
    ("POST", "/pair/claim"),
    ("GET", "/events"),
    ("GET", "/voice"),
];

/// The first segments of the daemon's routes. A literal such as `config/read`
/// is a path even without its leading slash.
const ROOTS: &[&str] = &[
    "api",
    "agent",
    "config",
    "dictation",
    "events",
    "integrations",
    "pair",
    "recipes",
    "reply",
    "schedule",
    "sessions",
    "status",
    "voice",
];

/// Literals that start with `/` and are not daemon paths. `/{}` is a project
/// slug shown on screen: no daemon route is a bare parameter. `/clear` is a chat
/// command.
const NOT_PATHS: &[&str] = &["/tmp", "/media", "/{}", "/clear"];

/// Every string literal in a Swift source, `\(..)` written as `{}`, with the
/// text before and after it. Comments are skipped.
fn swift_literals(source: &str) -> Vec<(String, String, String)> {
    let c: Vec<char> = source.chars().collect();
    let at = |i: usize| c.get(i).copied().unwrap_or('\0');
    let text = |from: usize, to: usize| c[from..to.min(c.len())].iter().collect::<String>();
    let mut out = Vec::new();
    let mut i = 0;
    while i < c.len() {
        if at(i) == '/' && at(i + 1) == '/' {
            while i < c.len() && at(i) != '\n' {
                i += 1;
            }
        } else if at(i) == '/' && at(i + 1) == '*' {
            i += 2;
            while i < c.len() && !(at(i) == '*' && at(i + 1) == '/') {
                i += 1;
            }
            i += 2;
        } else if at(i) == '#' && at(i + 1) == '"' {
            i += 2;
            while i < c.len() && !(at(i) == '"' && at(i + 1) == '#') {
                i += 1;
            }
            i += 2;
        } else if at(i) == '"' && at(i + 1) == '"' && at(i + 2) == '"' {
            i += 3;
            while i < c.len() && !(at(i) == '"' && at(i + 1) == '"' && at(i + 2) == '"') {
                i += 1;
            }
            i += 3;
        } else if at(i) == '"' {
            let start = i;
            let mut literal = String::new();
            i += 1;
            while i < c.len() && at(i) != '"' && at(i) != '\n' {
                if at(i) == '\\' && at(i + 1) == '(' {
                    let mut depth = 1;
                    i += 2;
                    while i < c.len() && depth > 0 {
                        depth += match at(i) {
                            '(' => 1,
                            ')' => -1,
                            _ => 0,
                        };
                        i += 1;
                    }
                    literal.push_str("{}");
                } else if at(i) == '\\' {
                    i += 2;
                } else {
                    literal.push(at(i));
                    i += 1;
                }
            }
            i += 1;
            out.push((
                literal,
                text(start.saturating_sub(60), start),
                text(i, i + 80),
            ));
        } else {
            i += 1;
        }
    }
    out
}

/// The method of a `get(` / `post(` / `postData(` / `send(` / `response(` call
/// whose first argument is this literal.
fn helper_method(before: &str, after: &str) -> Option<String> {
    let call = before.trim_end().strip_suffix('(')?;
    let name: String = call
        .chars()
        .rev()
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let explicit = after
        .trim_start()
        .strip_prefix(',')
        .and_then(|rest| rest.trim_start().strip_prefix("method:"))
        // Only a literal verb: a variable must not borrow the next string.
        .and_then(|rest| rest.trim_start().strip_prefix('"'))
        .and_then(|rest| rest.split('"').next())
        .map(str::to_string);
    match name.as_str() {
        "get" => Some("GET".into()),
        "post" | "postData" => Some("POST".into()),
        "send" => Some(explicit.unwrap_or_else(|| "POST".into())),
        "response" => explicit,
        _ => None,
    }
}

fn swift_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())) {
        let path = entry.unwrap().path();
        if path.is_dir() {
            swift_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "swift") {
            out.push(path);
        }
    }
}

/// `{id}`, `{session_id}` and Swift's `\(..)` all mean "one parameter".
fn normalised(path: &str) -> String {
    path.split('/')
        .map(|part| if part.starts_with('{') { "{}" } else { part })
        .collect::<Vec<_>>()
        .join("/")
}

#[test]
fn the_list_is_exactly_what_the_phone_app_calls() {
    let ios = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../ios/PermagentMobile");
    let mut files = Vec::new();
    for dir in ["PermagentMobile", "Shared", "Capture"] {
        swift_files(&ios.join(dir), &mut files);
    }

    // (method, normalised path) -> the files that call it.
    let mut called: BTreeMap<(String, String), BTreeSet<String>> = BTreeMap::new();
    let mut used_rows = BTreeMap::new();
    let mut unreadable = Vec::new();
    for file in &files {
        let name = file.file_name().unwrap().to_string_lossy().into_owned();
        let source = std::fs::read_to_string(file).unwrap();
        for (literal, before, after) in swift_literals(&source) {
            let path = literal.split('?').next().unwrap_or_default();
            let slashless = path
                .split_once('/')
                .is_some_and(|(first, rest)| ROOTS.contains(&first) && !rest.is_empty())
                || (ROOTS.contains(&path)
                    && before.trim_end().ends_with("appendingPathComponent("));
            let looks_like_a_path = slashless
                || path
                    .strip_prefix('/')
                    .and_then(|rest| rest.chars().next())
                    .is_some_and(|c| c.is_ascii_alphabetic() || c == '{');
            if !looks_like_a_path || path.contains(char::is_whitespace) || NOT_PATHS.contains(&path)
            {
                continue;
            }
            let row = COMPOSED
                .iter()
                .position(|(f, l, _)| *f == name && *l == path);
            let calls: Vec<(String, String)> = match row {
                Some(row) => {
                    *used_rows.entry(row).or_insert(0usize) += 1;
                    COMPOSED[row]
                        .2
                        .iter()
                        .map(|(m, p)| (m.to_string(), p.to_string()))
                        .collect()
                }
                None => match helper_method(&before, &after) {
                    Some(method) => vec![(
                        method,
                        normalised(&format!("/{}", path.trim_start_matches('/'))),
                    )],
                    None => {
                        unreadable.push(format!("{name}: {literal:?}"));
                        continue;
                    }
                },
            };
            for call in calls {
                called.entry(call).or_default().insert(name.clone());
            }
        }
        if name == "SchedulesView.swift" {
            for sent in source.split("verb: \"").skip(1) {
                let verb = sent.split('"').next().unwrap_or_default();
                assert!(
                    SCHEDULE_VERBS.contains(&verb),
                    "SchedulesView sends the new schedule verb {verb}: add it to \
                     SCHEDULE_VERBS, COMPOSED and, if a phone may, DEVICE_ROUTES"
                );
            }
            for verb in SCHEDULE_VERBS {
                assert!(
                    source.contains(&format!("verb: \"{verb}\"")),
                    "SchedulesView no longer sends the schedule verb {verb}: update \
                     SCHEDULE_VERBS, COMPOSED and DEVICE_ROUTES"
                );
            }
        }
    }

    // A row speaks for the calls that exist today. Another use of the same
    // literal may carry another method, so it has to be looked at.
    let recounted: Vec<_> = used_rows
        .iter()
        .map(|(row, seen)| (COMPOSED[*row].0, COMPOSED[*row].1, *seen))
        .filter(|(file, literal, seen)| {
            let expected = REPEATED
                .iter()
                .find(|(f, l, _)| f == file && l == literal)
                .map_or(1, |(_, _, n)| *n);
            expected != *seen
        })
        .collect();
    assert!(
        recounted.is_empty(),
        "A COMPOSED literal is used a different number of times than recorded. Check the \
         method of every use, then update the row and REPEATED: {recounted:#?}"
    );
    assert!(
        unreadable.is_empty(),
        "The phone app builds these paths in a way this test cannot read. Add each to \
         COMPOSED (with its method) or to NOT_PATHS in tests/device_allowlist.rs: {unreadable:#?}"
    );
    let stale: Vec<_> = COMPOSED
        .iter()
        .enumerate()
        .filter(|(i, _)| !used_rows.contains_key(i))
        .map(|(_, (file, literal, _))| format!("{file}: {literal}"))
        .collect();
    assert!(
        stale.is_empty(),
        "COMPOSED rows with no matching Swift literal; delete them: {stale:#?}"
    );

    let listed: BTreeSet<(String, String)> = DEVICE_ROUTES
        .iter()
        .chain(OUTSIDE_THE_LIST)
        .map(|(m, p)| (m.to_string(), normalised(p)))
        .collect();
    let missing: Vec<_> = called
        .iter()
        .filter(|(call, _)| !listed.contains(call))
        .collect();
    assert!(
        missing.is_empty(),
        "The phone app calls routes a paired device is refused. If the phone really \
         needs one, add it to DEVICE_ROUTES in src/middleware/device_allowlist.rs with \
         the router's own template, and decide whether it needs a field rule: {missing:#?}"
    );
    let ahead: BTreeSet<(String, String)> = AHEAD_OF_THE_APP
        .iter()
        .map(|(m, p)| (m.to_string(), p.to_string()))
        .collect();
    assert!(
        ahead
            .iter()
            .all(|call| listed.contains(call) && !called.contains_key(call)),
        "AHEAD_OF_THE_APP is out of date: the app now calls one of these, or it is no \
         longer listed. Delete the row."
    );
    let unused: Vec<_> = listed
        .iter()
        .filter(|call| !called.contains_key(*call) && !ahead.contains(*call))
        .collect();
    assert!(
        unused.is_empty(),
        "DEVICE_ROUTES lets a device call routes the phone app no longer calls. Remove \
         them from src/middleware/device_allowlist.rs: {unused:#?}"
    );
}
