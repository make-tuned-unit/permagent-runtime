//! Sends speech chunks to the daemon for transcription.
//!
//! HOW THE SHELL REACHES THE DAEMON. Exactly as `terminal.rs` and `activity.rs` already
//! do: `reqwest` to `runtime_target::target().url(..)` (loopback), with the bearer token
//! read from `secrets/daemon_token.json` by `daemon::read_daemon_token()`. The webview is
//! not involved: audio never crosses the IPC bridge.
//!
//! AUDIO STAYS ON THIS MACHINE. The client is `daemon::daemon_client()`, which never
//! uses a proxy: a default client would send every chunk's audio and the daemon token
//! to whatever `HTTP_PROXY` or `ALL_PROXY` names. If that client cannot be built there
//! is no fallback to a default one; chunks go to the backfill list instead.
//!
//! The request is `POST /api/dictation/transcribe`, multipart, built by hand because the
//! `reqwest` in this crate is compiled without its `multipart` feature (and this node adds
//! no dependency). Text parts first, then the audio:
//!   meetingId, track (`me`|`them`), offsetMs (meeting time of the clip's first sample),
//!   clearMs, optional language, optional vocabulary (a JSON object as text), then
//!   `file` = 16 kHz mono 16-bit WAV, with a file name (the daemon tells an option from
//!   the audio by "has an option's name AND no file name").
//!
//! Answers and what the pump does with them ([`next_step`], pure and tested):
//!   200            the segments are sent to the webview; the daemon stored them under
//!                  (meetingId, track, offsetMs).
//!   429 busy       the SAME clip is sent again with the SAME offsetMs after a short wait
//!                  (0.5, 1, 2, then 4 s; at most twelve tries). The daemon replaces by
//!                  key, so a repeat can never duplicate lines.
//!   503 not set up no engine or model: the chunk goes to the backfill list and nothing
//!                  is sent for 30 s (no hot loop against a daemon that cannot answer).
//!   no connection  two tries a second apart, then backfill and a 10 s rest.
//!   anything else  backfill: `failed` for a 5xx (the daemon's trouble, worth another
//!                  try later), `rejected` otherwise (the clip itself was refused).
//! Backfill means: the chunk's place (track, offsetMs, length, reason) is written to the
//! meeting's manifest; its audio is in the retained file, to be transcribed later. A
//! failed chunk never blocks the meeting.
//!
//! Nothing from a response body is logged: it is the transcript.

use std::time::Duration;

use serde::Deserialize;

use crate::meeting_chunker::Chunk;
use crate::meeting_protocol::Track;

const SAMPLE_RATE: u32 = 16_000;
/// Tries for one chunk while the daemon answers "busy".
pub const MAX_BUSY_ATTEMPTS: u32 = 12;
/// Tries for one chunk while the daemon cannot be reached.
pub const MAX_UNREACHABLE_ATTEMPTS: u32 = 2;
/// How long nothing is sent after "not set up".
pub const NOT_SET_UP_REST_MS: u64 = 30_000;
/// How long nothing is sent after the daemon could not be reached or refused the token.
pub const UNREACHABLE_REST_MS: u64 = 10_000;
/// One transcription request may take this long (a cold model load is slow).
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);

/// 16 kHz mono 16-bit PCM WAV, in memory.
pub fn encode_wav(samples: &[f32]) -> Vec<u8> {
    let data_len = (samples.len() * 2) as u32;
    let mut wav = Vec::with_capacity(44 + samples.len() * 2);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_len).to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16_u32.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&1_u16.to_le_bytes()); // mono
    wav.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    wav.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes()); // bytes per second
    wav.extend_from_slice(&2_u16.to_le_bytes()); // bytes per sample frame
    wav.extend_from_slice(&16_u16.to_le_bytes()); // bits per sample
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    for sample in samples {
        let clamped = if sample.is_finite() {
            sample.clamp(-1.0, 1.0)
        } else {
            0.0
        };
        let value = (clamped * 32_767.0).round() as i16;
        wav.extend_from_slice(&value.to_le_bytes());
    }
    wav
}

