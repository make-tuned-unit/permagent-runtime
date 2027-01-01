//! Real-route presence tests for the Mac app and its browser panels.
//!
//! Runs as its own integration binary because presence counts are process-wide.
//! Drives the REAL `routes::configure` over a loopback TCP socket with peer
//! `ConnectInfo`, real WebSocket clients on `/events`, and real HTTP calls to
//! `/api/desktop/*` and `/api/browser/*` with the real route timeouts intact.

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use axum::Json;
use futures::{SinkExt, StreamExt};
use permagent::events::{self, BrowserPanel, PermagentEvent, PermagentEventType};
use permagent_daemon as daemon;
use tokio_tungstenite::tungstenite::{client::IntoClientRequest, Message};

#[path = "support/phone.rs"]
mod phone;

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn open_ws(url: &str, extra_headers: &[(&'static str, &str)]) -> Socket {
    let mut request = url.into_client_request().unwrap();
    for &(name, value) in extra_headers {
        request.headers_mut().insert(name, value.parse().unwrap());
    }
    let (socket, resp) = tokio_tungstenite::connect_async(request)
        .await
        .unwrap_or_else(|e| panic!("connect {url} failed: {e}"));
    assert_eq!(resp.status(), 101, "{url} must upgrade");
    socket
}

async fn close_ws(mut socket: Socket) {
    let _ = socket.send(Message::Close(None)).await;
    drop(socket);
}

async fn wait_until(what: &str, mut cond: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if cond() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("timed out waiting for: {what}");
}

/// Emit `make_event` each round until `socket` reads a live (non-replayed)
/// frame of `event_type` matching `request_id`. Proves the socket has finished
/// its resume wait and entered the live streaming loop.
async fn wait_live(
    socket: &mut Socket,
    event_type: &str,
    request_id: &str,
    make_event: impl Fn() -> PermagentEvent,
) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        events::emit(make_event());
        let round = tokio::time::Instant::now() + Duration::from_millis(250);
        while tokio::time::Instant::now() < round {
            match tokio::time::timeout(Duration::from_millis(100), socket.next()).await {
                Ok(Some(Ok(Message::Text(text)))) => {
                    if let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) {
                        if value["type"] == event_type
                            && value.get("replayed").is_none()
                            && value["payload"]["request_id"] == request_id
                        {
                            return;
                        }
                    }
                }
                Ok(Some(Ok(_))) => {}
                Ok(Some(Err(e))) => panic!("ws error waiting for live {event_type}: {e}"),
                Ok(None) => panic!("ws closed waiting for live {event_type}"),
                Err(_) => {}
            }
        }
    }
    panic!("timed out waiting for live {event_type} ({request_id})");
}

async fn read_live_event(socket: &mut Socket, event_type: &str) -> serde_json::Value {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(200), socket.next()).await {
            Ok(Some(Ok(Message::Text(text)))) => {
                if let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) {
                    if value["type"] == event_type && value.get("replayed").is_none() {
                        return value;
                    }
                }
            }
            Ok(Some(Ok(_))) => {}
            Ok(Some(Err(e))) => panic!("ws error waiting for {event_type}: {e}"),
            Ok(None) => panic!("ws closed waiting for {event_type}"),
            Err(_) => {}
        }
    }
    panic!("timed out waiting for live {event_type}");
}

async fn mint_stream_token(client: &reqwest::Client, base: &str, bearer: &str) -> String {
    let resp = client
        .post(format!("{base}/sse-token"))
        .bearer_auth(bearer)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    body["token"].as_str().unwrap().to_string()
}

async fn desktop_status(client: &reqwest::Client, base: &str, master: &str) -> serde_json::Value {
    let resp = client
        .get(format!("{base}/api/desktop/status"))
        .bearer_auth(master)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    resp.json().await.unwrap()
}

