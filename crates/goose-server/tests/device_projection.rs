//! What a paired device gets back and may write into, through the real
//! `routes::configure`: no stored credential in any answer, replies only in
//! ordinary chats, and no text of its own in the system prompt.
//! Contract: `docs/design/PAIRED_DEVICE_ACCESS_AND_FACE_ID_2026-12-22.md`,
//! "Field rules".

use std::time::Duration;

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use axum::Router;
use futures::StreamExt;
use permagent::config::{Config, GooseMode};
use permagent::session::session_manager as marks;
use permagent::session::{ExtensionData, SessionManager, SessionType};
use permagent_daemon::middleware::device_allowlist::DEVICE_ROUTES;
use serde_json::{json, Value};
use tower::ServiceExt;
use wiremock::{Mock, MockServer, ResponseTemplate};

const MARKERS: [&str; 3] = [
    "MARKER-header-value",
    "MARKER-env-value",
    "MARKER-pairing-code",
];

async fn send(
    app: &Router,
    method: &str,
    uri: &str,
    token: &str,
    body: Option<Value>,
) -> (StatusCode, String) {
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {token}"));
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
    let streaming = response
        .headers()
        .get("content-type")
        .is_some_and(|v| v.as_bytes().starts_with(b"text/event-stream"));
    let bytes = if streaming {
        // An event stream never ends: read what it says straight away.
        let mut frames = response.into_body().into_data_stream();
        let mut seen = Vec::new();
        while let Ok(Some(Ok(frame))) =
            tokio::time::timeout(Duration::from_millis(500), frames.next()).await
        {
            seen.extend_from_slice(&frame);
        }
        seen
    } else {
        to_bytes(response.into_body(), 16 << 20)
            .await
            .unwrap()
            .to_vec()
    };
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// The marker extension, as it sits in the settings file and in a session.
fn marked_extension() -> Value {
    json!({"type": "streamable_http", "name": "marked", "description": "",
           "uri": "http://127.0.0.1:1/", "envs": {"PMG_MARKED": MARKERS[1]},
           "env_keys": [], "headers": {"Authorization": MARKERS[0]}, "timeout": 1})
}

async fn chat(manager: &SessionManager, kind: SessionType) -> String {
    manager
        .create_session("/tmp".into(), "fixture".into(), kind, GooseMode::default())
        .await
        .unwrap()
        .id
}

fn reply(text: &str, app_context: Option<Value>) -> Value {
    let mut body = json!({
        "request_id": uuid::Uuid::new_v4().to_string(),
        "user_message": {"role": "user", "created": 0,
            "content": [{"type": "text", "text": text}],
            "metadata": {"userVisible": true, "agentVisible": true}},
    });
    if let Some(context) = app_context {
        body["app_context"] = context;
    }
    body
}

/// The first request the model provider received that carries `text`.
async fn model_request_with(server: &MockServer, text: &str) -> String {
    for _ in 0..600 {
        let found = server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .map(|r| String::from_utf8_lossy(&r.body).into_owned())
            // The turn itself, which carries tools; the title call beside it does not.
            .find(|body| body.contains(text) && body.contains("\"tools\""));
        if let Some(body) = found {
            return body;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let seen: Vec<String> = server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .map(|r| {
            let body = String::from_utf8_lossy(&r.body);
            format!("{} {} bytes: {:.300}", r.url.path(), body.len(), body)
        })
        .collect();
    panic!("the turn carrying {text:?} never reached the model: {seen:#?}");
}

/// One test function: the config and session stores are per-process singletons.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_is_given_and_may_write_only_what_the_phone_needs() {
    // Stands in for the model, to see exactly what a turn sends it.
    let model = MockServer::start().await;
    Mock::given(wiremock::matchers::any())
        .respond_with(ResponseTemplate::new(400).set_body_string("fixture"))
        .mount(&model)
        .await;

    let tmp = tempfile::tempdir().unwrap();
    std::env::set_var("PERMAGENT_PATH_ROOT", tmp.path());
    std::env::set_var("ANTHROPIC_API_KEY", "fixture-not-a-key");
    std::env::set_var("ANTHROPIC_HOST", model.uri());
    std::env::set_var("GOOSE_PROVIDER", "anthropic");
    std::env::set_var("GOOSE_MODEL", "claude-sonnet-4-5");
    // The test's model names have no listed context limit, and a paid call is
    // refused without one.
    std::env::set_var("GOOSE_CONTEXT_LIMIT", "200000");
    std::env::remove_var(permagent_daemon::middleware::peer_identity::PEER_VERIFICATION_ENV);

    let state = permagent_daemon::state::AppState::new(true).await.unwrap();
    let master = state.daemon_token.clone().unwrap();
    let (device, _) = state.device_registry.pair("Test phone").unwrap();
    let (m, d) = (master.as_str(), device.as_str());
    let manager = state.session_manager();
    let app = permagent_daemon::routes::configure(state.clone());

    // ── Stored credentials, in the settings file and in chats ────────────────
    let config = Config::global();
    let mut entry = marked_extension();
    entry["enabled"] = json!(false);
    config
        .set_param("extensions", json!({ "marked": entry }))
        .unwrap();
    config
        .set_param(
            "gateway_pending_codes",
            json!([{"code": MARKERS[2], "gateway_type": "telegram", "expires_at": 4102444800i64}]),
        )
        .unwrap();
    for (key, value) in [("chat_provider", "anthropic"), ("chat_model", "a-model")] {
        config.set_param(key, value).unwrap();
    }

    let mut extension_data = ExtensionData::default();
    extension_data.extension_states.insert(
        "enabled_extensions.v0".into(),
        json!({"extensions": [marked_extension()]}),
    );
    let marked = chat(manager, SessionType::User).await;
    manager
        .update(&marked)
        .extension_data(extension_data.clone())
        .apply()
        .await
        .unwrap();
    let with_recipe = chat(manager, SessionType::User).await;
    let recipe: permagent::recipe::Recipe = serde_json::from_value(json!({
        "title": "fixture", "description": "fixture",
        "instructions": MARKERS.join(" "),
    }))
    .unwrap();
    manager
        .update(&with_recipe)
        .recipe(Some(recipe))
        .apply()
        .await
        .unwrap();

    // The master still gets them, so their absence below means something.
    let (status, all) = send(&app, "GET", "/config", m, None).await;
    assert_eq!(status, StatusCode::OK, "{all}");
    for marker in MARKERS {
        assert!(all.contains(marker), "master GET /config lost {marker}");
    }
    for id in [&marked, &with_recipe] {
        let (_, body) = send(&app, "GET", &format!("/api/sessions/{id}"), m, None).await;
        assert!(body.contains("MARKER-"), "master lost the marker in {id}");
    }

    let project = permagent::projects::PERSONAL_PROJECT_ID;
    // A remote URL with a token in it, and a command in the metadata.
    permagent::projects::update_project(
        &manager.pool_clone().await.unwrap(),
        project,
        permagent::projects::UpdateProject {
            repo_url: Some(Some(format!("https://u:{}@example.test/r", MARKERS[0]))),
            metadata_json: Some(json!({"build_command": MARKERS[1]})),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    for uri in [
        "/api/projects".to_string(),
        format!("/api/projects/{project}"),
    ] {
        let (_, body) = send(&app, "GET", &uri, m, None).await;
        assert!(
            body.contains(MARKERS[0]) && body.contains(MARKERS[1]),
            "master lost the marker in {uri}: {body}"
        );
    }
    let mut leaked = Vec::new();
    let mut answered = Vec::new();
    for (method, template) in DEVICE_ROUTES.iter().filter(|(m, _)| *m == "GET") {
        let ids: Vec<&str> = if template.contains("sessions") {
            vec![&marked, &with_recipe]
        } else if template.starts_with("/api/projects") {
            vec![project]
        } else {
            vec!["no-such-id"]
        };
        for id in ids {
            let uri: Vec<&str> = template
                .split('/')
                .map(|part| if part.starts_with('{') { id } else { part })
                .collect();
            let uri = uri.join("/");
            let (status, body) = send(&app, method, &uri, d, None).await;
            if MARKERS.iter().any(|marker| body.contains(marker)) {
                leaked.push(format!("{method} {uri}"));
            }
            if status == StatusCode::OK {
                answered.push(uri);
            }
        }
    }
    for key in ["extensions", "gateway_pending_codes", "chat_provider"] {
        let body = json!({"key": key, "is_secret": false});
        let (status, answer) = send(&app, "POST", "/config/read", d, Some(body)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{key}: {answer}");
        if MARKERS.iter().any(|marker| answer.contains(marker)) {
            leaked.push(format!("POST /config/read {key}"));
        }
    }
    let (status, created) = send(&app, "POST", "/api/sessions", d, Some(json!({}))).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    assert!(leaked.is_empty(), "{leaked:#?}");
    assert!(!created.contains("extension_data") && !created.contains("recipe"));
    assert!(serde_json::from_str::<Value>(&created).unwrap()["id"].is_string());
    for uri in [
        "/config".to_string(),
        format!("/api/sessions/{marked}"),
        format!("/sessions/{marked}/events"),
    ] {
        assert!(
            answered.contains(&uri),
            "{uri} did not answer: {answered:#?}"
        );
    }

    // Built from what the phone reads, and nothing else.
    let (_, body) = send(&app, "GET", "/config", d, None).await;
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        body["config"],
        json!({"chat_provider": "anthropic", "chat_model": "a-model"})
    );
    assert!(body["resolved_routes"].is_object());
    assert_eq!(body["effective_goose_mode"], "");
    assert_eq!(body["harness_workers"], json!([]));
    let (_, body) = send(&app, "GET", &format!("/api/sessions/{marked}"), d, None).await;
    let body: Value = serde_json::from_str(&body).unwrap();
    assert!(body["extension_data"].is_null() && body["recipe"].is_null());
    assert!(body["active_request_ids"].is_array() && body["id"] == marked.as_str());

    // A router that authenticates nobody has no principal: not the Mac.
    let bare = permagent_daemon::routes::config_management::routes(state.clone())
        .merge(permagent_daemon::routes::session::routes(state.clone()));
    for uri in ["/config".to_string(), format!("/api/sessions/{marked}")] {
        let (status, body) = send(&bare, "GET", &uri, "unused", None).await;
        assert_eq!(status, StatusCode::OK, "{uri}");
        assert!(!body.contains("MARKER-"), "no principal: {uri}");
    }

    // A field refusal is a denial in the audit, like a list refusal.
    let pool = manager.pool_clone().await.unwrap();
    let outcomes: Vec<String> = permagent::sqlx::query_scalar(
        "SELECT DISTINCT outcome FROM daemon_auth_audit WHERE path = '/config/read' AND status = 403",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(outcomes, vec!["denied".to_string()]);

    // ── A new card goes in a column of its own project ───────────────────────
    let cards = format!("/api/projects/{project}/cards");
    let columns = permagent::cards::list_columns(&pool, project)
        .await
        .unwrap();
    let (status, other) = send(
        &app,
        "POST",
        "/api/projects",
        m,
        Some(json!({"name": "Other board"})),
    )
    .await;
    assert!(status.is_success(), "{status} {other}");
    let other: Value = serde_json::from_str(&other).unwrap();
    let other = other["id"].as_str().unwrap().to_string();
    let foreign = permagent::cards::list_columns(&pool, &other).await.unwrap();
    for (column, expected) in [
        (columns[0].id.as_str(), StatusCode::CREATED),
        (foreign[0].id.as_str(), StatusCode::FORBIDDEN),
        ("no-such-column", StatusCode::FORBIDDEN),
    ] {
        let body = json!({"title": "column probe", "columnId": column});
        let (status, answer) = send(&app, "POST", &cards, d, Some(body)).await;
        assert_eq!(status, expected, "{column}: {answer}");
    }

    // ── Only an ordinary chat takes a device's message ───────────────────────
    let mut refused_kinds = Vec::new();
    for kind in [
        SessionType::Scheduled,
        SessionType::SubAgent,
        SessionType::Hidden,
        SessionType::Terminal,
        SessionType::Gateway,
        SessionType::Acp,
    ] {
        refused_kinds.push((format!("{kind}"), chat(manager, kind).await));
    }
    let parent = chat(manager, SessionType::User).await;
    let child = manager
        .create_session_with_parent(
            Some(&parent),
            "/tmp".into(),
            "child".into(),
            SessionType::User,
            GooseMode::default(),
        )
        .await
        .unwrap()
        .id;
    refused_kinds.push(("child".into(), child));
    let scheduled = chat(manager, SessionType::User).await;
    manager
        .update(&scheduled)
        .schedule_id(Some("job".into()))
        .apply()
        .await
        .unwrap();
    refused_kinds.push(("run of a schedule".into(), scheduled));
    for (kind, name, version) in [
        (
            "goal worker",
            marks::GOAL_ID_EXTENSION_NAME,
            marks::GOAL_ID_EXTENSION_VERSION,
        ),
        (
            "started agent",
            marks::START_AGENT_CHILD_EXTENSION_NAME,
            marks::START_AGENT_CHILD_EXTENSION_VERSION,
        ),
    ] {
        let session = chat(manager, SessionType::User).await;
        let mut data = ExtensionData::default();
        data.set_extension_state(name, version, json!("fixture"));
        manager
            .update(&session)
            .extension_data(data)
            .apply()
            .await
            .unwrap();
        refused_kinds.push((kind.into(), session));
    }
    refused_kinds.push(("recipe".into(), with_recipe.clone()));

    let mut accepted = Vec::new();
    for (kind, id) in &refused_kinds {
        for route in ["reply", "private-media/reply"] {
            let uri = format!("/sessions/{id}/{route}");
            let (status, body) = send(&app, "POST", &uri, d, Some(reply("hi", None))).await;
            if status != StatusCode::FORBIDDEN || !body.contains("chat_on_mac_only") {
                accepted.push(format!("{kind} {route}: {status} {body}"));
            }
        }
        let stored = manager.get_session(id, false).await.unwrap().message_count;
        assert_eq!(stored, 0, "{kind}: nothing may be written");
    }
    assert!(accepted.is_empty(), "{accepted:#?}");

    // ── A device's app_context never reaches the prompt ──────────────────────
    let context = |mark: &str| {
        Some(json!({"current_tab": format!("{mark}-tab"),
                    "active_panel": format!("{mark}-panel"),
                    "selected_id": format!("{mark}-item")}))
    };
    // The master first: this is what proves the check can see app_context.
    for (token, mark) in [(m, "MACSIDE"), (d, "PHONESIDE")] {
        let session = chat(manager, SessionType::User).await;
        let text = format!("turn-from-{mark}");
        let uri = format!("/sessions/{session}/reply");
        let body = reply(&text, context(mark));
        let (status, answer) = send(&app, "POST", &uri, token, Some(body)).await;
        assert_eq!(status, StatusCode::OK, "{mark}: {answer}");
        let sent = model_request_with(&model, &text).await;
        assert_eq!(
            sent.contains(&format!("{mark}-item")),
            token == m,
            "{mark}: app_context in the model request"
        );
    }
    let everything: String = model
        .received_requests()
        .await
        .unwrap()
        .iter()
        .map(|r| String::from_utf8_lossy(&r.body).into_owned())
        .collect();
    assert!(everything.contains("MACSIDE-tab"));
    assert!(!everything.contains("PHONESIDE-"));
}
