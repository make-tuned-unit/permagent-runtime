//! Dictation transcription route.
//!
//! `POST /api/dictation/transcribe` — multipart upload of a short audio clip
//! (the browser records mic PCM and encodes it as WAV so it decodes cleanly on
//! any build). The clip is transcribed **locally** via the on-device Whisper
//! model and the plain text is returned. This is the "give me back text"
//! primitive the conversational voice loop (`useVoice`) never exposed: it lets
//! surfaces like the project Notes composer offer a Dictate button without
//! standing up a bespoke audio pipeline.
//!
//! Transcription is local-only (the `local-inference` feature, on by default).
//! When that feature is absent, or no local Whisper model is configured, the
//! route answers `503` with a clear message the UI can surface — never a bare
//! `500` that reads as "dictation is broken".

use crate::state::AppState;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Multipart, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
#[cfg(feature = "local-inference")]
#[path = "dictation_status.rs"]
mod status_probe;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// 25 MB — a generous ceiling for a dictated clip (minutes of 16-bit WAV),
/// well under anything that would stall local transcription.
const MAX_AUDIO_SIZE: usize = 25 * 1024 * 1024;
/// The request around the audio. The Face ID check buffers up to this too.
pub(crate) const BODY_LIMIT: usize = MAX_AUDIO_SIZE * 2;

/// The model bundled in the shipped app (see scripts/copy-whisper-model.sh).
/// "base" is the size/quality sweet spot for dictation.
#[cfg(feature = "local-inference")]
const BUNDLED_MODEL_ID: &str = "base";

#[derive(Serialize)]
pub struct TranscribeResponse {
    /// The transcribed text (may be empty for silence / too-short audio).
    pub text: String,
}

pub fn routes(state: Arc<AppState>) -> Router {
    Router::new()
        .route(
            "/api/dictation/transcribe",
            post(transcribe_handler).layer(DefaultBodyLimit::max(BODY_LIMIT)),
        )
        .route("/api/dictation/provision", post(provision_handler))
        .route("/api/dictation/status", get(status_handler))
        .with_state(state)
}

/// Availability only: no model loading, download, inference, or explicit config writes.
/// The shared Config reader may initialize, recover, or migrate its configuration.
#[derive(Serialize)]
struct DictationStatus {
    status: &'static str,
    reason: &'static str,
    model: Option<String>,
    inference_verified: bool,
}

async fn status_handler() -> Json<DictationStatus> {
    #[cfg(not(feature = "local-inference"))]
    let (reason, model) = ("feature_disabled", None);
    #[cfg(feature = "local-inference")]
    let (reason, model) = {
        use permagent::config::{Config, ConfigError};
        match Config::global()
            .get_param::<String>(permagent::dictation::whisper::LOCAL_WHISPER_MODEL_CONFIG_KEY)
        {
            Err(ConfigError::NotFound(_)) => ("not_configured", None),
            Err(_) => ("config_unavailable", None),
            Ok(id) if id.trim().is_empty() => ("not_configured", None),
            Ok(id) => match permagent::dictation::whisper::get_model(&id) {
                Some(model) => (
                    status_probe::model_file_reason(&model.local_path()),
                    Some(model.id.to_string()),
                ),
                // Never echo an unsupported config value (it could contain a path).
                None => ("unsupported_model", None),
            },
        }
    };
    Json(DictationStatus {
        status: if reason == "model_available" {
            "available"
        } else {
            "unavailable"
        },
        reason,
        model,
        inference_verified: false,
    })
}

#[derive(Deserialize)]
pub struct ProvisionRequest {
    /// Absolute path to the bundled model, resolved by the frontend via Tauri
    /// `resolveResource('whisper/whisper-base-q8_0.gguf')`.
    pub bundled_path: String,
}

#[derive(Serialize)]
pub struct ProvisionResponse {
    /// "ready" — the model is installed and `LOCAL_WHISPER_MODEL` is set;
    /// this does not verify inference. "unavailable" — no bundled model was
    /// found or local inference is absent from this build.
    pub status: String,
    pub model: Option<String>,
}

