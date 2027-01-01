//! A second household, enrolled by HTTPS URL, exercises private chat and scoped callbacks.
#![cfg(all(unix, feature = "rustls-tls"))]
#[path = "support/private_chat.rs"]
mod private_chat;

use anyhow::Result;
use axum::{
    http::HeaderMap,
    routing::{get, post},
    Json, Router,
};
use permagent::config::home_server::{Enrollment, MediaGateway};
use permagent_daemon::{routes, state::AppState};
use private_chat::{private_response, send_turn};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    net::SocketAddr,
    os::unix::fs::PermissionsExt,
    sync::{Arc, Mutex},
};
use tokio::net::TcpListener;

const BEARER: &str = "gateway-test-credential-for-this-household";
const RELAY: &str = "independent-relay-secret-for-this-household";
const JOB: &str = "badcafe0-cafe-4000-8000-000000000001";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn household_gateway_binds_tools_jobs_links_and_retries_to_one_enrollment() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?;
    std::env::set_var("HOME", &root);
    std::env::set_var("PERMAGENT_PATH_ROOT", root.join("runtime"));
    std::env::set_var("PERMAGENT_DISABLE_KEYRING", "1");
    std::env::set_var("PERMAGENT_HENRY_MEDIA_ENABLED", "1"); // An explicit profile takes priority.
    let dir = root.join("relay");
    fs::create_dir(&dir)?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    fs::write(dir.join("native-events-token"), RELAY)?;
    fs::set_permissions(
        dir.join("native-events-token"),
        fs::Permissions::from_mode(0o600),
    )?;

    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let key = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_owned()])?;
    let pem = key.cert.pem();
    let tls = axum_server::tls_rustls::RustlsConfig::from_pem(
        pem.clone().into_bytes(),
        key.signing_key.serialize_pem().into_bytes(),
    )
    .await?;
    let socket = TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("https://{}", socket.local_addr()?);
    let calls = Arc::new(Mutex::new(Vec::new()));
    let observed = calls.clone();
    let api = Router::new()
        .route("/den/v1/schema", get(|headers: HeaderMap| async move {
            assert_eq!(headers["authorization"], format!("Bearer {BEARER}"));
            Json(json!({"ok":true,"result":{"version":1,"tools":{
                "media.request":{"idempotency_required":true,"input":{"type":"object","properties":{"title":{"type":"string"}}}},
                "media.shell":{"input":{"type":"object"}}
            }}}))
        }))
        .route("/den/v1/tools/media.request", post(move |headers: HeaderMap, Json(body): Json<Value>| {
            let observed = observed.clone();
            async move {
                assert_eq!(headers["authorization"], format!("Bearer {BEARER}"));
                assert_eq!(body["arguments"]["title"], "Fixture Film");
                observed.lock().unwrap().push((body["conversation_id"].clone(), headers["idempotency-key"].clone()));
                Json(json!({"ok":true,"result":{"job":{"id":JOB,"title":"Fixture Film","state":"queued"}}}))
            }
        }));
    let server = axum_server::from_tcp_rustls(socket.into_std()?, tls)?;
    tokio::spawn(server.serve(api.into_make_service()));
    let endpoint = format!("{origin}/den/v1");
    let new_gateway = || MediaGateway::new(endpoint.clone(), BEARER.into(), Some(pem.clone()));
    let mut gateway = new_gateway();
    gateway.events_vault = Some(dir.clone());
    assert!(MediaGateway::new(endpoint.clone(), BEARER.into(), None)
        .connect()?
        .schemas()
        .await
        .is_err());
    assert_eq!(gateway.connect()?.schemas().await?.len(), 1);
    Enrollment::PrivateMedia(gateway).save()?;

    let ollama = TcpListener::bind("127.0.0.1:0").await?;
    std::env::set_var(
        "PERMAGENT_PRIVATE_MEDIA_OLLAMA_PORT",
        ollama.local_addr()?.port().to_string(),
    );
    let model = Router::new()
        .route("/api/show", post(|| async { Json(json!({"details":{"format":"gguf"},
            "model_info":{"general.architecture":"qwen2"},"capabilities":["tools"]})) }))
        .route("/api/chat", post(|Json(body): Json<Value>| async move {
            assert_eq!(body["tools"].as_array().unwrap().len(), 1);
            assert_eq!(body["tools"][0]["function"]["name"], "media_request");
            Json(json!({"done":true,"message":{"tool_calls":[{"function":{"name":"media_request","arguments":{"title":"Fixture Film"}}}]}}))
        }));
    tokio::spawn(async move { axum::serve(ollama, model).await.unwrap() });

    let state = AppState::new(false).await?;
    let (device, _) = private_chat::phone::pair(&state.device_registry, "fixture phone");
    let socket = TcpListener::bind("127.0.0.1:0").await?;
    let hub = format!("http://{}", socket.local_addr()?);
    let app = routes::configure(state.clone()).into_make_service_with_connect_info::<SocketAddr>();
    tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
    let client = reqwest::Client::builder().no_proxy().build()?;
    let created = private_response(
        client
            .post(format!("{hub}/api/sessions"))
            .bearer_auth(&device)
            .json(&json!({"privateMedia":true})),
    )
    .await?;
    let session = created["id"].as_str().unwrap();
    let reply = || {
        client
            .post(format!("{hub}/sessions/{session}/private-media/reply"))
            .bearer_auth(&device)
    };
    let history = || {
        client
            .get(format!("{hub}/api/sessions/{session}"))
            .bearer_auth(&device)
    };
    let answer = send_turn(
        reply(),
        &device,
        &state,
        session,
        "Request Fixture Film",
        history(),
    )
    .await?;
    assert!(answer.contains(JOB), "{answer}");
    {
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, session);
        assert_eq!(calls[0].1.len(), 64);
    }
    let hash = Sha256::digest(serde_json::to_vec(&(session, JOB, "ready"))?);
    let id = format!("private-media-{}", hex::encode(hash));
    let link = format!("{origin}/Videos/0123456789abcdef0123456789abcdef/stream?Static=true");
    let packet = json!({"event_id":10,"job_id":JOB,"milestone":"ready","title":"Fixture Film","playback_url":link,"message_id":id});
    let callback = |token, payload: &Value| {
        client
            .post(format!("{hub}/api/sessions/{session}/media-events"))
            .bearer_auth(token)
            .header("Idempotency-Key", &id)
            .json(payload)
    };
    assert_eq!(callback(BEARER, &packet).send().await?.status(), 401);
    let mut foreign = packet.clone();
    foreign["playback_url"] = json!(link.replace(&origin, "https://another.example"));
    assert_eq!(callback(RELAY, &foreign).send().await?.status(), 400);
    for _ in 0..2 {
        let ack: Value = callback(RELAY, &packet)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert_eq!(ack["message_id"], id);
    }
    let messages = private_response(history()).await?;
    assert_eq!(
        messages["conversation"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["id"] == id)
            .count(),
        1
    );

    let mut replacement = new_gateway();
    replacement.events_vault = Some(dir);
    Enrollment::PrivateMedia(replacement).save()?;
    assert_eq!(callback(RELAY, &packet).send().await?.status(), 403);
    let held = send_turn(
        reply(),
        &device,
        &state,
        session,
        "Request Fixture Film",
        history(),
    )
    .await?;
    assert!(held.contains("different home server connection"), "{held}");
    assert_eq!(calls.lock().unwrap().len(), 1);
    Enrollment::Disabled.save()?;
    assert_eq!(callback(RELAY, &packet).send().await?.status(), 503);
    Ok(())
}
