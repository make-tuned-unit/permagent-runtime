//! Helpers for the meetings stress scenarios.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use permagent::config::paths::Paths;
use permagent::meetings::{self, NewAttendee, NewMeetingMeta};
use permagent::meeting_triage::{self, MeetingSaveResult};
use sqlx::{Pool, Sqlite};
use tower::ServiceExt;

// ---------------------------------------------------------------------------
// REPLICA of the native pump's wire format. The Tauri crate is excluded from
// the workspace, so this is copied from ui/desktop/src-tauri/src/meeting_pump.rs:
//   * `ChunkUpload::fields` (lines 139-154): meetingId, track, offsetMs,
//     clearMs, then optional language, vocabulary;
//   * `multipart_body` (lines 88-108): every text part first, `file` last;
//   * the request is assembled at line 336 (`multipart_body(&boundary, ...)`).
// The scenario `pump_part_order_replica_matches_the_source` fails if the source
// drifts from this replica.
// ---------------------------------------------------------------------------

pub fn pump_fields(
    meeting_id: &str,
    track: &str,
    offset_ms: u64,
    clear_ms: u64,
    language: Option<&str>,
    vocabulary: Option<&str>,
) -> Vec<(&'static str, String)> {
    let mut fields = vec![
        ("meetingId", meeting_id.to_string()),
        ("track", track.to_string()),
        ("offsetMs", offset_ms.to_string()),
        ("clearMs", clear_ms.to_string()),
    ];
    if let Some(language) = language {
        fields.push(("language", language.to_string()));
    }
    if let Some(vocabulary) = vocabulary {
        fields.push(("vocabulary", vocabulary.to_string()));
    }
    fields
}

pub fn pump_multipart_body(boundary: &str, fields: &[(&str, &str)], wav: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(wav.len() + 256 * (fields.len() + 2));
    for (name, value) in fields {
        body.extend_from_slice(
            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n")
                .as_bytes(),
        );
        body.extend_from_slice(value.as_bytes());
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; \
             filename=\"chunk.wav\"\r\nContent-Type: audio/wav\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(wav);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    body
}

/// 16 kHz mono 16-bit PCM WAV of a deterministic tone (same layout as the pump's `encode_wav`).
pub fn wav_bytes(samples: usize) -> Vec<u8> {
    let data_len = (samples * 2) as u32;
    let mut wav = Vec::new();
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_len).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16_u32.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes());
    wav.extend_from_slice(&16_000_u32.to_le_bytes());
    wav.extend_from_slice(&32_000_u32.to_le_bytes());
    wav.extend_from_slice(&2_u16.to_le_bytes());
    wav.extend_from_slice(&16_u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    for i in 0..samples {
        let v = (((i % 80) as i32 - 40) * 300) as i16;
        wav.extend_from_slice(&v.to_le_bytes());
    }
    wav
}

pub const BOUNDARY: &str = "permagent-meeting-stressboundary0001";

pub async fn post_transcribe(
    app: axum::Router,
    body: Vec<u8>,
) -> (StatusCode, serde_json::Value, String) {
    let request = Request::builder()
        .method("POST")
        .uri("/api/dictation/transcribe")
        .header(
            "content-type",
            format!("multipart/form-data; boundary={BOUNDARY}"),
        )
        .body(Body::from(body))
        .unwrap();
    let response = app.oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let text = String::from_utf8_lossy(&bytes).to_string();
    let json = serde_json::from_str(&text).unwrap_or(serde_json::Value::Null);
    (status, json, text)
}

/// Audio bytes the route handed to the (hooked) transcriber, in call order.
pub static CAPTURED: std::sync::Mutex<Vec<Vec<u8>>> = std::sync::Mutex::new(Vec::new());

pub fn install_transcribe_hook() {
    let hook: permagent_daemon::routes::dictation::TranscribeHook = Box::new(|audio: &[u8]| {
        CAPTURED.lock().unwrap().push(audio.to_vec());
        Ok("hello from the stub transcriber".to_string())
    });
    assert!(
        permagent_daemon::routes::dictation::TRANSCRIBE_HOOK
            .set(hook)
            .is_ok(),
        "hook already installed"
    );
}

pub fn captured() -> Vec<Vec<u8>> {
    CAPTURED.lock().unwrap().clone()
}