/// POST /api/dictation/provision — install the bundled dictation model on first
/// run so a shipped install dictates offline with zero setup. Copies the
/// bundled Whisper model into the data dir (once) and points
/// `LOCAL_WHISPER_MODEL` at it. Idempotent and cheap on subsequent calls: if the
/// model is already installed it only re-affirms the config. Never an error when
/// the bundle is simply absent — that's the normal dev case.
#[cfg(feature = "local-inference")]
async fn provision_handler(
    Json(req): Json<ProvisionRequest>,
) -> Result<Json<ProvisionResponse>, (StatusCode, String)> {
    let model = permagent::dictation::whisper::get_model(BUNDLED_MODEL_ID).ok_or((
        StatusCode::INTERNAL_SERVER_ERROR,
        "unknown bundled model id".to_string(),
    ))?;
    let target = model.local_path();

    // Already installed → make sure the config points at it and return.
    if target.exists() {
        set_dictation_model(BUNDLED_MODEL_ID)?;
        return Ok(Json(ProvisionResponse {
            status: "ready".to_string(),
            model: Some(BUNDLED_MODEL_ID.to_string()),
        }));
    }

    // No bundled model present (dev/unbundled build) — not an error.
    let src = std::path::Path::new(&req.bundled_path);
    if !src.is_file() {
        return Ok(unavailable_provision_response());
    }

    if let Some(parent) = target.parent() {
        tokio::fs::create_dir_all(parent).await.map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("create models dir: {e}"),
            )
        })?;
    }
    // Copy to a temp sibling then rename, so a crash mid-copy never leaves a
    // truncated file that is_downloaded() would treat as a valid model.
    let tmp = target.with_extension("partial");
    tokio::fs::copy(src, &tmp).await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("copy model: {e}"),
        )
    })?;
    tokio::fs::rename(&tmp, &target).await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("finalize model: {e}"),
        )
    })?;

    set_dictation_model(BUNDLED_MODEL_ID)?;
    tracing::info!(model = BUNDLED_MODEL_ID, path = %target.display(), "bundled dictation model installed");
    Ok(Json(ProvisionResponse {
        status: "ready".to_string(),
        model: Some(BUNDLED_MODEL_ID.to_string()),
    }))
}

/// A build without local inference cannot provision a usable transcription
/// model. Return the existing unavailable contract without reading the path,
/// copying files, or changing transcription configuration.
#[cfg(not(feature = "local-inference"))]
async fn provision_handler(
    Json(_req): Json<ProvisionRequest>,
) -> Result<Json<ProvisionResponse>, (StatusCode, String)> {
    Ok(unavailable_provision_response())
}

#[cfg(feature = "local-inference")]
fn set_dictation_model(model_id: &str) -> Result<(), (StatusCode, String)> {
    permagent::config::Config::global()
        .set_param(
            permagent::dictation::whisper::LOCAL_WHISPER_MODEL_CONFIG_KEY,
            model_id,
        )
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("set config: {e}"),
            )
        })
}

fn unavailable_provision_response() -> Json<ProvisionResponse> {
    Json(ProvisionResponse {
        status: "unavailable".to_string(),
        model: None,
    })
}

/// Header the meeting pump sets so its transcription failures are recorded
/// apart from push-to-talk dictation (one writer's success must not hide
/// another's failure).
const SOURCE_HEADER: &str = "x-permagent-source";

fn health_id_for(headers: &axum::http::HeaderMap) -> &'static str {
    if headers
        .get(SOURCE_HEADER)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("meeting"))
    {
        permagent::agent_health::MEETING_TRANSCRIPTION_ID
    } else {
        permagent::agent_health::TRANSCRIPTION_ID
    }
}

async fn transcribe_handler(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    multipart: Multipart,
) -> Result<Json<TranscribeResponse>, (StatusCode, String)> {
    let health_id = health_id_for(&headers);
    let result = transcribe_request(multipart).await;
    // The deliverable of dictation and of meeting recordings is a transcript.
    // A request that came back 200 with no text, or never reached the model
    // (bad multipart, no model), used to leave no trace anywhere.
    // Spawned: the health write must never sit on the dictation path.
    let outcome = transcribe_outcome(&result);
    tokio::spawn(async move {
        if let Ok(pool) = state.session_manager().pool_clone().await {
            permagent::agent_health::record(&pool, health_id, outcome).await;
        }
    });
    result
}