/// A `multipart/form-data` body: the text parts in order, then the audio as `file`.
/// Text values must not contain CR or LF (the callers send numbers, ids and JSON).
pub fn multipart_body(boundary: &str, fields: &[(&str, &str)], wav: &[u8]) -> Vec<u8> {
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

/// What the meeting asked for, the same for every chunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PumpSettings {
    pub meeting_id: String,
    /// `auto` or a language code; `None` leaves the daemon's default.
    pub language: Option<String>,
    /// A JSON object `{ title?, names?, companies?, jargon? }` as text.
    pub vocabulary: Option<String>,
}

/// One request. A retry is this same value sent again.
#[derive(Debug, Clone, PartialEq)]
pub struct ChunkUpload {
    pub track: Track,
    pub offset_ms: u64,
    pub clear_ms: u64,
    pub wav: Vec<u8>,
}

impl ChunkUpload {
    pub fn from_chunk(chunk: &Chunk) -> Self {
        Self {
            track: chunk.track,
            offset_ms: chunk.offset_ms,
            clear_ms: chunk.clear_ms,
            wav: encode_wav(&chunk.samples),
        }
    }

    /// The text parts of the request, in the order they are sent.
    pub fn fields(&self, settings: &PumpSettings) -> Vec<(&'static str, String)> {
        let mut fields = vec![
            ("meetingId", settings.meeting_id.clone()),
            ("track", self.track.as_str().to_string()),
            ("offsetMs", self.offset_ms.to_string()),
            ("clearMs", self.clear_ms.to_string()),
        ];
        if let Some(language) = &settings.language {
            fields.push(("language", language.clone()));
        }
        if let Some(vocabulary) = &settings.vocabulary {
            fields.push(("vocabulary", vocabulary.clone()));
        }
        fields
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplySegment {
    pub start_ms: u64,
    pub end_ms: u64,
    #[serde(default)]
    pub text: String,
}

/// The daemon's `200` body. Every field is optional on the way in: an older daemon
/// answers `{ text }` only.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TranscribeReply {
    pub text: String,
    pub engine: Option<String>,
    pub language: Option<String>,
    pub segments: Vec<ReplySegment>,
    /// `Some(false)`: the daemon transcribed the clip but did not persist its segments.
    pub segments_stored: Option<bool>,
}

/// How one request ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PostOutcome {
    Transcribed(TranscribeReply),
    /// 429: the engine is busy with another clip.
    Busy,
    /// 503: nothing on this install can transcribe (or the daemon is shutting down).
    NotSetUp,
    /// No connection, no token, or a timeout.
    Unreachable,
    /// 401 or 403.
    Unauthorized,
    /// Any other status, or a `200` whose body could not be read.
    Rejected(u16),
}

/// What to do after an outcome. `attempt` counts from 1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PumpStep {
    Done(TranscribeReply),
    /// Send the same upload again after `delay_ms`.
    Retry {
        delay_ms: u64,
    },
    /// Give the chunk to the backfill list; send nothing for `rest_ms`.
    Backfill {
        reason: &'static str,
        rest_ms: u64,
    },
}

/// The wait before try `attempt + 1` of a chunk the daemon was too busy for.
pub fn busy_delay_ms(attempt: u32) -> u64 {
    match attempt {
        0 | 1 => 500,
        2 => 1_000,
        3 => 2_000,
        _ => 4_000,
    }
}

pub fn next_step(outcome: PostOutcome, attempt: u32) -> PumpStep {
    match outcome {
        PostOutcome::Transcribed(reply) => PumpStep::Done(reply),
        PostOutcome::Busy if attempt < MAX_BUSY_ATTEMPTS => PumpStep::Retry {
            delay_ms: busy_delay_ms(attempt),
        },
        PostOutcome::Busy => PumpStep::Backfill {
            reason: "busy",
            rest_ms: 0,
        },
        PostOutcome::NotSetUp => PumpStep::Backfill {
            reason: "not-set-up",
            rest_ms: NOT_SET_UP_REST_MS,
        },
        PostOutcome::Unreachable if attempt < MAX_UNREACHABLE_ATTEMPTS => {
            PumpStep::Retry { delay_ms: 1_000 }
        }
        PostOutcome::Unreachable => PumpStep::Backfill {
            reason: "unreachable",
            rest_ms: UNREACHABLE_REST_MS,
        },
        PostOutcome::Unauthorized => PumpStep::Backfill {
            reason: "unauthorized",
            rest_ms: UNREACHABLE_REST_MS,
        },
        PostOutcome::Rejected(status) => PumpStep::Backfill {
            reason: if status >= 500 { "failed" } else { "rejected" },
            rest_ms: 0,
        },
    }
}