async fn assert_refused_at_once(
    client: &reqwest::Client,
    base: &str,
    master: &str,
    path: &str,
    body: serde_json::Value,
    expected_status: u16,
) {
    let started = Instant::now();
    let resp = client
        .post(format!("{base}{path}"))
        .bearer_auth(master)
        .json(&body)
        .send()
        .await
        .unwrap();
    let elapsed = started.elapsed();
    assert_eq!(
        resp.status().as_u16(),
        expected_status,
        "{path} expected {expected_status}"
    );
    assert!(
        elapsed < Duration::from_secs(1),
        "{path} must refuse at once, took {elapsed:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_mac_app_and_its_browser_panels_count_as_attached() {
    let tmp = tempfile::tempdir().unwrap();
    std::env::set_var("PERMAGENT_PATH_ROOT", tmp.path());
    std::env::remove_var(daemon::middleware::peer_identity::PEER_VERIFICATION_ENV);

    let state = daemon::state::AppState::new(true).await.unwrap();
    let master = state.daemon_token.clone().unwrap();
    let (device_token, _view) = phone::pair(&state.device_registry, "Test iPhone");

    let app = daemon::routes::configure(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let served = app.into_make_service_with_connect_info::<SocketAddr>();
    tokio::spawn(async move { axum::serve(listener, served).await.unwrap() });

    let base = format!("http://{addr}");
    let ws_base = format!("ws://{addr}/events");
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    let device_stream = "device-minted-stream-token";
    state.stream_tokens.insert_minted(
        device_stream.to_string(),
        Instant::now() + Duration::from_secs(120),
        false,
    );
    let master_stream = mint_stream_token(&client, &base, &master).await;

    // ── 1. Non-app sockets: paired device, silent master, spoofed claims ─────
    let mut device_plain = open_ws(&format!("{ws_base}?token={device_token}"), &[]).await;
    let mut device_spoof = open_ws(
        &format!("{ws_base}?token={device_token}&client=mac_app&browser_bridge=act"),
        &[],
    )
    .await;
    let mut device_scoped_spoof = open_ws(
        &format!("{ws_base}?token={device_stream}&client=mac_app&browser_bridge=content"),
        &[],
    )
    .await;
    let mut silent_master = open_ws(&format!("{ws_base}?token={master}"), &[]).await;
    let mut proxied_master = open_ws(
        &format!("{ws_base}?token={master}&client=mac_app&browser_bridge=act"),
        &[("x-forwarded-for", "100.64.0.5")],
    )
    .await;

    // Prove every non-app socket is past its resume window and receiving live
    // events — if the route had believed any of them, its guard would be held.
    let probe_snap = || {
        PermagentEvent::new(
            PermagentEventType::BrowserSnapshotRequested,
            serde_json::json!({ "request_id": "probe-snap" }),
        )
    };
    let probe_content = || {
        PermagentEvent::new(
            PermagentEventType::BrowserContentRequested,
            serde_json::json!({ "request_id": "probe-content" }),
        )
    };
    wait_live(
        &mut device_plain,
        "browser_snapshot_requested",
        "probe-snap",
        probe_snap,
    )
    .await;
    wait_live(
        &mut device_spoof,
        "browser_snapshot_requested",
        "probe-snap",
        probe_snap,
    )
    .await;
    wait_live(
        &mut device_scoped_spoof,
        "browser_content_requested",
        "probe-content",
        probe_content,
    )
    .await;
    wait_live(
        &mut silent_master,
        "browser_snapshot_requested",
        "probe-snap",
        probe_snap,
    )
    .await;
    wait_live(
        &mut proxied_master,
        "browser_snapshot_requested",
        "probe-snap",
        probe_snap,
    )
    .await;

    let status = desktop_status(&client, &base, &master).await;
    assert_eq!(status["ui_attached"], false);
    assert!(status["summary"].as_str().unwrap().contains("closed"));
    assert!(!events::mac_app_attached());

    // Launch must NOT answer "already open" while only non-app sockets exist.
    // `launch_with` keeps this test from spawning `/Applications/Permagent.app`.
    let mut attempted_launch = false;
    let Json(launch) = daemon::routes::desktop_control::launch_with(|| {
        attempted_launch = true;
        async { Ok(Ok(())) }
    })
    .await;
    assert_eq!(launch["already_running"], false);
    #[cfg(target_os = "macos")]
    {
        assert!(attempted_launch);
        assert_eq!(launch["launched"], true);
    }
    #[cfg(not(target_os = "macos"))]
    let _ = attempted_launch;

    let act_body = serde_json::json!({
        "ref": 1,
        "action": "click",
        "webview_id": "browser-1",
        "page_url": "https://example.com/",
    });
    let nav_body = serde_json::json!({ "url": "https://example.com/" });

    assert_refused_at_once(
        &client,
        &base,
        &master,
        "/api/browser/snapshot/read",
        serde_json::json!({}),
        503,
    )
    .await;
    assert_refused_at_once(
        &client,
        &base,
        &master,
        "/api/browser/act",
        act_body.clone(),
        503,
    )
    .await;
    assert_refused_at_once(
        &client,
        &base,
        &master,
        "/api/browser/content/read",
        serde_json::json!({}),
        503,
    )
    .await;
    assert_refused_at_once(
        &client,
        &base,
        &master,
        "/api/browser/navigate",
        nav_body.clone(),
        503,
    )
    .await;

    // ── 2. Real Mac app socket (master-minted stream token, direct loopback) ─
    let mut mac_app_ws = open_ws(
        &format!("{ws_base}?token={master_stream}&client=mac_app"),
        &[],
    )
    .await;
    wait_until("mac_app_attached becomes true", events::mac_app_attached).await;

    let status = desktop_status(&client, &base, &master).await;
    assert_eq!(status["ui_attached"], true);
    assert!(status["summary"].as_str().unwrap().contains("open"));

    // Now the real HTTP launch route short-circuits safely as already open.
    let launch_resp = client
        .post(format!("{base}/api/desktop/launch"))
        .bearer_auth(&master)
        .send()
        .await
        .unwrap();
    assert_eq!(launch_resp.status(), 200);
    let launch_json: serde_json::Value = launch_resp.json().await.unwrap();
    assert_eq!(launch_json["already_running"], true);
    assert_eq!(launch_json["launched"], false);

    // Browser panel routes still refuse at once, now with 409 (app open, no panel).
    assert_refused_at_once(
        &client,
        &base,
        &master,
        "/api/browser/snapshot/read",
        serde_json::json!({}),
        409,
    )
    .await;
    assert_refused_at_once(
        &client,
        &base,
        &master,
        "/api/browser/act",
        act_body.clone(),
        409,
    )
    .await;
    assert_refused_at_once(
        &client,
        &base,
        &master,
        "/api/browser/content/read",
        serde_json::json!({}),
        409,
    )
    .await;

    // Navigate needs only the Mac app (opening a page brings the panel up).
    let nav_client = client.clone();
    let nav_base = base.clone();
    let nav_master = master.clone();
    let nav_req = nav_body.clone();
    let nav_task = tokio::spawn(async move {
        nav_client
            .post(format!("{nav_base}/api/browser/navigate"))
            .bearer_auth(&nav_master)
            .json(&nav_req)
            .send()
            .await
            .unwrap()
    });
    let nav_frame = read_live_event(&mut mac_app_ws, "browser_navigate_requested").await;
    let nav_id = nav_frame["payload"]["request_id"].as_str().unwrap();
    let ack_resp = client
        .post(format!("{base}/api/browser/navigate/{nav_id}/complete"))
        .bearer_auth(&master)
        .json(&serde_json::json!({
            "ok": true,
            "navigation_started": true,
            "requested_url": "https://example.com/",
            "webview_id": "browser-1",
            "url": "https://example.com/",
            "navigation_generation": 1,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(ack_resp.status(), 200);
    let nav_resp = nav_task.await.unwrap();
    assert_eq!(nav_resp.status(), 200);

    // ── 3. Mac app browser panel sockets admit their matching routes ─────────
    let mut act_ws = open_ws(
        &format!("{ws_base}?token={master}&browser_bridge=act&client=mac_app"),
        &[],
    )
    .await;
    wait_until("act panel attached", || {
        events::browser_panels(BrowserPanel::Act) == 1
    })
    .await;

    // Content bridge is still missing -> content/read still refuses with 409.
    assert_refused_at_once(
        &client,
        &base,
        &master,
        "/api/browser/content/read",
        serde_json::json!({}),
        409,
    )
    .await;

    // Snapshot now passes and tells the bridge how many panels are listening.
    let snap_client = client.clone();
    let snap_base = base.clone();
    let snap_master = master.clone();
    let snap_task = tokio::spawn(async move {
        snap_client
            .post(format!("{snap_base}/api/browser/snapshot/read"))
            .bearer_auth(&snap_master)
            .send()
            .await
            .unwrap()
    });
    let snap_frame = read_live_event(&mut act_ws, "browser_snapshot_requested").await;
    assert_eq!(snap_frame["payload"]["panels"], 1);
    let snap_id = snap_frame["payload"]["request_id"].as_str().unwrap();
    let snap_fulfill = client
        .post(format!("{base}/api/browser/snapshot/{snap_id}"))
        .bearer_auth(&master)
        .json(&serde_json::json!({
            "url": "https://example.com/",
            "webview_id": "browser-1",
            "elements": [],
            "truncated": false,
            "status": "ok",
            "generation": "gen-1",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(snap_fulfill.status(), 200);
    assert_eq!(snap_task.await.unwrap().status(), 200);

    // Act now passes and carries `observed` straight back to the tool.
    let act_client = client.clone();
    let act_base = base.clone();
    let act_master = master.clone();
    let act_req = act_body.clone();
    let act_task = tokio::spawn(async move {
        act_client
            .post(format!("{act_base}/api/browser/act"))
            .bearer_auth(&act_master)
            .json(&act_req)
            .send()
            .await
            .unwrap()
    });
    let act_frame = read_live_event(&mut act_ws, "browser_act_requested").await;
    let act_id = act_frame["payload"]["request_id"].as_str().unwrap();
    let act_fulfill = client
        .post(format!("{base}/api/browser/act/{act_id}"))
        .bearer_auth(&master)
        .json(&serde_json::json!({
            "ok": true,
            "observed": "changed",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(act_fulfill.status(), 200);
    let act_resp = act_task.await.unwrap();
    assert_eq!(act_resp.status(), 200);
    let act_json: serde_json::Value = act_resp.json().await.unwrap();
    assert_eq!(act_json["observed"], "changed");

    // Content panel socket admits content/read.
    let mut content_ws = open_ws(
        &format!("{ws_base}?token={master}&browser_bridge=content&client=mac_app"),
        &[],
    )
    .await;
    wait_until("content panel attached", || {
        events::browser_panels(BrowserPanel::Content) == 1
    })
    .await;

    let read_client = client.clone();
    let read_base = base.clone();
    let read_master = master.clone();
    let read_task = tokio::spawn(async move {
        read_client
            .post(format!("{read_base}/api/browser/content/read"))
            .bearer_auth(&read_master)
            .json(&serde_json::json!({}))
            .send()
            .await
            .unwrap()
    });
    let read_frame = read_live_event(&mut content_ws, "browser_content_requested").await;
    assert_eq!(read_frame["payload"]["panels"], 1);
    let read_id = read_frame["payload"]["request_id"].as_str().unwrap();
    let read_fulfill = client
        .post(format!("{base}/api/browser/content/{read_id}"))
        .bearer_auth(&master)
        .json(&serde_json::json!({
            "title": "Example",
            "url": "https://example.com/",
            "content": "Visible page body",
            "status": "ok",
            "truncated": false,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(read_fulfill.status(), 200);
    assert_eq!(read_task.await.unwrap().status(), 200);

    // ── 4. Closing the panel sockets flips browser routes back to 409 ────────
    close_ws(act_ws).await;
    close_ws(content_ws).await;
    wait_until("browser panels detached", || {
        events::browser_panels(BrowserPanel::Act) == 0
            && events::browser_panels(BrowserPanel::Content) == 0
    })
    .await;

    assert_eq!(
        desktop_status(&client, &base, &master).await["ui_attached"],
        true
    );
    assert_refused_at_once(
        &client,
        &base,
        &master,
        "/api/browser/snapshot/read",
        serde_json::json!({}),
        409,
    )
    .await;
    assert_refused_at_once(
        &client,
        &base,
        &master,
        "/api/browser/act",
        act_body.clone(),
        409,
    )
    .await;
    assert_refused_at_once(
        &client,
        &base,
        &master,
        "/api/browser/content/read",
        serde_json::json!({}),
        409,
    )
    .await;

    // ── 5. Closing the Mac app socket flips everything back to closed (503) ──
    close_ws(mac_app_ws).await;
    wait_until("mac app detached", || !events::mac_app_attached()).await;

    assert_eq!(
        desktop_status(&client, &base, &master).await["ui_attached"],
        false
    );
    assert_refused_at_once(
        &client,
        &base,
        &master,
        "/api/browser/snapshot/read",
        serde_json::json!({}),
        503,
    )
    .await;
    assert_refused_at_once(&client, &base, &master, "/api/browser/act", act_body, 503).await;
    assert_refused_at_once(
        &client,
        &base,
        &master,
        "/api/browser/content/read",
        serde_json::json!({}),
        503,
    )
    .await;
    assert_refused_at_once(
        &client,
        &base,
        &master,
        "/api/browser/navigate",
        nav_body,
        503,
    )
    .await;

    // Keep the non-app sockets alive until the end so the final assertions
    // prove they STILL do not count.
    drop((
        device_plain,
        device_spoof,
        device_scoped_spoof,
        silent_master,
        proxied_master,
    ));
}