/// How a transcription request ended, for the agent-health record.
fn transcribe_outcome(
    result: &Result<Json<TranscribeResponse>, (StatusCode, String)>,
) -> permagent::agent_health::Outcome {
    use permagent::agent_health::{ErrorClass, Outcome};
    match result {
        // Exact digital silence returns `Ok("")` BEFORE the model runs, and that
        // is what a missing mic or screen-capture permission looks like. It
        // proves nothing about the model, so it must not clear a failure streak.
        Ok(json) if json.0.text.trim().is_empty() => Outcome::NothingDue,
        Ok(_) => Outcome::Produced {
            artifact: "transcript",
        },
        Err((StatusCode::SERVICE_UNAVAILABLE, _)) => Outcome::Failed {
            class: ErrorClass::NotConfigured,
        },
        Err(_) => Outcome::Failed {
            class: ErrorClass::TranscriptionFailed,
        },
    }
}

async fn transcribe_request(
    multipart: Multipart,
) -> Result<Json<TranscribeResponse>, (StatusCode, String)> {
    let data = read_audio_part(multipart, MAX_AUDIO_SIZE).await?;
    transcribe(data.to_vec()).await
}

/// The clip in an upload: the first part that carries a file name or is named
/// `file` or `audio`. The meeting recorder sends its text options ahead of the
/// audio, so position alone cannot pick it. With no such part, a body of exactly
/// one part is the clip, so a client that posts one unnamed part keeps working;
/// several parts without audio are refused, as is a body that breaks before its
/// audio has been read.
async fn read_audio_part(
    mut multipart: Multipart,
    max_bytes: usize,
) -> Result<Bytes, (StatusCode, String)> {
    let read_failed = |e: axum::extract::multipart::MultipartError| {
        (StatusCode::BAD_REQUEST, format!("read failed: {e}"))
    };
    // The first part, held back only while it is the sole one; later skipped
    // parts are counted, not read.
    let mut lone = None;
    let mut parts = 0;
    let mut audio = None;
    while let Some(field) = multipart.next_field().await.map_err(read_failed)? {
        if field.file_name().is_some() || matches!(field.name(), Some("file" | "audio")) {
            audio = Some(field.bytes().await.map_err(read_failed)?);
            break;
        }
        parts += 1;
        lone = if parts == 1 {
            Some(field.bytes().await.map_err(read_failed)?)
        } else {
            None
        };
    }
    let Some(data) = audio.or(lone) else {
        return Err((StatusCode::BAD_REQUEST, "no audio field".to_string()));
    };
    if data.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "empty audio".to_string()));
    }
    if data.len() > max_bytes {
        return Err((
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("audio exceeds the {max_bytes}-byte limit"),
        ));
    }
    Ok(data)
}

/// Transcribe raw audio bytes to text, mapping the local-model failure modes to
/// HTTP the UI can act on. Split out from the handler so the `local-inference`
/// cfg-gate stays small and the "feature absent" fallback is explicit.
#[cfg(feature = "local-inference")]
async fn transcribe(audio: Vec<u8>) -> Result<Json<TranscribeResponse>, (StatusCode, String)> {
    match permagent::dictation::providers::transcribe_local(audio).await {
        Ok(text) => Ok(Json(TranscribeResponse { text })),
        Err(e) => {
            let msg = e.to_string();
            // "not configured" / "Unknown model" are setup gaps, not crashes —
            // surface them as 503 so the UI can prompt the user to set up a
            // dictation model rather than reporting a hard failure.
            if msg.contains("not configured") || msg.contains("Unknown model") {
                tracing::info!(error = %msg, "dictation requested but no local model is set up");
                Err((
                    StatusCode::SERVICE_UNAVAILABLE,
                    "No local dictation model is configured".to_string(),
                ))
            } else {
                tracing::warn!(error = %msg, "local transcription failed");
                Err((StatusCode::INTERNAL_SERVER_ERROR, msg))
            }
        }
    }
}

