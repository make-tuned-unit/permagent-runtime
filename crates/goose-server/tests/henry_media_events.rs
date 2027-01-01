//! The paired consumer -> native conversation path, using only temporary enrollment,
//! a real loopback listener and the production route/middleware/database.
#![cfg(unix)]

use axum::{
    body::{to_bytes, Body},
    extract::ConnectInfo,
    http::{Request, StatusCode},
};
use permagent::{config::GooseMode, events, session::SessionType};
use permagent_daemon::{routes, state::AppState};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{fs, net::SocketAddr, os::unix::fs::PermissionsExt};
use tower::ServiceExt;

const DELIVERY_TOKEN: &str = "synthetic-enrollment-delivery-secret-12345";
const JOB: &str = "123e4567-e89b-12d3-a456-426614174000";
const LINK: &str =
    "https://100.118.4.87:8920/Videos/0123456789abcdef0123456789abcdef/stream?Static=true";

fn packet(session: &str, milestone: &str, event_id: i64) -> Value {
    let identity = serde_json::to_vec(&(session, JOB, milestone)).unwrap();
    let id = format!("henry-media-{}", hex::encode(Sha256::digest(identity)));
    json!({"event_id":event_id, "job_id":JOB, "milestone":milestone, "title":"Big Buck Bunny",
           "playback_url":(milestone == "ready").then_some(LINK), "message_id":id})
}

