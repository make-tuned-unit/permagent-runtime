//! Revoking a phone ends the streams it holds, and `/events` and Face ID
//! refusals leave audit rows. Through the real `routes::configure` on a
//! loopback socket, since `/events` is a WebSocket.

use std::time::Duration;

use axum::body::{Body, BodyDataStream};
use axum::http::Request;
use axum::Router;
use futures::StreamExt;
use permagent::config::GooseMode;
use permagent::events;
use permagent::session::SessionType;
use permagent_daemon as daemon;
use permagent_daemon::routes::reply::MessageEvent;
use tokio_tungstenite::tungstenite::{client::IntoClientRequest, Message};
use tower::ServiceExt;

#[path = "support/phone.rs"]
mod phone;

/// For a machine that runs other suites too: a stream that is never ended
/// still fails, only later.
const LONG_ENOUGH: Duration = Duration::from_secs(20);

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn open(url: &str, token: &str) -> Result<Socket, u16> {
    let mut request = url.into_client_request().unwrap();
    let bearer = format!("Bearer {token}").parse().unwrap();
    request.headers_mut().insert("authorization", bearer);
    match tokio_tungstenite::connect_async(request).await {
        Ok((socket, _)) => Ok(socket),
        Err(tokio_tungstenite::tungstenite::Error::Http(r)) => Err(r.status().as_u16()),
        Err(error) => panic!("{error}"),
    }
}

/// What arrives until `wanted` does (true) or the stream ends (false).
async fn socket_reads(socket: &mut Socket, wanted: &str, seen: &mut String) -> bool {
    let read = async {
        while !seen.contains(wanted) {
            match socket.next().await {
                Some(Ok(Message::Text(text))) => seen.push_str(&text),
                Some(Ok(Message::Close(_)) | Err(_)) | None => return false,
                Some(Ok(_)) => {}
            }
        }
        true
    };
    tokio::time::timeout(LONG_ENOUGH, read)
        .await
        .expect("neither the event nor the end")
}

async fn session_stream(app: &Router, id: &str, token: &str) -> BodyDataStream {
    let request = Request::get(format!("/sessions/{id}/events"))
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), 200);
    response.into_body().into_data_stream()
}

async fn stream_reads(stream: &mut BodyDataStream, wanted: &str, seen: &mut String) -> bool {
    let read = async {
        while !seen.contains(wanted) {
            match stream.next().await {
                Some(Ok(chunk)) => seen.push_str(&String::from_utf8_lossy(&chunk)),
                _ => return false,
            }
        }
        true
    };
    tokio::time::timeout(LONG_ENOUGH, read)
        .await
        .expect("neither the event nor the end")
}

/// One test function: the config and session stores are per-process singletons.
#[tokio::test(flavor = "multi_thread")]
async fn a_revoked_phone_stops_receiving() {
    let tmp = tempfile::tempdir().unwrap();
    std::env::set_var("PERMAGENT_PATH_ROOT", tmp.path());
    std::env::remove_var(daemon::middleware::peer_identity::PEER_VERIFICATION_ENV);

    let state = daemon::state::AppState::new(true).await.unwrap();
    let master = state.daemon_token.clone().unwrap();
    let (lost, lost_view) = phone::pair(&state.device_registry, "Lost phone");
    let (kept, kept_view) = phone::pair(&state.device_registry, "Kept phone");
    let app = daemon::routes::configure(state.clone());

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/events", listener.local_addr().unwrap());
    let served = app
        .clone()
        .into_make_service_with_connect_info::<std::net::SocketAddr>();
    tokio::spawn(async move { axum::serve(listener, served).await.unwrap() });

    let session = state
        .session_manager()
        .create_session(
            tmp.path().into(),
            "streams".into(),
            SessionType::User,
            GooseMode::Auto,
        )
        .await
        .unwrap()
        .id;
    let bus = state.get_or_create_event_bus(&session).await;

    let mut sockets = Vec::new();
    let mut streams = Vec::new();
    for token in [&lost, &kept, &master] {
        sockets.push((open(&url, token).await.unwrap(), String::new()));
        streams.push((session_stream(&app, &session, token).await, String::new()));
    }

    let say = |word: &str| {
        events::emit(events::decision_created(word, "unblock", 2));
        let (bus, error) = (bus.clone(), word.to_string());
        async move { bus.publish(None, MessageEvent::Error { error }).await }
    };
    say("word-before").await;
    for (socket, seen) in &mut sockets {
        assert!(socket_reads(socket, "word-before", seen).await);
    }
    for (stream, seen) in &mut streams {
        assert!(stream_reads(stream, "word-before", seen).await);
    }

    state.device_registry.revoke(&lost_view.id).unwrap();
    say("word-after").await;

    let (socket, seen) = &mut sockets[0];
    assert!(!socket_reads(socket, "word-after", seen).await, "{seen}");
    let (stream, seen) = &mut streams[0];
    assert!(!stream_reads(stream, "word-after", seen).await, "{seen}");
    for (socket, seen) in &mut sockets[1..] {
        assert!(socket_reads(socket, "word-after", seen).await, "kept open");
    }
    for (stream, seen) in &mut streams[1..] {
        assert!(stream_reads(stream, "word-after", seen).await, "kept open");
    }

    // ── Audit rows ───────────────────────────────────────────────────────────
    assert_eq!(open(&url, &lost).await.err(), Some(401));
    let unsigned = Request::post("/config/upsert")
        .header("authorization", format!("Bearer {kept}"))
        .header("content-type", "application/json")
        .body(Body::from(
            r#"{"key":"initiative_enabled","value":true,"is_secret":false}"#,
        ))
        .unwrap();
    let answer = app.clone().oneshot(unsigned).await.unwrap();
    assert_eq!(answer.status(), 428);

    let pool = state.session_manager().pool_clone().await.unwrap();
    let rows: Vec<(String, Option<String>, String, i64)> = permagent::sqlx::query_as(
        "SELECT path, principal, outcome, status FROM daemon_auth_audit ORDER BY rowid",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    let count = |path: &str, who: Option<&str>, outcome: &str, status: i64| {
        rows.iter()
            .filter(|r| r.0 == path && r.1.as_deref() == who && r.2 == outcome && r.3 == status)
            .count()
    };
    for who in [&lost_view.id, &kept_view.id] {
        assert_eq!(
            count("/events", Some(who), "admitted", 101),
            1,
            "one row for each opening: {rows:?}"
        );
    }
    assert_eq!(count("/events", None, "denied", 401), 1, "{rows:?}");
    assert_eq!(
        rows.iter().filter(|r| r.0 == "/events").count(),
        3,
        "nothing for the Mac or per event: {rows:?}"
    );
    assert_eq!(
        count("/config/upsert", Some(&kept_view.id), "denied", 428),
        1,
        "{rows:?}"
    );
}