#[cfg(not(feature = "local-inference"))]
async fn transcribe(_audio: Vec<u8>) -> Result<Json<TranscribeResponse>, (StatusCode, String)> {
    Err((
        StatusCode::SERVICE_UNAVAILABLE,
        "Dictation is not available in this build".to_string(),
    ))
}

#[cfg(all(test, not(feature = "local-inference")))]
mod feature_disabled_tests {
    use super::*;

    #[tokio::test]
    async fn disabled_build_reports_unavailable_consistently_without_provisioning() {
        let status = status_handler().await.0;
        assert_eq!(status.status, "unavailable");
        assert_eq!(status.reason, "feature_disabled");
        assert!(status.model.is_none());
        assert!(!status.inference_verified);

        // A supplied path cannot make this build able to transcribe or cause
        // it to provision files/config for a feature that is not compiled.
        let provision = provision_handler(Json(ProvisionRequest {
            bundled_path: "/unused/synthetic/model.gguf".into(),
        }))
        .await
        .unwrap()
        .0;
        assert_eq!(provision.status, "unavailable");
        assert!(provision.model.is_none());

        match transcribe(Vec::new()).await {
            Err((code, message)) => {
                assert_eq!(code, StatusCode::SERVICE_UNAVAILABLE);
                assert_eq!(message, "Dictation is not available in this build");
            }
            Ok(_) => panic!("feature-disabled build claimed transcription success"),
        }
    }
}

#[cfg(all(test, not(feature = "local-inference")))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn disabled_build_keeps_dictation_endpoints_unavailable() {
        let temp = tempfile::tempdir().unwrap();
        let bundled_path = temp.path().join("whisper-base-q8_0.gguf");
        std::fs::write(&bundled_path, b"fixture model bytes").unwrap();
        let provision = provision_handler(Json(ProvisionRequest {
            bundled_path: bundled_path.to_string_lossy().into_owned(),
        }))
        .await
        .unwrap();
        assert_eq!(provision.0.status, "unavailable");
        assert_eq!(provision.0.model, None);
        assert_eq!(
            std::fs::read(&bundled_path).unwrap(),
            b"fixture model bytes"
        );

        let transcription = transcribe(Vec::new()).await;
        match transcription {
            Err((status, message)) => {
                assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
                assert_eq!(message, "Dictation is not available in this build");
            }
            Ok(_) => panic!("dictation must stay unavailable without local inference"),
        }
    }
}

#[cfg(test)]
mod health_tests {
    use super::*;
    use permagent::agent_health::{ErrorClass, Outcome};

    #[test]
    fn a_transcript_is_the_artifact_and_every_refusal_is_a_classified_failure() {
        let ok = Ok(Json(TranscribeResponse {
            text: "hello".into(),
        }));
        assert_eq!(
            transcribe_outcome(&ok),
            Outcome::Produced {
                artifact: "transcript"
            }
        );
        let silent = Ok(Json(TranscribeResponse { text: "  ".into() }));
        assert_eq!(transcribe_outcome(&silent), Outcome::NothingDue);

        // The pump and push-to-talk are recorded under different ids.
        let mut meeting = axum::http::HeaderMap::new();
        meeting.insert(SOURCE_HEADER, "meeting".parse().unwrap());
        assert_eq!(
            health_id_for(&meeting),
            permagent::agent_health::MEETING_TRANSCRIPTION_ID
        );
        assert_eq!(
            health_id_for(&axum::http::HeaderMap::new()),
            permagent::agent_health::TRANSCRIPTION_ID
        );
        // Any other refusal, such as a clip the route or the decoder rejects,
        // is a `TranscriptionFailed`.
        let bad: Result<Json<TranscribeResponse>, _> =
            Err((StatusCode::BAD_REQUEST, "empty audio".to_string()));
        assert_eq!(
            transcribe_outcome(&bad),
            Outcome::Failed {
                class: ErrorClass::TranscriptionFailed
            }
        );
        let unconfigured: Result<Json<TranscribeResponse>, _> =
            Err((StatusCode::SERVICE_UNAVAILABLE, "x".to_string()));
        assert_eq!(
            transcribe_outcome(&unconfigured),
            Outcome::Failed {
                class: ErrorClass::NotConfigured
            }
        );
    }
}