/// Something that can send one upload. The real one is [`DaemonPoster`].
pub trait ChunkPoster {
    fn post(&self, upload: &ChunkUpload, settings: &PumpSettings) -> PostOutcome;
}

/// How one chunk ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChunkResult {
    Transcribed(TranscribeReply),
    Backfill {
        reason: &'static str,
        rest_ms: u64,
    },
    /// `wait` said to stop (the meeting is over and the drain time is up).
    Abandoned,
}

/// Send one upload until it is transcribed, given up on, or abandoned. `wait(ms)` sleeps
/// and returns `false` to abandon. Every try sends the same `upload`, so the offset a
/// retry carries cannot differ from the first try's.
pub fn deliver(
    poster: &dyn ChunkPoster,
    upload: &ChunkUpload,
    settings: &PumpSettings,
    wait: &mut dyn FnMut(u64) -> bool,
) -> ChunkResult {
    let mut attempt = 0_u32;
    loop {
        attempt += 1;
        match next_step(poster.post(upload, settings), attempt) {
            PumpStep::Done(reply) => return ChunkResult::Transcribed(reply),
            PumpStep::Backfill { reason, rest_ms } => {
                return ChunkResult::Backfill { reason, rest_ms }
            }
            PumpStep::Retry { delay_ms } => {
                if !wait(delay_ms) {
                    return ChunkResult::Abandoned;
                }
            }
        }
    }
}

/// The daemon over loopback HTTP. Used from the pump's own threads only: `post` blocks
/// (`tauri::async_runtime::block_on`), which must never happen inside an async command.
pub struct DaemonPoster {
    /// The no-proxy daemon client. `None` if it could not be built: nothing is sent
    /// then (never through a default client), and every chunk goes to the backfill list.
    client: Option<reqwest::Client>,
}

impl DaemonPoster {
    pub fn new() -> Self {
        let client = match crate::daemon::daemon_client(Some(REQUEST_TIMEOUT)) {
            Ok(client) => Some(client),
            Err(error) => {
                eprintln!("[permagent-app] meeting transcription is off: {error}");
                None
            }
        };
        Self { client }
    }

    /// `POST /api/dictation/engine/warm`: start the speech engine before the first chunk.
    /// Best effort; returns the HTTP status when the daemon answered.
    pub fn warm(&self) -> Option<u16> {
        let client = self.client.as_ref()?;
        let token = crate::daemon::read_daemon_token().ok()?;
        let send = client
            .post(crate::runtime_target::target().url("/api/dictation/engine/warm"))
            .bearer_auth(&token)
            .timeout(Duration::from_secs(10))
            .send();
        let response = tauri::async_runtime::block_on(send).ok()?;
        Some(response.status().as_u16())
    }
}

