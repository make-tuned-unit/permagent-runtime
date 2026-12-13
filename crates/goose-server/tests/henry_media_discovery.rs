//! Opt-in paired private-chat exercise with a real local model and an inert MCP release index.
//! Run with `cargo test -p permagent-daemon --test henry_media_discovery -- --ignored --nocapture`.
#![cfg(unix)]

use anyhow::{ensure, Context, Result};
use permagent::conversation::message::Message;
use permagent_daemon::{routes, state::AppState};
use reqwest::{Client, RequestBuilder};
use serde_json::{json, Value};
use std::{
    fs,
    net::SocketAddr,
    os::unix::fs::{symlink, PermissionsExt},
    path::PathBuf,
    time::Duration,
};

async fn private_response(response: RequestBuilder) -> Result<Value> {
    let response = response.send().await?.error_for_status()?;
    ensure!(
        response
            .headers()
            .get("x-permagent-private-media")
            .is_some_and(|v| v == "1"),
        "the hub did not acknowledge private media"
    );
    Ok(response.json().await?)
}

async fn send_turn(
    request: RequestBuilder,
    state: &AppState,
    session: &str,
    text: &str,
    history: RequestBuilder,
) -> Result<String> {
    let id = uuid::Uuid::now_v7().to_string();
    let ack = request
        .json(&json!({"request_id":id,"user_message":Message::user().with_text(text)}))
        .send()
        .await?
        .error_for_status()?;
    ensure!(
        ack.json::<Value>().await?["request_id"] == id,
        "unexpected turn acknowledgement"
    );
    let bus = state.get_or_create_event_bus(session).await;
    tokio::time::timeout(Duration::from_secs(190), async {
        while bus.active_request_ids().await.contains(&id) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await?;
    let transcript = private_response(history).await?;
    let last = transcript["conversation"]
        .as_array()
        .and_then(|m| m.last())
        .context("empty transcript")?;
    ensure!(last["role"] == "assistant", "missing assistant reply");
    Ok(serde_json::from_value::<Message>(last.clone())?.as_concat_text())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires local Ollama gemma4:e4b-it-qat and a revision 3 HomeServer checkout"]
async fn paired_discovery_selects_only_the_displayed_candidate() -> Result<()> {
    let schema = std::env::var_os("PERMAGENT_HENRY_MEDIA_SCHEMA_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            dirs::home_dir().map(|p| {
                p.join("Library/Application Support/HenryHomeLab/permagent-media/current/media")
            })
        })
        .context("set PERMAGENT_HENRY_MEDIA_SCHEMA_DIR to the HomeServer media directory")?;
    let tmp = tempfile::tempdir()?;
    let home = tmp.path().canonicalize()?;
    let root = home.join("Library/Application Support/HenryHomeLab/permagent-media");
    let release = root.join("releases/stub");
    fs::create_dir_all(release.join("scripts"))?;
    fs::create_dir_all(release.join("media"))?;
    for file in ["integration_schema.py", "integration_store.py"] {
        fs::copy(schema.join(file), release.join("media").join(file))?;
    }
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700))?;
    let scripts = schema
        .parent()
        .context("expected HomeServer media directory")?
        .join("scripts");
    fs::copy(
        scripts.join("permagent-media-mcp.py"),
        release.join("scripts/homeserver_mcp.py"),
    )?;
    fs::copy(
        scripts.join("permagent_media_events.py"),
        release.join("scripts/permagent_media_events.py"),
    )?;
    fs::write(
        release.join("scripts/permagent-media-mcp.py"),
        include_bytes!("fixtures/henry_media_stub.py"),
    )?;
    symlink("releases/stub", root.join("current"))?;

    // This integration-test binary runs a single case. Every device, session and call lives in the temp home.
    std::env::set_var("HOME", &home);
    std::env::set_var("PERMAGENT_PATH_ROOT", home.join("runtime"));
    std::env::set_var("PERMAGENT_DISABLE_KEYRING", "1");
    std::env::set_var("PERMAGENT_HENRY_MEDIA_ENABLED", "1");
    let state = AppState::new(false).await?;
    let (device, _) = state
        .device_registry
        .pair("fixture phone")
        .expect("pair isolated device");
    let router =
        routes::configure(state.clone()).into_make_service_with_connect_info::<SocketAddr>();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(async move { axum::serve(listener, router).await });
    let client = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let created = private_response(
        client
            .post(format!("{base}/api/sessions"))
            .bearer_auth(&device)
            .json(&json!({"privateMedia":true})),
    )
    .await?;
    let session = created["id"]
        .as_str()
        .context("missing private session id")?;
    let reply = || {
        client
            .post(format!("{base}/sessions/{session}/private-media/reply"))
            .bearer_auth(&device)
    };
    let history = || {
        client
            .get(format!("{base}/api/sessions/{session}"))
            .bearer_auth(&device)
    };
    let calls = || -> Result<Vec<Value>> {
        fs::read_to_string(release.join("calls.jsonl"))?
            .lines()
            .map(|l| Ok(serde_json::from_str(l)?))
            .collect()
    };

    let listed = send_turn(
        reply(),
        &state,
        session,
        "Can you look up what releases of Arrival from 2016 are out there? Ideally 4K.",
        history(),
    )
    .await?;
    eprintln!("Discovery reply\n{listed}");
    let search = calls()?;
    assert_eq!(search.len(), 1);
    assert_eq!(search[0]["name"], "search_releases");
    assert!(search[0]["idempotency_key"].is_null());
    assert_eq!(search[0]["session"], session);
    assert!(search[0]["arguments"]["query"]
        .as_str()
        .unwrap_or_default()
        .to_lowercase()
        .contains("arrival"));
    assert!(listed.contains("1. “Arrival 2016 2160p UHD HDR HEVC”"));
    assert!(listed.contains("2. “Arrival 2016 1080p BluRay x264”"));
    assert!(
        !listed.contains("3. ")
            && !listed.contains("index.invalid")
            && !listed.contains(&"1".repeat(64))
    );

    let chosen = send_turn(reply(), &state, session, "Request option 2", history()).await?;
    let all = calls()?;
    eprintln!(
        "Selection reply\n{chosen}\nStub calls\n{}",
        serde_json::to_string_pretty(&all)?
    );
    assert_eq!(all.len(), 2);
    assert_eq!(all[1]["name"], "request");
    assert_eq!(all[1]["session"], session);
    assert_eq!(all[1]["arguments"]["candidate_id"], "2".repeat(64));
    assert!(chosen.contains("Arrival is waiting for authorization. Job "));
    assert!(all[1]["idempotency_key"]
        .as_str()
        .is_some_and(|k| k.len() == 64));
    let journal = rusqlite::Connection::open_with_flags(
        root.join("events.sqlite"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let job: String = journal.query_row(
        "SELECT job FROM bindings WHERE conversation = ?1",
        [session],
        |r| r.get(0),
    )?;
    assert!(
        chosen.contains(&job),
        "the adapter must bind the job shown in chat"
    );
    server.abort();
    Ok(())
}