#[cfg(test)]
mod audio_part_tests {
    use super::*;
    use axum::extract::FromRequest;

    const BOUNDARY: &str = "permagent-test-boundary";

    /// A verbatim copy of `multipart_body` in
    /// `ui/desktop/src-tauri/src/meeting_pump.rs` (line 88). The daemon cannot
    /// depend on the shell crate, so this copy must be kept in step with it.
    fn multipart_body(boundary: &str, fields: &[(&str, &str)], wav: &[u8]) -> Vec<u8> {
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

    /// A tenth of a second of a constant value as 16 kHz mono 16-bit PCM WAV,
    /// laid out like the recorder's `encode_wav`.
    fn synthetic_wav() -> Vec<u8> {
        let samples = [1_000_i16; 1_600];
        let data_len = (samples.len() * 2) as u32;
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_len).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16_u32.to_le_bytes());
        wav.extend_from_slice(&1_u16.to_le_bytes()); // PCM
        wav.extend_from_slice(&1_u16.to_le_bytes()); // mono
        wav.extend_from_slice(&16_000_u32.to_le_bytes());
        wav.extend_from_slice(&32_000_u32.to_le_bytes()); // bytes per second
        wav.extend_from_slice(&2_u16.to_le_bytes()); // bytes per sample frame
        wav.extend_from_slice(&16_u16.to_le_bytes()); // bits per sample
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_len.to_le_bytes());
        for sample in samples {
            wav.extend_from_slice(&sample.to_le_bytes());
        }
        wav
    }

    /// One part with exactly this `Content-Disposition` after `form-data`.
    fn part(disposition: &str, data: &[u8]) -> Vec<u8> {
        let mut part =
            format!("--{BOUNDARY}\r\nContent-Disposition: form-data{disposition}\r\n\r\n")
                .into_bytes();
        part.extend_from_slice(data);
        part.extend_from_slice(b"\r\n");
        part
    }

    fn closed(parts: &[Vec<u8>]) -> Vec<u8> {
        let mut body = parts.concat();
        body.extend_from_slice(format!("--{BOUNDARY}--\r\n").as_bytes());
        body
    }

    async fn pick(body: Vec<u8>, max_bytes: usize) -> Result<Bytes, (StatusCode, String)> {
        let request = axum::http::Request::builder()
            .method("POST")
            .header(
                "content-type",
                format!("multipart/form-data; boundary={BOUNDARY}"),
            )
            .body(axum::body::Body::from(body))
            .unwrap();
        let multipart = Multipart::from_request(request, &()).await.unwrap();
        read_audio_part(multipart, max_bytes).await
    }

    async fn assert_read_failed(body: Vec<u8>) {
        let (status, message) = pick(body, MAX_AUDIO_SIZE).await.unwrap_err();
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(message.starts_with("read failed: "), "{message}");
    }

    #[tokio::test]
    async fn the_recorder_upload_yields_exactly_its_wav() {
        let wav = synthetic_wav();
        // Names and order of `ChunkUpload::fields` in the recorder.
        let fields = [
            ("meetingId", "meeting-fixture-1"),
            ("track", "me"),
            ("offsetMs", "4000"),
            ("clearMs", "3500"),
            ("language", "auto"),
            (
                "vocabulary",
                r#"{"title":"Fixture sync","names":["Robin"]}"#,
            ),
        ];
        let body = multipart_body(BOUNDARY, &fields, &wav);
        let picked = pick(body, MAX_AUDIO_SIZE).await.unwrap();
        assert_eq!(&picked[..], &wav[..]);
    }

    #[tokio::test]
    async fn a_single_file_part_is_the_audio() {
        let wav = synthetic_wav();
        // The web app sends `file`, the phone sends `audio`; both with a file name.
        for name in ["file", "audio"] {
            let disposition = format!("; name=\"{name}\"; filename=\"dictation.wav\"");
            let body = closed(&[part(&disposition, &wav)]);
            let picked = pick(body, MAX_AUDIO_SIZE).await.unwrap();
            assert_eq!(&picked[..], &wav[..], "{name}");
        }
    }

    #[tokio::test]
    async fn a_file_name_or_an_audio_name_is_enough_to_skip_earlier_text() {
        let wav = synthetic_wav();
        for disposition in [
            "; name=\"clip\"; filename=\"clip.wav\"",
            "; name=\"file\"",
            "; name=\"audio\"",
        ] {
            let body = closed(&[part("; name=\"track\"", b"them"), part(disposition, &wav)]);
            let picked = pick(body, MAX_AUDIO_SIZE).await.unwrap();
            assert_eq!(&picked[..], &wav[..], "{disposition}");
        }
    }

    #[tokio::test]
    async fn a_single_unnamed_part_is_still_the_audio() {
        let wav = synthetic_wav();
        let body = closed(&[part("", &wav)]);
        let picked = pick(body, MAX_AUDIO_SIZE).await.unwrap();
        assert_eq!(&picked[..], &wav[..]);
    }

    #[tokio::test]
    async fn several_text_parts_are_a_missing_audio_field() {
        let body = closed(&[
            part("; name=\"meetingId\"", b"meeting-fixture-1"),
            part("; name=\"track\"", b"me"),
            part("; name=\"offsetMs\"", b"4000"),
        ]);
        assert_eq!(
            pick(body, MAX_AUDIO_SIZE).await,
            Err((StatusCode::BAD_REQUEST, "no audio field".to_string()))
        );
    }

    #[tokio::test]
    async fn a_body_broken_after_a_text_part_is_a_failed_read() {
        // The second part's headers stop before the blank line that ends them.
        let mut body = part("; name=\"track\"", b"me");
        body.extend_from_slice(
            format!("--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"").as_bytes(),
        );
        assert_read_failed(body).await;
    }

    #[tokio::test]
    async fn nothing_after_the_audio_part_is_parsed() {
        let wav = synthetic_wav();
        let text = [("meetingId", "meeting-fixture-1"), ("track", "me")];
        for fields in [&text[..0], &text[..]] {
            let mut body = multipart_body(BOUNDARY, fields, &wav);
            // The boundary after the audio stays, but in place of its closing
            // `--` it opens a part whose headers stop before their blank line.
            body.truncate(body.len() - b"--\r\n".len());
            body.extend_from_slice(b"\r\nContent-Disposition: form-data; name=\"track\"");
            let picked = pick(body, MAX_AUDIO_SIZE).await.unwrap();
            assert_eq!(&picked[..], &wav[..], "{} text parts", fields.len());
        }
    }

    #[tokio::test]
    async fn a_body_cut_at_the_first_parts_headers_is_a_failed_read() {
        let headers = format!("--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"track\"\r\n");
        // Without and with the blank line that ends the headers.
        for end in ["", "\r\n"] {
            assert_read_failed(format!("{headers}{end}").into_bytes()).await;
        }
    }

    #[tokio::test]
    async fn no_parts_is_a_missing_audio_field() {
        assert_eq!(
            pick(closed(&[]), MAX_AUDIO_SIZE).await,
            Err((StatusCode::BAD_REQUEST, "no audio field".to_string()))
        );
    }

    #[tokio::test]
    async fn an_empty_audio_part_is_refused_even_after_text() {
        let body = closed(&[
            part("; name=\"track\"", b"me"),
            part("; name=\"file\"; filename=\"chunk.wav\"", b""),
        ]);
        assert_eq!(
            pick(body, MAX_AUDIO_SIZE).await,
            Err((StatusCode::BAD_REQUEST, "empty audio".to_string()))
        );
    }

    #[tokio::test]
    async fn an_audio_part_over_the_limit_is_too_large() {
        // A small injected limit: the rule without a 25 MB body.
        let file = "; name=\"file\"; filename=\"chunk.wav\"";
        let at_limit = pick(closed(&[part(file, &[7; 64])]), 64).await;
        assert_eq!(at_limit.map(|data| data.len()), Ok(64));
        assert_eq!(
            pick(closed(&[part(file, &[7; 65])]), 64).await,
            Err((
                StatusCode::PAYLOAD_TOO_LARGE,
                "audio exceeds the 64-byte limit".to_string()
            ))
        );
    }
}