impl ChunkPoster for DaemonPoster {
    fn post(&self, upload: &ChunkUpload, settings: &PumpSettings) -> PostOutcome {
        let Some(client) = self.client.as_ref() else {
            return PostOutcome::Unreachable;
        };
        let Ok(token) = crate::daemon::read_daemon_token() else {
            return PostOutcome::Unreachable;
        };
        let boundary = format!("permagent-meeting-{}", uuid::Uuid::new_v4().simple());
        let owned = upload.fields(settings);
        let fields: Vec<(&str, &str)> = owned
            .iter()
            .map(|(name, value)| (*name, value.as_str()))
            .collect();
        let body = multipart_body(&boundary, &fields, &upload.wav);
        let send = client
            .post(crate::runtime_target::target().url("/api/dictation/transcribe"))
            .bearer_auth(&token)
            // Tells the daemon's agent-health record this is the meeting pump,
            // not push-to-talk dictation: one must not hide the other's failures.
            .header("x-permagent-source", "meeting")
            .header(
                reqwest::header::CONTENT_TYPE,
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(body)
            .send();
        let response = match tauri::async_runtime::block_on(send) {
            Ok(response) => response,
            Err(_) => return PostOutcome::Unreachable,
        };
        let status = response.status().as_u16();
        match status {
            200..=299 => match tauri::async_runtime::block_on(response.json::<TranscribeReply>()) {
                Ok(reply) => PostOutcome::Transcribed(reply),
                Err(_) => PostOutcome::Rejected(status),
            },
            429 => PostOutcome::Busy,
            503 => {
                if tauri::async_runtime::block_on(response.json::<crate::daemon::Startup>())
                    .is_ok_and(|s| s.recognized())
                {
                    PostOutcome::Busy
                } else {
                    PostOutcome::NotSetUp
                }
            }
            401 | 403 => PostOutcome::Unauthorized,
            other => PostOutcome::Rejected(other),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn settings() -> PumpSettings {
        PumpSettings {
            meeting_id: "rec-1".into(),
            language: None,
            vocabulary: None,
        }
    }

    fn upload(offset_ms: u64) -> ChunkUpload {
        ChunkUpload {
            track: Track::Them,
            offset_ms,
            clear_ms: 1_200,
            wav: encode_wav(&[0.25; 1_600]),
        }
    }

    fn reply(text: &str) -> TranscribeReply {
        TranscribeReply {
            text: text.into(),
            ..TranscribeReply::default()
        }
    }

    /// Answers from a script and remembers what it was sent.
    struct ScriptedPoster {
        script: RefCell<Vec<PostOutcome>>,
        seen: RefCell<Vec<(u64, Track, usize)>>,
    }

    impl ScriptedPoster {
        fn new(mut script: Vec<PostOutcome>) -> Self {
            script.reverse();
            Self {
                script: RefCell::new(script),
                seen: RefCell::new(Vec::new()),
            }
        }
    }

    impl ChunkPoster for ScriptedPoster {
        fn post(&self, upload: &ChunkUpload, _settings: &PumpSettings) -> PostOutcome {
            self.seen
                .borrow_mut()
                .push((upload.offset_ms, upload.track, upload.wav.len()));
            self.script
                .borrow_mut()
                .pop()
                .expect("the script ran out of answers")
        }
    }

    #[test]
    fn wav_is_sixteen_kilohertz_mono_sixteen_bit() {
        let wav = encode_wav(&[0.0, 1.0, -1.0, 0.5, 2.0, -3.0, f32::NAN]);
        assert_eq!(wav.len(), 44 + 14);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(
            u32::from_le_bytes([wav[4], wav[5], wav[6], wav[7]]),
            36 + 14
        );
        assert_eq!(&wav[8..16], b"WAVEfmt ");
        assert_eq!(u16::from_le_bytes([wav[20], wav[21]]), 1, "PCM");
        assert_eq!(u16::from_le_bytes([wav[22], wav[23]]), 1, "mono");
        assert_eq!(
            u32::from_le_bytes([wav[24], wav[25], wav[26], wav[27]]),
            16_000
        );
        assert_eq!(
            u32::from_le_bytes([wav[28], wav[29], wav[30], wav[31]]),
            32_000
        );
        assert_eq!(u16::from_le_bytes([wav[32], wav[33]]), 2);
        assert_eq!(u16::from_le_bytes([wav[34], wav[35]]), 16);
        assert_eq!(&wav[36..40], b"data");
        assert_eq!(u32::from_le_bytes([wav[40], wav[41], wav[42], wav[43]]), 14);
        let values: Vec<i16> = wav[44..]
            .chunks_exact(2)
            .map(|pair| i16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        // Out-of-range samples are clipped and a NaN is silence.
        assert_eq!(values, vec![0, 32_767, -32_767, 16_384, 32_767, -32_767, 0]);
        assert_eq!(encode_wav(&[]).len(), 44);
    }

    #[test]
    fn multipart_puts_options_first_without_file_names_and_the_audio_last() {
        let body = multipart_body(
            "B",
            &[("meetingId", "rec-1"), ("offsetMs", "61500")],
            b"WAV!",
        );
        let expected = "--B\r\nContent-Disposition: form-data; name=\"meetingId\"\r\n\r\nrec-1\r\n\
                        --B\r\nContent-Disposition: form-data; name=\"offsetMs\"\r\n\r\n61500\r\n\
                        --B\r\nContent-Disposition: form-data; name=\"file\"; \
                        filename=\"chunk.wav\"\r\nContent-Type: audio/wav\r\n\r\nWAV!\r\n--B--\r\n";
        assert_eq!(String::from_utf8(body).unwrap(), expected);
    }

    #[test]
    fn the_request_names_the_meeting_the_track_and_the_clips_start() {
        let mut settings = settings();
        let fields = upload(61_500).fields(&settings);
        assert_eq!(
            fields,
            vec![
                ("meetingId", "rec-1".to_string()),
                ("track", "them".to_string()),
                ("offsetMs", "61500".to_string()),
                ("clearMs", "1200".to_string()),
            ]
        );
        settings.language = Some("auto".into());
        settings.vocabulary = Some(r#"{"names":["Ana Silva"]}"#.into());
        let fields = upload(0).fields(&settings);
        assert_eq!(fields[4], ("language", "auto".to_string()));
        assert_eq!(
            fields[5],
            ("vocabulary", r#"{"names":["Ana Silva"]}"#.to_string())
        );
    }

    #[test]
    fn a_busy_daemon_gets_the_same_clip_with_the_same_offset_again() {
        let poster = ScriptedPoster::new(vec![
            PostOutcome::Busy,
            PostOutcome::Busy,
            PostOutcome::Busy,
            PostOutcome::Transcribed(reply("hello")),
        ]);
        let upload = upload(61_500);
        let mut waits = Vec::new();
        let result = deliver(&poster, &upload, &settings(), &mut |ms| {
            waits.push(ms);
            true
        });
        assert_eq!(result, ChunkResult::Transcribed(reply("hello")));
        let seen = poster.seen.borrow();
        assert_eq!(seen.len(), 4);
        assert!(
            seen.iter()
                .all(|sent| *sent == (61_500, Track::Them, upload.wav.len())),
            "every try carried the first try's offset, track and audio: {seen:?}"
        );
        assert_eq!(waits, vec![500, 1_000, 2_000]);
    }

    #[test]
    fn busy_for_too_long_goes_to_backfill_without_blocking_the_meeting() {
        let poster = ScriptedPoster::new(vec![PostOutcome::Busy; MAX_BUSY_ATTEMPTS as usize]);
        let mut waited = 0_u64;
        let result = deliver(&poster, &upload(5_000), &settings(), &mut |ms| {
            waited += ms;
            true
        });
        assert_eq!(
            result,
            ChunkResult::Backfill {
                reason: "busy",
                rest_ms: 0
            }
        );
        assert_eq!(poster.seen.borrow().len(), MAX_BUSY_ATTEMPTS as usize);
        // 0.5 + 1 + 2 + eight waits of 4 s: bounded.
        assert_eq!(waited, 35_500);
        assert!(poster.seen.borrow().iter().all(|sent| sent.0 == 5_000));
    }

    #[test]
    fn not_set_up_is_not_retried_and_rests() {
        let poster = ScriptedPoster::new(vec![PostOutcome::NotSetUp]);
        let result = deliver(&poster, &upload(0), &settings(), &mut |_| {
            panic!("a 503 is not waited on")
        });
        assert_eq!(
            result,
            ChunkResult::Backfill {
                reason: "not-set-up",
                rest_ms: NOT_SET_UP_REST_MS
            }
        );
        assert_eq!(poster.seen.borrow().len(), 1);
    }

    #[test]
    fn an_unreachable_daemon_is_tried_twice_then_left_alone() {
        let poster = ScriptedPoster::new(vec![PostOutcome::Unreachable, PostOutcome::Unreachable]);
        let mut waits = Vec::new();
        let result = deliver(&poster, &upload(900), &settings(), &mut |ms| {
            waits.push(ms);
            true
        });
        assert_eq!(
            result,
            ChunkResult::Backfill {
                reason: "unreachable",
                rest_ms: UNREACHABLE_REST_MS
            }
        );
        assert_eq!(waits, vec![1_000]);

        // It came back on the second try: same offset, transcribed.
        let poster = ScriptedPoster::new(vec![
            PostOutcome::Unreachable,
            PostOutcome::Transcribed(reply("back")),
        ]);
        let result = deliver(&poster, &upload(900), &settings(), &mut |_| true);
        assert_eq!(result, ChunkResult::Transcribed(reply("back")));
        assert!(poster.seen.borrow().iter().all(|sent| sent.0 == 900));
    }

    #[test]
    fn other_failures_go_straight_to_backfill() {
        for (outcome, reason, rest_ms) in [
            // The daemon's own trouble is told apart from a clip it refused.
            (PostOutcome::Rejected(500), "failed", 0),
            (PostOutcome::Rejected(502), "failed", 0),
            (PostOutcome::Rejected(415), "rejected", 0),
            (PostOutcome::Rejected(400), "rejected", 0),
            // A 200 whose body could not be read.
            (PostOutcome::Rejected(200), "rejected", 0),
            (
                PostOutcome::Unauthorized,
                "unauthorized",
                UNREACHABLE_REST_MS,
            ),
        ] {
            let poster = ScriptedPoster::new(vec![outcome]);
            let result = deliver(&poster, &upload(0), &settings(), &mut |_| true);
            assert_eq!(result, ChunkResult::Backfill { reason, rest_ms });
        }
    }

    #[test]
    fn a_stop_during_a_retry_wait_abandons_the_chunk() {
        let poster = ScriptedPoster::new(vec![PostOutcome::Busy]);
        let result = deliver(&poster, &upload(0), &settings(), &mut |_| false);
        assert_eq!(result, ChunkResult::Abandoned);
        assert_eq!(poster.seen.borrow().len(), 1);
    }

    #[test]
    fn the_pumps_client_is_the_no_proxy_daemon_client() {
        // With HTTP_PROXY or ALL_PROXY set, a default client would send each chunk's
        // audio and the daemon token to that proxy. reqwest's Debug lists a client's
        // proxies only when it has some (see daemon.rs for the other half of this test).
        let poster = DaemonPoster::new();
        let client = poster.client.as_ref().expect("the daemon client was built");
        let described = format!("{client:?}");
        assert!(!described.contains("proxies"), "{described}");
        // And the long timeout a cold model load needs is on it.
        assert!(described.contains("120s"), "{described}");
    }

    #[test]
    fn the_reply_reads_new_and_old_daemons() {
        let new: TranscribeReply = serde_json::from_str(
            r#"{"text":"hi there","engine":"whisper_cpp","language":"en",
                "languageProbability":0.98,
                "segments":[{"startMs":61500,"endMs":62200,"text":"hi there"}],
                "segmentsStored":false}"#,
        )
        .unwrap();
        assert_eq!(new.engine.as_deref(), Some("whisper_cpp"));
        assert_eq!(
            new.segments,
            vec![ReplySegment {
                start_ms: 61_500,
                end_ms: 62_200,
                text: "hi there".into()
            }]
        );
        assert_eq!(new.segments_stored, Some(false));

        let old: TranscribeReply = serde_json::from_str(r#"{"text":"hi"}"#).unwrap();
        assert_eq!(old.text, "hi");
        assert!(old.segments.is_empty());
        assert_eq!(old.engine, None);
        assert_eq!(old.segments_stored, None);
        let null_language: TranscribeReply =
            serde_json::from_str(r#"{"text":"","engine":"candle","language":null}"#).unwrap();
        assert_eq!(null_language.language, None);
    }
}