fn post(uri: &str, packet: &Value, token: &str) -> axum::http::request::Builder {
    Request::post(uri)
        .header("host", "127.0.0.1")
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {token}"))
        .header("idempotency-key", packet["message_id"].as_str().unwrap())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn paired_delivery_is_private_atomic_and_idempotent() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().canonicalize().unwrap();
    let vault = home.join("paired");
    fs::create_dir(&vault).unwrap();
    fs::set_permissions(&vault, fs::Permissions::from_mode(0o700)).unwrap();
    std::env::set_var("HOME", &home);
    std::env::set_var("PERMAGENT_PATH_ROOT", home.join("runtime"));
    std::env::set_var("PERMAGENT_DISABLE_KEYRING", "1");
    std::env::set_var("PERMAGENT_HENRY_MEDIA_VAULT", &vault);
    let token_path = vault.join("native-events-token");
    fs::write(&token_path, DELIVERY_TOKEN).unwrap();
    fs::set_permissions(&token_path, fs::Permissions::from_mode(0o600)).unwrap();

    let state = AppState::new(false).await.unwrap();
    let session = state
        .session_manager()
        .create_session(
            home.clone(),
            "Test chat".into(),
            SessionType::User,
            GooseMode::Auto,
        )
        .await
        .unwrap()
        .id;
    let master = state.daemon_token.as_deref().unwrap();
    let (device, _) = state.device_registry.pair("test phone").unwrap();
    let app = routes::configure(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = app
        .clone()
        .into_make_service_with_connect_info::<SocketAddr>();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let uri = format!("/api/sessions/{session}/media-events");
    let url = format!("http://{addr}{uri}");
    let send = |data: Value, token: &str| {
        client
            .post(&url)
            .bearer_auth(token)
            .header("idempotency-key", data["message_id"].as_str().unwrap())
            .json(&data)
            .send()
    };
    let data = packet(&session, "queued", 11);
    for token in [master, device.as_str()] {
        assert_eq!(
            send(data.clone(), token).await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
    }
    let other = client
        .get(format!("http://{addr}/api/sessions"))
        .bearer_auth(DELIVERY_TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(other.status(), StatusCode::UNAUTHORIZED);

    for (peer, forwarded) in [("100.64.0.10:1234", false), ("127.0.0.1:1234", true)] {
        let mut req = post(&uri, &data, DELIVERY_TOKEN)
            .extension(ConnectInfo(peer.parse::<SocketAddr>().unwrap()));
        if forwarded {
            req = req.header("forwarded", "for=192.0.2.6");
        }
        let res = app
            .clone()
            .oneshot(req.body(Body::from(data.to_string())).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::FORBIDDEN);
    }
    // Even a local Host and a trusted forwarding header cannot stand in for transport peer metadata.
    let res = app
        .clone()
        .oneshot(
            post(&uri, &data, DELIVERY_TOKEN)
                .body(Body::from(data.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(!res.status().is_success());

    let journal_path = vault.join("events.sqlite");
    let journal = rusqlite::Connection::open(&journal_path).unwrap();
    fs::set_permissions(&journal_path, fs::Permissions::from_mode(0o600)).unwrap();
    journal.execute_batch("CREATE TABLE bindings(conversation TEXT NOT NULL,job TEXT NOT NULL,cursor INTEGER NOT NULL DEFAULT 0,done INTEGER NOT NULL DEFAULT 0,PRIMARY KEY(conversation,job))").unwrap();
    assert_eq!(
        send(data.clone(), DELIVERY_TOKEN).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    journal
        .execute(
            "INSERT INTO bindings(conversation,job) VALUES (?1,?2)",
            [&session, JOB],
        )
        .unwrap();
    fs::set_permissions(&token_path, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(
        send(data.clone(), DELIVERY_TOKEN).await.unwrap().status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    fs::set_permissions(&token_path, fs::Permissions::from_mode(0o600)).unwrap();

    let mut hub = events::subscribe();
    let (a, b) = tokio::join!(
        send(data.clone(), DELIVERY_TOKEN),
        send(data.clone(), DELIVERY_TOKEN)
    );
    for result in [a, b] {
        let ack = result.unwrap();
        assert_eq!(ack.status(), StatusCode::OK);
        assert_eq!(
            ack.json::<Value>().await.unwrap(),
            json!({"event_id":11,"message_id":data["message_id"]})
        );
    }

    let pool = state.session_manager().pool_clone().await.unwrap();
    // Force a write failure AFTER the private message insert, then retry successfully.
    sqlx::query("CREATE TRIGGER fail_receipt BEFORE INSERT ON henry_media_event_receipts BEGIN SELECT RAISE(ABORT, 'fixture'); END").execute(&pool).await.unwrap();
    let ready = packet(&session, "ready", 12);
    assert_eq!(
        send(ready.clone(), DELIVERY_TOKEN).await.unwrap().status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    let before: i64 =
        sqlx::query_scalar("SELECT count(*) FROM henry_media_transcript WHERE session_id=?")
            .bind(&session)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(before, 1);
    sqlx::query("DROP TRIGGER fail_receipt")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        send(ready.clone(), DELIVERY_TOKEN).await.unwrap().status(),
        StatusCode::OK
    );
    let mut conflict = ready.clone();
    conflict["title"] = json!("changed");
    assert_eq!(
        send(conflict, DELIVERY_TOKEN).await.unwrap().status(),
        StatusCode::CONFLICT
    );
    let mut reused_source_id = packet(&session, "started", 12);
    assert_eq!(
        send(reused_source_id.clone(), DELIVERY_TOKEN)
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    reused_source_id["event_id"] = json!(13);
    reused_source_id["message_id"] = json!("wrong");
    assert_eq!(
        send(reused_source_id, DELIVERY_TOKEN)
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );

    let managed = state
        .session_manager()
        .get_session(&session, true)
        .await
        .unwrap()
        .conversation
        .unwrap();
    assert_eq!(managed.messages().len(), 2);
    for m in managed.messages() {
        assert!(m.is_user_visible() && !m.is_agent_visible());
        assert!(!m.as_concat_text().contains("Big Buck Bunny"));
        assert!(!m.as_concat_text().contains(LINK));
    }
    let get = Request::get(format!("/api/sessions/{session}"))
        .header("authorization", format!("Bearer {device}"))
        .body(Body::empty())
        .unwrap();
    let res = app.oneshot(get).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    // A phone gets chosen fields of a chat, not the whole session.
    let read: Value =
        serde_json::from_slice(&to_bytes(res.into_body(), 256_000).await.unwrap()).unwrap();
    assert!(read.get("working_dir").is_none(), "{read}");
    let hydrated: permagent::conversation::Conversation =
        serde_json::from_value(read["conversation"].clone()).unwrap();
    assert_eq!(
        hydrated.messages()[0].as_concat_text(),
        "Queued for download. Big Buck Bunny"
    );
    let final_message = &hydrated.messages()[1];
    assert!(final_message.is_user_visible() && !final_message.is_agent_visible());
    assert_eq!(final_message.id.as_deref(), ready["message_id"].as_str());
    assert_eq!(
        final_message.as_concat_text(),
        format!("Ready to watch in Jellyfin. Big Buck Bunny\n{LINK}")
    );

    let mut notices = 0;
    while let Ok(event) = hub.try_recv() {
        if event.event_type == events::PermagentEventType::SessionMessageAppended {
            assert_eq!(event.payload, json!({"session_id":session}));
            notices += 1;
        }
    }
    assert_eq!(notices, 2);
    let cursor: i64 = journal
        .query_row("SELECT cursor FROM bindings", [], |row| row.get(0))
        .unwrap();
    assert_eq!(cursor, 0);
    // A worker can restart after the HTTP acknowledgement. Its durable handoff coalesces
    // per conversation and clearing an older generation cannot race away a newer one.
    use permagent::session::media_receipt::{clear_alert, pending_alerts, record, Delivery};
    assert!(pending_alerts(&pool).await.unwrap().is_empty());
    sqlx::query("CREATE TRIGGER fail_outbox BEFORE INSERT ON henry_media_alert_outbox BEGIN SELECT RAISE(ABORT, 'fixture'); END").execute(&pool).await.unwrap();
    let admit = |event, id: &'static str| {
        record(&pool, &session, event, id, "digest", "Fixture".into(), true)
    };
    assert!(admit(20, "synthetic-20").await.is_err());
    let failed: i64 =
        sqlx::query_scalar("SELECT count(*) FROM henry_media_event_receipts WHERE event_id=20")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(failed, 0);
    let failed_messages: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM henry_media_transcript WHERE message_id='synthetic-20'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(failed_messages, 0);
    sqlx::query("DROP TRIGGER fail_outbox")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(admit(20, "synthetic-20").await.unwrap(), Delivery::Appended);
    let reopened = sqlx::SqlitePool::connect_with(
        sqlx::sqlite::SqliteConnectOptions::new()
            .filename(permagent::config::paths::Paths::spectral_db()),
    )
    .await
    .unwrap();
    let pending = pending_alerts(&reopened).await.unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].0, session);
    assert_eq!(admit(20, "synthetic-20").await.unwrap(), Delivery::Replayed);
    assert_eq!(pending_alerts(&reopened).await.unwrap(), pending);
    assert_eq!(admit(21, "synthetic-21").await.unwrap(), Delivery::Appended);
    let newer = pending_alerts(&reopened).await.unwrap();
    assert_eq!(newer.len(), 1);
    assert_ne!(newer[0].1, pending[0].1);
    clear_alert(&reopened, &session, &pending[0].1)
        .await
        .unwrap();
    assert_eq!(pending_alerts(&pool).await.unwrap(), newer);
    clear_alert(&reopened, &session, &newer[0].1).await.unwrap();
    assert!(pending_alerts(&pool).await.unwrap().is_empty());
    server.abort();
}