// ---------------------------------------------------------------------------
// Triage fixtures (sandbox sqlite through the process-global session pool)
// ---------------------------------------------------------------------------

pub async fn sandbox_pool() -> Pool<Sqlite> {
    for dir in [
        Paths::spectral_dir(),
        Paths::brain_dir(),
        Paths::inbox_dir(),
        Paths::logs_dir(),
    ] {
        std::fs::create_dir_all(dir).unwrap();
    }
    permagent::session::SessionManager::instance()
        .pool_clone()
        .await
        .expect("sandbox session pool")
}

pub const BODY: &str = "You: hello\n\nOthers: we will send the quote on Friday";

pub async fn person(pool: &Pool<Sqlite>, name: &str, email: &str) -> String {
    let canonical = format!("person:{}", name.to_lowercase().replace(' ', "-"));
    permagent::people::upsert_person(
        pool,
        &canonical,
        name,
        &permagent::people::PersonAttrs {
            email: Some(email.to_string()),
            role: Some("Buyer".to_string()),
            company: Some("Acme".to_string()),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .entity_uuid
}

pub fn confirmed(entity: &str, name: &str) -> NewAttendee {
    NewAttendee {
        entity_uuid: Some(entity.to_string()),
        display_name: name.to_string(),
        email: None,
        source: "manual".to_string(),
        unlink: false,
    }
}

pub fn name_only(name: &str) -> NewAttendee {
    NewAttendee {
        entity_uuid: None,
        display_name: name.to_string(),
        email: None,
        source: "manual".to_string(),
        unlink: false,
    }
}

pub const PROJECT: &str = permagent::projects::PERSONAL_PROJECT_ID;

pub async fn save(
    pool: &Pool<Sqlite>,
    recording: &str,
    body: &str,
    attendees: Vec<NewAttendee>,
) -> MeetingSaveResult {
    let meta = NewMeetingMeta {
        title: Some("Pricing sync".to_string()),
        started_at: Some("2026-11-18T15:00:00Z".to_string()),
        ended_at: Some("2026-11-18T15:45:00Z".to_string()),
        attendees: Some(attendees),
        ..Default::default()
    };
    meeting_triage::save_meeting_note_with_meta(
        pool,
        None,
        PROJECT,
        recording,
        true,
        Some("Pricing sync"),
        body,
        Some(&meta),
    )
    .await
    .unwrap_or_else(|e| panic!("save failed: {}", e.message()))
}

pub async fn attendee_ids(pool: &Pool<Sqlite>, recording: &str) -> Vec<String> {
    meetings::list_attendees(pool, recording)
        .await
        .unwrap()
        .into_iter()
        .map(|a| a.id)
        .collect()
}

/// What a finished model answer looks like once the triage stored it.
pub fn extraction(
    ids: &[String],
    summary: &str,
    todos: serde_json::Value,
    people: serde_json::Value,
) -> serde_json::Value {
    serde_json::json!({
        "summary_markdown": summary,
        "todos": todos,
        "people": people,
        "attendee_ids": ids,
    })
}

/// Store a result on the triage row exactly as `persist_canonical_result` does
/// (raw SQL: that function is crate-private). This is the no-model stand-in for
/// "the write-up call answered".
pub async fn store_result(pool: &Pool<Sqlite>, triage_id: &str, result: &str) {
    sqlx::query(
        "UPDATE meeting_triage SET result_json = ?, writeup_provider = 'stub',
         writeup_model = 'stub-model', writeup_privacy = 'local_only',
         privacy_route = 'local_only' WHERE id = ?",
    )
    .bind(result)
    .bind(triage_id)
    .execute(pool)
    .await
    .unwrap();
}

pub async fn count(pool: &Pool<Sqlite>, sql: &str, bind: &str) -> i64 {
    sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(sql.to_string()))
        .bind(bind)
        .fetch_one(pool)
        .await
        .unwrap()
}

pub async fn count0(pool: &Pool<Sqlite>, sql: &str) -> i64 {
    sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(sql.to_string()))
        .fetch_one(pool)
        .await
        .unwrap_or(-1)
}

pub fn set_local_only() {
    permagent::config::Config::global()
        .set_param(permagent::meeting_writeup::MEETING_WRITEUP_LOCAL_ONLY_KEY, true)
        .expect("set local-only");
}
