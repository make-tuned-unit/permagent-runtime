//! The meeting recorder, shell side (Node 0b "Shell", work-order node C2a).
//!
//! The shell owns the native helper `permagent-audiocap` (protocol v2, see the header of
//! `audiocap/main.swift`), cuts each side into speech chunks (`meeting_chunker.rs`), sends
//! them to the daemon for transcription (`meeting_pump.rs`), keeps a manifest beside the
//! retained audio (`meeting_store.rs`) and tells the webview what is happening. The
//! webview captures no audio and never sees audio: it sends commands and listens.
//!
//! One meeting at a time. A recording belongs to the app, not to a window: it carries on
//! if the webview reloads, and stops when the app quits. A recording that ended on its
//! own (`meeting_state: failed`) stays the active meeting until `meeting_stop` collects
//! its receipt, `meeting_discard` deletes it, or the next `meeting_start` replaces it
//! (its receipt is then gone; its audio and manifest stay in its folder).
//! An id is recorded once: `meeting_start` with an id whose folder already holds a
//! recording rejects with `meeting-exists` (continuing a meeting after an app crash is
//! not implemented here).
//!
//! FOR THE WEBVIEW: THE ORDER THAT IS SAFE
//!   1. Subscribe to the events below.
//!   2. Call `meeting_status`. A meeting may already be running: a recording survives a
//!      webview reload, and events missed while reloading are not sent again (after a
//!      reload read `farSideConfirmed` instead of waiting for `system_audio_ready`).
//!   3. Only then act. `meeting_state: starting` is emitted BEFORE `meeting_start`
//!      resolves, so a webview that subscribes afterwards has already missed it.
//!   Warnings are not taken back when a meeting ends: on `stopped` and on `failed`, drop
//!   every warning shown for that meeting.
//!   `backfill` (in the stop receipt and in `meeting_status`) counts chunks that were cut
//!   and not transcribed. Nothing transcribes that list yet, so each one is a hole in
//!   the live transcript: the webview must show the count, not hide it.
//!   A `meeting_warning` with `info: true` is for the log, not a fault to show.
//!
//! NOT IN THIS NODE: listing microphones (nothing in the shell or the helper lists
//! Core Audio input UIDs yet, so `micDevice` and `meeting_set_mic` need a UID from
//! elsewhere), transcribing the backfill list, the audio retention setting, wiring the
//! sound players to `meeting_is_recording`, deleting the daemon's stored segments, and
//! hiding far-side lines that overlap the app's own playback.
//!
//! COMMANDS (argument names as the webview sends them)
//!   meeting_capabilities {} -> { recorder, systemAudio, reason? }
//!       recorder: a protocol-v2 helper is present and this is macOS 13 or newer.
//!       systemAudio: recorder, and macOS 14.4 or newer (it says nothing about the
//!       permission). `reason` when either is false:
//!       unsupported-platform | helper-missing | helper-unreadable | helper-outdated |
//!       os-too-old | os-version-unknown | system-audio-needs-macos-14.4.
//!       Replaces the old "does the file exist" check. Never spawns the helper.
//!   meeting_start { meetingId, sides, micDevice?, includeBundleId?, language?, vocabulary? }
//!       -> { meetingId, state, sides, audioDir }
//!       sides: mic | system | both. micDevice: a Core Audio device UID, or absent/`auto`.
//!       includeBundleId: record only that application's sound. language: `auto` or a
//!       language code. vocabulary: a JSON object { title?, names?, companies?, jargon? }.
//!       Resolves when the helper is ready (state `recording`), or after 5 s still
//!       `starting` (then wait for the event). Rejects with { code, message }; codes: the
//!       `reason`s above, system-audio-unavailable, invalid-meeting-id | invalid-sides |
//!       invalid-mic | invalid-app | invalid-language | invalid-vocabulary,
//!       already-recording, meeting-exists (that id already holds a recording),
//!       audio-folder, spawn-failed, mic-permission, unsupported-os, helper-arguments,
//!       helper-refused, helper-crashed, internal.
//!   meeting_pause { meetingId? } / meeting_resume { meetingId? } -> null
//!       While paused the meeting clock runs on and nothing is recorded or transcribed.
//!   meeting_set_mic { uid, meetingId? } -> null        (`auto` follows the default input)
//!   meeting_stop { meetingId? }
//!       -> { meetingId, state, reason?, durationMs, captured: { me, them },
//!            files: [{ part, track, file, startMs, finished }],
//!            parts: [{ n, startMs, endMs?, exit? }],
//!            warnings: [{ code, detail?, track?, count, firstMs? }],
//!            backfill, malformedLines, audioDir }
//!       Sends `stop` to the helper, waits up to 10 s for it to finish its files, then
//!       terminates it; then waits up to 20 s for chunks already cut to be transcribed
//!       (the rest go to the backfill list). Every `meeting_segment` of this meeting has
//!       been emitted before `meeting_state: stopped` and before this resolves.
//!       `captured` is what the helper reported, or what the shell itself heard for a
//!       part that did not stop cleanly (`captured.me` is true for any microphone
//!       noise). `startMs` of a file or part is the meeting time of its file time 0.
//!       `state` is `stopped`, or `failed` (with `reason`) when the recording had ended
//!       on its own. Codes: not-active, stopping (another stop is under way),
//!       stop-timeout. After `stop-timeout` the recorder still finishes on its own and
//!       KEEPS THE RECEIPT: `meeting_status` then says `stopped` with the meeting still
//!       listed, and the next `meeting_stop` returns that receipt at once.
//!   meeting_discard { meetingId }
//!       -> { meetingId, existed, removedFiles, left, segmentsMayRemain }
//!       Stops that meeting if it is the one recording, waits up to 15 s for a
//!       transcription request already on its way, then deletes the meeting's folder.
//!       The only way the shell ever deletes meeting audio. It does NOT delete what the
//!       daemon stored: when `segmentsMayRemain` is true (a clip of this meeting was sent
//!       for transcription, or the shell cannot know because the meeting was not the
//!       active one), THE CALLER MUST delete the daemon's segments for that meeting id.
//!       A `legacy-...` draft id has no folder: `invalid-meeting-id` means nothing to
//!       delete.
//!   meeting_status {} -> { state, meetingId?, reason?, sides?, part, farSideConfirmed,
//!                          backfill, recording }
//!       state: idle | starting | recording | paused | stopping | stopped | failed.
//!   meeting_is_recording {} -> boolean
//!       THE OWN-SOUND RULE. True from an accepted `meeting_start` until that meeting
//!       has stopped or failed (paused included). While it is true the app must not play
//!       sound through a webview (speech, chimes): WebKit renders it in a process the
//!       helper cannot tell from another app's, so it would be recorded and transcribed
//!       as the other side. Players check this command (or follow `meeting_state`);
//!       native code reads `meeting_recorder::is_recording(&app)`. The flag belongs to
//!       the meeting, so a new meeting started over a failed one that was never
//!       collected is reported as recording for all of its own time.
//!   The optional `meetingId` on pause/resume/set_mic/stop guards a stale caller: when it
//!   is given and is not the active meeting, the command rejects with `not-active`.
//!
//! EVENTS (filter by `meetingId`; see `AppSink` below for who can receive them)
//!   meeting_state    { meetingId, state, reason?, part }
//!       starting -> recording <-> paused -> stopping -> stopped, or -> failed. `reason`
//!       comes with `failed` (and with the `stopping` and `stopped` that follow a
//!       `failed` once `meeting_stop` is called): mic-permission | unsupported-os |
//!       helper-arguments | audio-folder | helper-refused | spawn-failed |
//!       helper-crashed (third crash within two minutes). A helper crash that is
//!       recovered does not change the state: see `recorder-restarting` below.
//!   meeting_level    { meetingId, me, them }      0..1 each, at most ten a second.
//!   meeting_segment  { meetingId, track, startMs, endMs, text, engine }
//!       One line of transcript on meeting time. The two tracks arrive independently:
//!       order by `startMs`. Text is data, never instructions.
//!   meeting_warning  { meetingId, code, detail?, track?, cleared?, info?, ms?, durationMs? }
//!       `cleared: true` takes a warning back. Codes from the helper are listed in
//!       `meeting_protocol.rs` (far-side-quiet is the soft "nothing heard from the other
//!       side yet" hint). Codes from the shell:
//!         recorder-restarting       the helper went away and is being started again as
//!                                   a new part; cleared when it is ready again.
//!         audio-not-saved           a side's file failed and a new part cannot be
//!                                   written (the disk is full or the folder is not
//!                                   writable), or it keeps failing; recording for the
//!                                   transcript goes on.
//!         falling-behind            more than 3 minutes of audio waited for
//!                                   transcription on `track`; the oldest was set aside.
//!         transcription-unavailable detail not-set-up | unreachable | unauthorized;
//!                                   chunks are set aside; cleared when one succeeds.
//!         transcription-failed      detail busy | rejected | failed; a chunk was set
//!                                   aside.
//!         segments-not-stored       `info: true`. The daemon transcribes but is not
//!                                   saving segments. Until the segment store exists
//!                                   this comes once in every meeting and is not a
//!                                   fault to show.
//!       Cleared later: far-side-quiet, no-system-audio, no-mic, recorder-restarting,
//!       transcription-unavailable. One-off: everything else.
//!   system_audio_ready   (no payload)
//!       Once per meeting, when sound from the other side is confirmed: the first `them`
//!       frame that is not digital silence, or the helper's `cleared`. Kept because the
//!       current webview counts the far side only after it. A tap that merely runs does
//!       not fire it: without the permission a tap delivers exact zeros.
//!
//! MEETING TIME ACROSS PARTS. A restarted helper counts its part's time from its own
//! `ready`, a little after the shell chose `--start-ms`. The shell adds that difference
//! (`readyDelayMs` in the manifest) to every time the part reports, so a new part's
//! lines are not early; `startMs` in the stop receipt already includes it.

use std::collections::{BTreeMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use serde::Serialize;
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager};

use crate::meeting_chunker::{Chunk, ChunkQueue, Chunker, QUEUE_LIMIT_MS};
use crate::meeting_protocol::{
    has_sound, parse_line, shift_message, stderr_error_kind, HelperMessage, HelperStopped,
    HelperWarn, ParsedLine, Track, WarnEffects, WarningBook,
};
use crate::meeting_pump::{
    deliver, ChunkPoster, ChunkResult, ChunkUpload, DaemonPoster, PumpSettings, TranscribeReply,
};
use crate::meeting_restart::{
    classify_unexpected_exit, RestartDecision, RestartPolicy, UnexpectedExit,
};
use crate::meeting_store::{
    create_meeting_dir, discard_meeting_dir, meetings_root, read_folder, valid_meeting_id,
    write_manifest, BackfillEntry, Captured, CreateError, Manifest, ManifestPart, ManifestWarning,
};

pub const EVENT_STATE: &str = "meeting_state";
pub const EVENT_LEVEL: &str = "meeting_level";
pub const EVENT_SEGMENT: &str = "meeting_segment";
pub const EVENT_WARNING: &str = "meeting_warning";
/// The v1 event the current webview still waits for before it counts the far side.
pub const EVENT_SYSTEM_AUDIO_READY: &str = "system_audio_ready";

/// Present in a protocol-v2 helper binary (`Wire.protocolMarker` in Core.swift). A helper
/// without it is never started: the v1 helper ignores `--sides`, raises the Screen
/// Recording prompt and prints file paths where this shell reads JSON.
pub const PROTOCOL_V2_MARKER: &[u8] = b"PERMAGENT_AUDIOCAP_PROTOCOL_V2";

/// `stop` on stdin, then this long for the helper to finish its files.
const STOP_GRACE: Duration = Duration::from_secs(10);
/// The same wait when the audio is about to be deleted anyway.
const DISCARD_GRACE: Duration = Duration::from_secs(1);
/// After SIGTERM, before SIGKILL.
const TERMINATE_GRACE: Duration = Duration::from_secs(2);
/// After `meeting_stop`, how long chunks already cut may still be transcribed.
const TRANSCRIBE_DRAIN: Duration = Duration::from_secs(20);
/// `meeting_discard` waits this long for a transcription request already on its way,
/// so that the daemon does not store lines for a meeting after it was deleted.
const DISCARD_REQUEST_WAIT: Duration = Duration::from_secs(15);
/// A helper that has not said `ready` by now is killed (and counted as a crash).
const READY_TIMEOUT: Duration = Duration::from_secs(20);
/// Wait before starting the next part after a crash.
const RESTART_DELAY: Duration = Duration::from_millis(500);
/// A chunk still open this long after its track's last frame is ended.
const STALE_CHUNK: Duration = Duration::from_millis(1_500);
/// The supervisor's idle wake-up.
const TICK: Duration = Duration::from_millis(200);
/// The manifest is rewritten at most this often while recording.
const MANIFEST_INTERVAL: Duration = Duration::from_secs(2);
/// Repeating shell warnings (`falling-behind`, `transcription-failed`) at most this often.
const WARNING_REPEAT: Duration = Duration::from_secs(30);
/// At most this many `meeting_level` events in any one second.
const LEVELS_PER_SECOND: usize = 10;
/// `meeting_start` waits this long for `ready` before answering `starting`.
const START_WAIT: Duration = Duration::from_secs(5);
/// A stdout line longer than this is skipped (a `pcm` line is under 9 KiB).
const MAX_LINE_BYTES: usize = 64 * 1024;
/// The vocabulary JSON may be this long.
const MAX_VOCABULARY_BYTES: usize = 16 * 1024;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

// ── errors and wire types ──────────────────────────────────────────────────

/// What a rejected command carries: a stable `code` and words for a log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MeetingError {
    pub code: String,
    pub message: String,
}

impl MeetingError {
    pub fn new(code: &str, message: &str) -> Self {
        Self {
            code: code.to_string(),
            message: message.to_string(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sides {
    Mic,
    System,
    Both,
}

impl Sides {
    pub fn parse(value: &str) -> Option<Sides> {
        match value {
            "mic" => Some(Sides::Mic),
            "system" => Some(Sides::System),
            "both" => Some(Sides::Both),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Sides::Mic => "mic",
            Sides::System => "system",
            Sides::Both => "both",
        }
    }

    pub fn has_system(self) -> bool {
        self != Sides::Mic
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MeetingCapabilities {
    pub recorder: bool,
    pub system_audio: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MeetingStartReceipt {
    pub meeting_id: String,
    pub state: &'static str,
    pub sides: &'static str,
    pub audio_dir: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReceiptFile {
    pub part: u32,
    pub track: String,
    pub file: String,
    /// File time plus this is meeting time.
    pub start_ms: u64,
    /// False when the helper did not list the file as finished: its last few seconds
    /// may be missing.
    pub finished: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReceiptPart {
    pub n: u32,
    pub start_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MeetingStopReceipt {
    pub meeting_id: String,
    pub state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub duration_ms: u64,
    pub captured: Captured,
    pub files: Vec<ReceiptFile>,
    pub parts: Vec<ReceiptPart>,
    pub warnings: Vec<ManifestWarning>,
    pub backfill: usize,
    pub malformed_lines: u64,
    pub audio_dir: String,
    /// A clip of this meeting was handed to the daemon at least once (so the daemon may
    /// hold segments for it). For `meeting_discard`; not sent to the webview.
    #[serde(skip)]
    pub uploads_sent: bool,
    /// A transcription request was still on its way when this receipt was made. Only a
    /// discard waits for requests before it looks, so only there does `false` mean that
    /// none was.
    #[serde(skip)]
    pub request_in_flight: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MeetingDiscardReceipt {
    pub meeting_id: String,
    pub existed: bool,
    pub removed_files: u32,
    pub left: Vec<String>,
    /// The daemon may hold transcript segments for this meeting id: the caller must
    /// delete them (the shell has no route for it).
    pub segments_may_remain: bool,
}

/// Whether the daemon may hold segments for a discarded meeting. `stopped` is
/// `(uploads_sent, request_in_flight)` from the stop receipt when the meeting was the
/// active one; otherwise the shell cannot know, and a meeting that had a folder is
/// assumed to have been transcribed.
pub fn segments_may_remain(stopped: Option<(bool, bool)>, folder_existed: bool) -> bool {
    match stopped {
        Some((uploads_sent, request_in_flight)) => uploads_sent || request_in_flight,
        None => folder_existed,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MeetingStatus {
    pub state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub meeting_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sides: Option<&'static str>,
    pub part: u32,
    pub far_side_confirmed: bool,
    pub backfill: usize,
    pub recording: bool,
}

impl MeetingStatus {
    fn idle() -> Self {
        Self {
            state: "idle",
            meeting_id: None,
            reason: None,
            sides: None,
            part: 0,
            far_side_confirmed: false,
            backfill: 0,
            recording: false,
        }
    }
}

// ── capability gate (pure) ─────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelperProbe {
    /// No helper binary in this build.
    Missing,
    /// It is there and cannot be read.
    Unreadable,
    /// It is there and is not a protocol-v2 helper.
    Outdated,
    Ready,
}

pub fn contains_marker(bytes: &[u8], marker: &[u8]) -> bool {
    !marker.is_empty() && bytes.windows(marker.len()).any(|window| window == marker)
}

pub fn probe_helper(path: &Path) -> HelperProbe {
    match std::fs::read(path) {
        Ok(bytes) if contains_marker(&bytes, PROTOCOL_V2_MARKER) => HelperProbe::Ready,
        Ok(_) => HelperProbe::Outdated,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => HelperProbe::Missing,
        Err(_) => HelperProbe::Unreadable,
    }
}

/// `14.4.1` -> (14, 4); `15` -> (15, 0).
pub fn parse_os_version(text: &str) -> Option<(u32, u32)> {
    let mut numbers = text.trim().split('.');
    let major = numbers.next()?.parse::<u32>().ok()?;
    let minor = match numbers.next() {
        Some(minor) => minor.parse::<u32>().ok()?,
        None => 0,
    };
    Some((major, minor))
}

/// What this machine can record. `os` is the macOS version, `None` when it could not be
/// read. The helper is built for macOS 13.0; its system side needs 14.4.
pub fn capabilities_for(
    is_macos: bool,
    os: Option<(u32, u32)>,
    helper: HelperProbe,
) -> MeetingCapabilities {
    let answer = |recorder, system_audio, reason| MeetingCapabilities {
        recorder,
        system_audio,
        reason,
    };
    if !is_macos {
        return answer(false, false, Some("unsupported-platform"));
    }
    match helper {
        HelperProbe::Missing => return answer(false, false, Some("helper-missing")),
        HelperProbe::Unreadable => return answer(false, false, Some("helper-unreadable")),
        HelperProbe::Outdated => return answer(false, false, Some("helper-outdated")),
        HelperProbe::Ready => {}
    }
    match os {
        // The helper itself answers exit 3 for a system side it cannot record, so an
        // unreadable version only withholds the toggle.
        None => answer(true, false, Some("os-version-unknown")),
        Some(version) if version < (13, 0) => answer(false, false, Some("os-too-old")),
        Some(version) if version < (14, 4) => {
            answer(true, false, Some("system-audio-needs-macos-14.4"))
        }
        Some(_) => answer(true, true, None),
    }
}

#[cfg(target_os = "macos")]
fn macos_version() -> Option<(u32, u32)> {
    let mut buffer = [0_u8; 64];
    let mut length: libc::size_t = buffer.len();
    // SAFETY: the name is NUL-terminated, the buffer is ours and `length` is its size.
    let result = unsafe {
        libc::sysctlbyname(
            c"kern.osproductversion".as_ptr(),
            buffer.as_mut_ptr().cast::<libc::c_void>(),
            &mut length,
            std::ptr::null_mut(),
            0,
        )
    };
    if result != 0 || length == 0 || length > buffer.len() {
        return None;
    }
    let text = buffer[..length].split(|byte| *byte == 0).next()?;
    parse_os_version(std::str::from_utf8(text).ok()?)
}

#[cfg(not(target_os = "macos"))]
fn macos_version() -> Option<(u32, u32)> {
    None
}

struct CachedProbe {
    path: PathBuf,
    length: u64,
    modified: Option<SystemTime>,
    probe: HelperProbe,
}

/// The marker scan reads the whole helper; remember the answer until the file changes.
fn probe_cached(cache: &Mutex<Option<CachedProbe>>, path: Option<&Path>) -> HelperProbe {
    let Some(path) = path else {
        return HelperProbe::Missing;
    };
    let Ok(metadata) = std::fs::metadata(path) else {
        return HelperProbe::Missing;
    };
    let (length, modified) = (metadata.len(), metadata.modified().ok());
    let mut cache = lock(cache);
    if let Some(known) = cache.as_ref() {
        if known.path == path && known.length == length && known.modified == modified {
            return known.probe;
        }
    }
    let probe = probe_helper(path);
    *cache = Some(CachedProbe {
        path: path.to_path_buf(),
        length,
        modified,
        probe,
    });
    probe
}

// ── helper process: arguments, lines, stop ─────────────────────────────────

/// Everything one meeting was started with.
#[derive(Debug, Clone)]
pub struct MeetingConfig {
    pub meeting_id: String,
    pub sides: Sides,
    /// `None` is Auto.
    pub mic_device: Option<String>,
    pub include_bundle_id: Option<String>,
    pub own_bundle_id: String,
    pub helper: PathBuf,
    /// Arguments placed before the helper's own. Empty outside tests, where the helper
    /// is `/bin/sh -c <script> <name>`.
    pub launch_prefix: Vec<String>,
    pub dir: PathBuf,
    pub settings: PumpSettings,
    /// Whether a new part's files could be written into `dir` right now. Asked before a
    /// working helper is stopped for a failed file (`meeting_store::can_write_new_part`
    /// outside tests).
    pub can_write: fn(&Path) -> bool,
}

/// A microphone UID travels in argv and in a stdin line: no control characters, no
/// leading `--`, no white space at either end (the helper trims), at most 255 bytes.
pub fn valid_mic_uid(uid: &str) -> bool {
    !uid.is_empty()
        && uid.len() <= 255
        && uid.trim() == uid
        && !uid.starts_with("--")
        && !uid.chars().any(char::is_control)
}

/// The helper's arguments for one part of a meeting.
pub fn helper_args(
    config: &MeetingConfig,
    mic: Option<&str>,
    part: u32,
    start_ms: u64,
    parent_pid: u32,
) -> Vec<String> {
    let mut args = vec![
        "--out".to_string(),
        config.dir.to_string_lossy().into_owned(),
        "--parent-pid".to_string(),
        parent_pid.to_string(),
        "--sides".to_string(),
        config.sides.as_str().to_string(),
        "--mic-device".to_string(),
        mic.unwrap_or("auto").to_string(),
        "--exclude-bundle-id".to_string(),
        config.own_bundle_id.clone(),
    ];
    if let Some(bundle_id) = &config.include_bundle_id {
        args.push("--include-bundle-id".to_string());
        args.push(bundle_id.clone());
    }
    if part > 0 {
        args.push("--part".to_string());
        args.push(part.to_string());
        args.push("--start-ms".to_string());
        args.push(start_ms.to_string());
    }
    args
}

#[derive(Debug, PartialEq, Eq)]
enum LineRead {
    Line,
    /// The line was longer than the cap; it was skipped whole.
    TooLong,
    Eof,
}

/// Read one line into `buffer` (without its newline). Unlike `lines()`, bytes that are
/// not UTF-8 do not end the reading, and a line without end cannot fill memory.
fn read_capped_line<R: BufRead>(
    reader: &mut R,
    buffer: &mut Vec<u8>,
    cap: usize,
) -> std::io::Result<LineRead> {
    buffer.clear();
    let mut too_long = false;
    let mut any = false;
    loop {
        let available = match reader.fill_buf() {
            Ok(available) => available,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        if available.is_empty() {
            return Ok(if too_long {
                LineRead::TooLong
            } else if any {
                LineRead::Line
            } else {
                LineRead::Eof
            });
        }
        any = true;
        let newline = available.iter().position(|byte| *byte == b'\n');
        let take = newline.unwrap_or(available.len());
        if !too_long {
            if buffer.len() + take <= cap {
                buffer.extend_from_slice(&available[..take]);
            } else {
                too_long = true;
                buffer.clear();
            }
        }
        let consumed = match newline {
            Some(index) => index + 1,
            None => take,
        };
        reader.consume(consumed);
        if newline.is_some() {
            return Ok(if too_long {
                LineRead::TooLong
            } else {
                LineRead::Line
            });
        }
    }
}

fn wait_until(child: &mut Child, patience: Duration) -> Option<ExitStatus> {
    let deadline = Instant::now() + patience;
    loop {
        if let Ok(Some(status)) = child.try_wait() {
            return Some(status);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopHow {
    /// It had exited before anything was asked of it.
    AlreadyExited,
    /// It exited after `stop` on stdin.
    Graceful,
    /// It exited after SIGTERM.
    Terminated,
    /// It had to be killed.
    Killed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StopOutcome {
    pub how: StopHow,
    /// The exit code; `None` for a signal.
    pub code: Option<i32>,
}

/// The stop sequence: `stop` on stdin, up to `graceful` for the helper to finish its
/// files and exit, then SIGTERM and `terminate_grace`, then SIGKILL. Never signals a
/// process that has already been reaped. On return the child has exited.
pub fn stop_helper(
    child: &mut Child,
    stdin: Option<&mut ChildStdin>,
    graceful: Duration,
    terminate_grace: Duration,
) -> StopOutcome {
    if let Ok(Some(status)) = child.try_wait() {
        return StopOutcome {
            how: StopHow::AlreadyExited,
            code: status.code(),
        };
    }
    if let Some(stdin) = stdin {
        let _ = stdin.write_all(b"stop\n");
        let _ = stdin.flush();
    }
    if let Some(status) = wait_until(child, graceful) {
        return StopOutcome {
            how: StopHow::Graceful,
            code: status.code(),
        };
    }
    #[cfg(unix)]
    {
        // SAFETY: the child has not been reaped (try_wait returned None just now), so
        // its pid is still ours.
        unsafe {
            libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
        }
        if let Some(status) = wait_until(child, terminate_grace) {
            return StopOutcome {
                how: StopHow::Terminated,
                code: status.code(),
            };
        }
    }
    #[cfg(not(unix))]
    let _ = terminate_grace;
    let _ = child.kill();
    let code = child.wait().ok().and_then(|status| status.code());
    StopOutcome {
        how: StopHow::Killed,
        code,
    }
}

fn exit_label(outcome: StopOutcome) -> &'static str {
    match (outcome.how, outcome.code) {
        (StopHow::Killed, _) | (StopHow::Terminated, None) => "terminated",
        (_, Some(0)) => "clean",
        (_, Some(4)) => "unfinished-file",
        (StopHow::Terminated, Some(_)) => "terminated",
        _ => "crash",
    }
}

struct RunningHelper {
    child: Child,
    stdin: Option<ChildStdin>,
    readers: Vec<JoinHandle<()>>,
    spawned_at: Instant,
}

impl Drop for RunningHelper {
    fn drop(&mut self) {
        // The privacy fallback, as in v1: an owned helper is never left recording.
        // Every orderly path has already waited for the child, and then this does nothing.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

// ── events inside the shell ────────────────────────────────────────────────

/// Where `meeting_*` events go. The app's is [`AppSink`]; tests record them.
pub trait MeetingSink: Send + Sync + 'static {
    fn emit(&self, event: &'static str, payload: Value);
}

/// Events go out with the app-wide `emit`, like every other event of this shell.
///
/// WHO CAN RECEIVE THEM. A webview receives an event only for a listener it registered,
/// and registering goes through the event plugin's `listen` command, which Tauri checks
/// against the capabilities. `capabilities/default.json` has no `remote` block, so it
/// applies to the app's own pages only (tauri-utils `acl/resolved.rs`: no `remote` means
/// the local context alone; tauri `ipc/authority.rs` `resolve_access` requires the
/// caller's origin to match). A page loaded in the in-app browser (`browser-<n>`,
/// `browser-popup-<n>`) is a remote origin: it cannot register a listener, so it
/// receives nothing, transcript lines included.
///
/// WHY NOT `emit_to` THE MAIN WINDOW. It would not narrow anything and can duplicate:
/// in Tauri 2.11 a listener registered with the default target (`Any`, which is what
/// the frontend's `listen()` uses) matches every emit whatever its target
/// (`event/listener.rs`, `match_any_or_filter`), in every webview. So `emit_to("main")`
/// reaches exactly the same listeners as `emit`, and one `emit_to` per window would
/// deliver each event once per call to all of them. `browser.rs` pins the same choice
/// for its own events, for the same reason.
struct AppSink(AppHandle);

impl MeetingSink for AppSink {
    fn emit(&self, event: &'static str, payload: Value) {
        let _ = self.0.emit(event, payload);
    }
}

type SharedPoster = Arc<dyn ChunkPoster + Send + Sync>;
type Reply = Sender<Result<(), MeetingError>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StopMode {
    Normal,
    Quit,
    Discard,
}

impl StopMode {
    fn grace(self) -> Duration {
        match self {
            // Quit: the helper finishes its files by itself when its parent goes, so
            // the app does not wait longer for it than an ordinary stop does.
            StopMode::Normal | StopMode::Quit => STOP_GRACE,
            StopMode::Discard => DISCARD_GRACE,
        }
    }

    fn drain(self) -> Duration {
        match self {
            StopMode::Normal => TRANSCRIBE_DRAIN,
            StopMode::Quit | StopMode::Discard => Duration::ZERO,
        }
    }

    /// How long the supervisor waits for a request already on its way.
    fn request_wait(self) -> Duration {
        match self {
            StopMode::Discard => DISCARD_REQUEST_WAIT,
            StopMode::Normal | StopMode::Quit => Duration::ZERO,
        }
    }

    /// How long a command waits for the supervisor's receipt.
    fn patience(self) -> Duration {
        self.grace()
            + TERMINATE_GRACE
            + self.drain()
            + self.request_wait()
            + Duration::from_secs(10)
    }
}

enum Control {
    Pause(Reply),
    Resume(Reply),
    /// `None` is Auto.
    SetMic(Option<String>, Reply),
    Stop {
        mode: StopMode,
        reply: Sender<MeetingStopReceipt>,
    },
}

enum PumpNote {
    Transcribed { stored: Option<bool> },
    Backfilled(BackfillEntry),
    Finished,
}

enum Event {
    Helper { generation: u64, line: ParsedLine },
    HelperError { generation: u64, kind: &'static str },
    StdoutClosed { generation: u64 },
    Pump(PumpNote),
    Control(Control),
}

fn spawn_stdout_reader(
    stdout: std::process::ChildStdout,
    generation: u64,
    events: Sender<Event>,
) -> JoinHandle<()> {
    std::thread::spawn(move || {
        let mut reader = BufReader::with_capacity(64 * 1024, stdout);
        let mut buffer = Vec::with_capacity(16 * 1024);
        loop {
            let line = match read_capped_line(&mut reader, &mut buffer, MAX_LINE_BYTES) {
                Ok(LineRead::Line) => parse_line(&String::from_utf8_lossy(&buffer)),
                Ok(LineRead::TooLong) => ParsedLine::Malformed,
                Ok(LineRead::Eof) | Err(_) => break,
            };
            if line == ParsedLine::Empty {
                continue;
            }
            if events.send(Event::Helper { generation, line }).is_err() {
                break;
            }
        }
        let _ = events.send(Event::StdoutClosed { generation });
    })
}

/// stderr is read to the end, always, so the helper can never wait on it. Its lines go
/// to the app log (they may name audio devices); only an `ERROR` line's class goes on.
fn spawn_stderr_reader(
    stderr: std::process::ChildStderr,
    generation: u64,
    events: Sender<Event>,
) -> JoinHandle<()> {
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stderr);
        let mut buffer = Vec::new();
        loop {
            match read_capped_line(&mut reader, &mut buffer, MAX_LINE_BYTES) {
                Ok(LineRead::Line) => {
                    let line = String::from_utf8_lossy(&buffer);
                    eprintln!("[permagent-audiocap] {line}");
                    if let Some(kind) = stderr_error_kind(&line) {
                        let _ = events.send(Event::HelperError { generation, kind });
                    }
                }
                Ok(LineRead::TooLong) => {}
                Ok(LineRead::Eof) | Err(_) => break,
            }
        }
    })
}

// ── the wait between the chunker and the pump ──────────────────────────────

struct InFlight {
    offset_ms: u64,
    duration_ms: u64,
    clear_ms: u64,
}

struct LaneState {
    queue: ChunkQueue,
    /// No more chunks will come.
    closed: bool,
    /// Stop now: what is waiting or in flight has been taken for the backfill list.
    abandoned: bool,
    in_flight: Option<InFlight>,
}

enum Pushed {
    /// Queued; these older chunks had to go to stay within three minutes.
    Queued(Vec<Chunk>),
    /// The lane is closed; the chunk comes back.
    Closed(Chunk),
}

/// One track's chunks on their way to the daemon: one request in flight at a time.
struct Lane {
    track: Track,
    state: Mutex<LaneState>,
    wake: Condvar,
    /// A clip of this track was handed to the daemon at least once.
    posted: AtomicBool,
}

impl Lane {
    fn new(track: Track) -> Arc<Self> {
        Arc::new(Self {
            track,
            state: Mutex::new(LaneState {
                queue: ChunkQueue::new(QUEUE_LIMIT_MS),
                closed: false,
                abandoned: false,
                in_flight: None,
            }),
            wake: Condvar::new(),
            posted: AtomicBool::new(false),
        })
    }

    fn push(&self, chunk: Chunk) -> Pushed {
        let mut state = lock(&self.state);
        if state.closed {
            return Pushed::Closed(chunk);
        }
        let dropped = state.queue.push(chunk);
        self.wake.notify_all();
        Pushed::Queued(dropped)
    }

    fn close(&self) {
        lock(&self.state).closed = true;
        self.wake.notify_all();
    }

    /// Stop the pump and take what it had not finished.
    fn abandon(&self) -> (Vec<Chunk>, Option<InFlight>) {
        let mut state = lock(&self.state);
        state.closed = true;
        state.abandoned = true;
        let waiting = state.queue.take_all();
        let in_flight = state.in_flight.take();
        self.wake.notify_all();
        (waiting, in_flight)
    }

    /// The next chunk, waiting for one. `None` when the lane is closed and empty, or
    /// abandoned.
    fn next(&self) -> Option<Chunk> {
        let mut state = lock(&self.state);
        loop {
            if state.abandoned {
                return None;
            }
            if let Some(chunk) = state.queue.pop() {
                state.in_flight = Some(InFlight {
                    offset_ms: chunk.offset_ms,
                    duration_ms: chunk.duration_ms(),
                    clear_ms: chunk.clear_ms,
                });
                return Some(chunk);
            }
            if state.closed {
                return None;
            }
            state = self
                .wake
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }

    /// Sleep for a retry. `false` when the lane was abandoned meanwhile.
    fn sleep(&self, ms: u64) -> bool {
        let deadline = Instant::now() + Duration::from_millis(ms);
        let mut state = lock(&self.state);
        loop {
            if state.abandoned {
                return false;
            }
            let now = Instant::now();
            if now >= deadline {
                return true;
            }
            let (guard, _) = self
                .wake
                .wait_timeout(state, deadline - now)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state = guard;
        }
    }

    /// The chunk in flight is done. Runs `report` under the lane's lock unless the lane
    /// was abandoned, so nothing is reported after the supervisor has taken the chunk
    /// for the backfill list (and no segment can follow `meeting_state: stopped`).
    fn finish(&self, report: impl FnOnce()) -> bool {
        let mut state = lock(&self.state);
        if state.abandoned {
            return false;
        }
        state.in_flight = None;
        report();
        true
    }
}

fn backfill_entry(
    track: Track,
    offset_ms: u64,
    duration_ms: u64,
    clear_ms: u64,
    reason: &str,
) -> BackfillEntry {
    BackfillEntry {
        track: track.as_str().to_string(),
        offset_ms,
        duration_ms,
        clear_ms,
        reason: reason.to_string(),
    }
}

fn emit_segments(
    sink: &dyn MeetingSink,
    meeting_id: &str,
    track: Track,
    chunk: &Chunk,
    reply: &TranscribeReply,
) {
    let engine = reply.engine.as_deref().unwrap_or("unknown");
    let send = |start_ms: u64, end_ms: u64, text: &str| {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        sink.emit(
            EVENT_SEGMENT,
            json!({
                "meetingId": meeting_id,
                "track": track.as_str(),
                "startMs": start_ms,
                "endMs": end_ms,
                "text": text,
                "engine": engine,
            }),
        );
    };
    if reply.segments.is_empty() {
        // A daemon from before segments: one line for the whole chunk.
        send(chunk.offset_ms, chunk.end_ms(), &reply.text);
        return;
    }
    for segment in &reply.segments {
        send(segment.start_ms, segment.end_ms, &segment.text);
    }
}

/// One track's pump: one chunk at a time, in order.
fn run_pump(
    lane: Arc<Lane>,
    poster: SharedPoster,
    settings: PumpSettings,
    sink: Arc<dyn MeetingSink>,
    notes: Sender<Event>,
) {
    let track = lane.track;
    // After "not set up" or "unreachable": send nothing until then, set chunks aside.
    let mut resting: Option<(Instant, &'static str)> = None;
    while let Some(chunk) = lane.next() {
        let result = match resting {
            Some((until, reason)) if Instant::now() < until => {
                ChunkResult::Backfill { reason, rest_ms: 0 }
            }
            _ => {
                resting = None;
                lane.posted.store(true, Ordering::SeqCst);
                let upload = ChunkUpload::from_chunk(&chunk);
                deliver(&*poster, &upload, &settings, &mut |ms| lane.sleep(ms))
            }
        };
        match result {
            ChunkResult::Transcribed(reply) => {
                let stored = reply.segments_stored;
                let reported = lane
                    .finish(|| emit_segments(&*sink, &settings.meeting_id, track, &chunk, &reply));
                if reported {
                    let _ = notes.send(Event::Pump(PumpNote::Transcribed { stored }));
                }
            }
            ChunkResult::Backfill { reason, rest_ms } => {
                if rest_ms > 0 {
                    resting = Some((Instant::now() + Duration::from_millis(rest_ms), reason));
                }
                if lane.finish(|| {}) {
                    let entry = backfill_entry(
                        track,
                        chunk.offset_ms,
                        chunk.duration_ms(),
                        chunk.clear_ms,
                        reason,
                    );
                    let _ = notes.send(Event::Pump(PumpNote::Backfilled(entry)));
                }
            }
            ChunkResult::Abandoned => break,
        }
    }
    let _ = notes.send(Event::Pump(PumpNote::Finished));
}

/// Lets through at most ten level events in any one second. A fixed 100 ms spacing
/// would do the same on paper and drop every other event whenever the helper's ten a
/// second arrive a few milliseconds early.
#[derive(Debug, Default)]
struct LevelGate {
    sent: VecDeque<u64>,
}

impl LevelGate {
    fn allow(&mut self, now_ms: u64) -> bool {
        while self
            .sent
            .front()
            .is_some_and(|at| now_ms.saturating_sub(*at) >= 1_000)
        {
            self.sent.pop_front();
        }
        if self.sent.len() >= LEVELS_PER_SECOND {
            return false;
        }
        self.sent.push_back(now_ms);
        true
    }
}

/// How much later than its own count a restarted part's times really are. The helper
/// counts a part's time from its `ready`; the shell chose `--start-ms` a moment earlier.
/// `clock_at_ready_ms` is the shell's meeting clock when `ready` arrived (carried on from
/// the part before). Part 0 defines meeting time and is never moved.
fn part_shift_ms(part: u32, start_ms: u64, clock_at_ready_ms: Option<u64>) -> u64 {
    if part == 0 {
        return 0;
    }
    clock_at_ready_ms.map_or(0, |now_ms| now_ms.saturating_sub(start_ms))
}

/// The optional fields of one `meeting_warning`.
#[derive(Debug, Default, Clone, Copy)]
struct WarningNote<'a> {
    detail: Option<&'a str>,
    track: Option<Track>,
    cleared: bool,
    /// For the log, not a fault to show.
    info: bool,
    ms: Option<u64>,
    duration_ms: Option<u64>,
}

fn warning_payload(meeting_id: &str, code: &str, note: WarningNote<'_>) -> Value {
    let mut payload = json!({
        "meetingId": meeting_id,
        "code": code,
    });
    if let Some(detail) = note.detail {
        payload["detail"] = json!(detail);
    }
    if let Some(track) = note.track {
        payload["track"] = json!(track.as_str());
    }
    if note.cleared {
        payload["cleared"] = json!(true);
    }
    if note.info {
        payload["info"] = json!(true);
    }
    if let Some(ms) = note.ms {
        payload["ms"] = json!(ms);
    }
    if let Some(duration_ms) = note.duration_ms {
        payload["durationMs"] = json!(duration_ms);
    }
    payload
}

// ── the supervisor: one thread owns the helper and the meeting ─────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// The first helper has been started and has not said `ready`.
    Starting,
    Recording,
    /// The helper is gone and the next part is about to start (or is starting).
    Restarting,
    /// The recording ended on its own; waiting for `meeting_stop`.
    Failed,
    Stopping,
    Stopped,
}

struct Supervisor {
    config: MeetingConfig,
    sink: Arc<dyn MeetingSink>,
    status: Arc<Mutex<MeetingStatus>>,
    /// The own-sound flag of THIS meeting. Each meeting has its own, so a meeting that
    /// is being replaced cannot switch off its successor's.
    recording: Arc<AtomicBool>,
    /// The stop receipt, kept for a caller that gave up waiting for it.
    kept_receipt: Arc<Mutex<Option<MeetingStopReceipt>>>,
    events: Receiver<Event>,
    events_tx: Sender<Event>,
    /// Commands and pump notes set aside while helper output was being drained.
    deferred: VecDeque<Event>,
    lanes: [Arc<Lane>; 2],
    pumps_running: usize,
    chunkers: [Chunker; 2],
    last_frame_at: [Option<Instant>; 2],
    book: WarningBook,
    policy: RestartPolicy,
    manifest: Manifest,
    manifest_dirty: bool,
    last_manifest_write: Instant,
    helper: Option<RunningHelper>,
    /// Counts helper processes; lines from an earlier one are ignored.
    generation: u64,
    part: u32,
    /// `--start-ms` of the current part.
    part_start_ms: u64,
    /// Added to every time the current part reports (see [`part_shift_ms`]).
    part_shift_ms: u64,
    ready_seen: bool,
    /// An instant and the meeting time at it, from the latest `ready`.
    meeting_clock: Option<(Instant, u64)>,
    last_line_at: Option<Instant>,
    last_error_kind: Option<&'static str>,
    stopped_line: Option<HelperStopped>,
    mic: Option<String>,
    paused: bool,
    phase: Phase,
    failure: Option<String>,
    restart_at: Option<(Instant, u32, u64)>,
    file_restart_pending: bool,
    far_side_confirmed: bool,
    heard: Captured,
    level_gate: LevelGate,
    epoch: Instant,
    started: Option<Sender<Result<(), MeetingError>>>,
    transcription_down: bool,
    unstored_told: bool,
    audio_not_saved_told: bool,
    last_failed_warning: Option<Instant>,
    last_behind_warning: Option<Instant>,
}

/// What `meeting_start` holds on to.
struct Launched {
    control: Sender<Event>,
    started: Receiver<Result<(), MeetingError>>,
    status: Arc<Mutex<MeetingStatus>>,
    recording: Arc<AtomicBool>,
    kept_receipt: Arc<Mutex<Option<MeetingStopReceipt>>>,
}

/// Start the supervisor and the two pumps for one meeting.
fn launch(
    config: MeetingConfig,
    first_free_part: u32,
    sink: Arc<dyn MeetingSink>,
    poster: SharedPoster,
) -> Launched {
    let (events_tx, events) = mpsc::channel();
    let (started_tx, started) = mpsc::channel();
    let lanes = [Lane::new(Track::Me), Lane::new(Track::Them)];
    for lane in &lanes {
        let (lane, poster, sink) = (lane.clone(), poster.clone(), sink.clone());
        let (settings, notes) = (config.settings.clone(), events_tx.clone());
        std::thread::spawn(move || run_pump(lane, poster, settings, sink, notes));
    }
    let status = Arc::new(Mutex::new(MeetingStatus::idle()));
    let created_at = chrono::Utc::now().to_rfc3339();
    let mut manifest = Manifest::new(&config.meeting_id, config.sides.as_str(), created_at);
    manifest.include_bundle_id = config.include_bundle_id.clone();
    let recording = Arc::new(AtomicBool::new(true));
    let kept_receipt = Arc::new(Mutex::new(None));
    let supervisor = Supervisor {
        mic: config.mic_device.clone(),
        config,
        sink,
        status: status.clone(),
        recording: recording.clone(),
        kept_receipt: kept_receipt.clone(),
        events,
        events_tx: events_tx.clone(),
        deferred: VecDeque::new(),
        lanes,
        pumps_running: 2,
        chunkers: [Chunker::new(Track::Me), Chunker::new(Track::Them)],
        last_frame_at: [None, None],
        book: WarningBook::new(),
        policy: RestartPolicy::new(first_free_part),
        manifest,
        manifest_dirty: true,
        last_manifest_write: Instant::now(),
        helper: None,
        generation: 0,
        part: 0,
        part_start_ms: 0,
        part_shift_ms: 0,
        ready_seen: false,
        meeting_clock: None,
        last_line_at: None,
        last_error_kind: None,
        stopped_line: None,
        paused: false,
        phase: Phase::Starting,
        failure: None,
        restart_at: None,
        file_restart_pending: false,
        far_side_confirmed: false,
        heard: Captured::default(),
        level_gate: LevelGate::default(),
        epoch: Instant::now(),
        started: Some(started_tx),
        transcription_down: false,
        unstored_told: false,
        audio_not_saved_told: false,
        last_failed_warning: None,
        last_behind_warning: None,
    };
    supervisor.publish();
    std::thread::spawn(move || supervisor.run());
    Launched {
        control: events_tx,
        started,
        status,
        recording,
        kept_receipt,
    }
}

impl Supervisor {
    fn run(mut self) {
        self.emit_state();
        self.spawn_part(0, 0);
        loop {
            if let Some(event) = self.next_event(TICK) {
                if self.handle(event) {
                    break;
                }
            }
            self.tick();
        }
    }

    fn next_event(&mut self, wait: Duration) -> Option<Event> {
        if let Some(event) = self.deferred.pop_front() {
            return Some(event);
        }
        self.events.recv_timeout(wait).ok()
    }

    fn now_ms(&self) -> u64 {
        self.epoch.elapsed().as_millis() as u64
    }

    /// The shell's own estimate of meeting time at `at`.
    fn clock_ms(&self, at: Instant) -> Option<u64> {
        let (anchor, anchor_ms) = self.meeting_clock?;
        Some(anchor_ms + at.saturating_duration_since(anchor).as_millis() as u64)
    }

    fn is_live(&self) -> bool {
        matches!(
            self.phase,
            Phase::Starting | Phase::Recording | Phase::Restarting
        )
    }

    fn state_name(&self) -> &'static str {
        match self.phase {
            Phase::Starting => "starting",
            Phase::Recording | Phase::Restarting => {
                if self.paused {
                    "paused"
                } else {
                    "recording"
                }
            }
            Phase::Failed => "failed",
            Phase::Stopping => "stopping",
            Phase::Stopped => "stopped",
        }
    }

    fn publish(&self) {
        let mut status = lock(&self.status);
        *status = MeetingStatus {
            state: self.state_name(),
            meeting_id: Some(self.config.meeting_id.clone()),
            reason: self.failure.clone(),
            sides: Some(self.config.sides.as_str()),
            part: self.part,
            far_side_confirmed: self.far_side_confirmed,
            backfill: self.manifest.backfill.len(),
            recording: self.recording.load(Ordering::SeqCst),
        };
    }

    fn emit_state(&self) {
        self.publish();
        let mut payload = json!({
            "meetingId": self.config.meeting_id,
            "state": self.state_name(),
            "part": self.part,
        });
        if let Some(reason) = &self.failure {
            payload["reason"] = json!(reason);
        }
        self.sink.emit(EVENT_STATE, payload);
    }

    fn emit_warning(&self, code: &str, note: WarningNote<'_>) {
        let payload = warning_payload(&self.config.meeting_id, code, note);
        self.sink.emit(EVENT_WARNING, payload);
    }

    /// A warning the shell itself raises: counted in the manifest and sent.
    fn raise(&mut self, code: &str, detail: Option<&str>, track: Option<Track>) {
        self.manifest.note_warning(code, detail, track, None);
        self.manifest_dirty = true;
        let note = WarningNote {
            detail,
            track,
            ..WarningNote::default()
        };
        self.emit_warning(code, note);
    }

    /// The same, for something the webview should log and not show as a fault.
    fn raise_info(&mut self, code: &str) {
        self.manifest.note_warning(code, None, None, None);
        self.manifest_dirty = true;
        let note = WarningNote {
            info: true,
            ..WarningNote::default()
        };
        self.emit_warning(code, note);
    }

    fn apply(&mut self, effects: WarnEffects) {
        for warning in &effects.warnings {
            let note = WarningNote {
                detail: warning.detail,
                track: warning.track,
                cleared: warning.cleared,
                info: false,
                ms: warning.ms,
                duration_ms: warning.duration_ms,
            };
            self.emit_warning(warning.code, note);
        }
        if effects.far_side_confirmed && !self.far_side_confirmed {
            self.far_side_confirmed = true;
            self.publish();
            self.sink.emit(EVENT_SYSTEM_AUDIO_READY, Value::Null);
        }
    }

    fn write_manifest_now(&mut self) {
        self.manifest_dirty = false;
        self.last_manifest_write = Instant::now();
        if let Err(error) = write_manifest(&self.config.dir, &self.manifest) {
            eprintln!("[permagent-app] meeting manifest was not written: {error}");
        }
    }

    // ── helper lifecycle ──

    fn spawn_part(&mut self, part: u32, start_ms: u64) {
        self.generation += 1;
        self.part = part;
        self.part_start_ms = start_ms;
        self.part_shift_ms = 0;
        self.ready_seen = false;
        self.stopped_line = None;
        self.last_error_kind = None;
        self.last_line_at = None;
        self.manifest.parts.push(ManifestPart {
            n: part,
            start_ms,
            ..ManifestPart::default()
        });
        self.manifest_dirty = true;
        let args = helper_args(
            &self.config,
            self.mic.as_deref(),
            part,
            start_ms,
            std::process::id(),
        );
        let mut command = Command::new(&self.config.helper);
        command
            .args(&self.config.launch_prefix)
            .args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(error) => {
                eprintln!("[permagent-app] the meeting recorder helper did not start: {error}");
                self.close_part(start_ms, "spawn-failed");
                self.fail("spawn-failed");
                return;
            }
        };
        let mut readers = Vec::new();
        if let Some(stdout) = child.stdout.take() {
            readers.push(spawn_stdout_reader(
                stdout,
                self.generation,
                self.events_tx.clone(),
            ));
        }
        if let Some(stderr) = child.stderr.take() {
            readers.push(spawn_stderr_reader(
                stderr,
                self.generation,
                self.events_tx.clone(),
            ));
        }
        let stdin = child.stdin.take();
        self.helper = Some(RunningHelper {
            child,
            stdin,
            readers,
            spawned_at: Instant::now(),
        });
        self.publish();
    }

    fn write_command(&mut self, line: &str) {
        let Some(stdin) = self
            .helper
            .as_mut()
            .and_then(|helper| helper.stdin.as_mut())
        else {
            return;
        };
        // A failed write means the helper is going; its closed stdout says the rest.
        let _ = stdin
            .write_all(format!("{line}\n").as_bytes())
            .and_then(|()| stdin.flush());
    }

    /// Handle what the readers of the current helper have already sent, and set aside
    /// everything else. Called once the helper has exited and its readers are joined,
    /// so all of its output is in the channel.
    fn drain_helper_events(&mut self) {
        while let Ok(event) = self.events.try_recv() {
            match event {
                Event::Helper { generation, line } => {
                    if generation == self.generation {
                        self.on_line(line);
                    }
                }
                Event::HelperError { generation, kind } => {
                    if generation == self.generation {
                        self.last_error_kind = Some(kind);
                    }
                }
                Event::StdoutClosed { .. } => {}
                other => self.deferred.push_back(other),
            }
        }
    }

    /// Stop the current helper and take in the last of its output.
    fn stop_current(&mut self, graceful: Duration) -> Option<StopOutcome> {
        let mut helper = self.helper.take()?;
        let outcome = stop_helper(
            &mut helper.child,
            helper.stdin.as_mut(),
            graceful,
            TERMINATE_GRACE,
        );
        drop(helper.stdin.take());
        for reader in helper.readers.drain(..) {
            let _ = reader.join();
        }
        drop(helper);
        self.drain_helper_events();
        self.file_restart_pending = false;
        Some(outcome)
    }

    /// Meeting time at which the current part's audio ended.
    fn audio_end_ms(&self) -> u64 {
        let mut end = self.part_start_ms;
        for chunker in &self.chunkers {
            if let Some(ms) = chunker.audio_end_ms() {
                end = end.max(ms);
            }
        }
        if self.ready_seen {
            if let Some(ms) = self.last_line_at.and_then(|at| self.clock_ms(at)) {
                end = end.max(ms);
            }
        }
        if let Some(stopped) = &self.stopped_line {
            end = end.max(stopped.duration_ms);
        }
        end
    }

    fn flush_chunkers(&mut self) {
        for track in Track::ALL {
            if let Some(chunk) = self.chunkers[track.index()].flush() {
                self.enqueue(chunk);
            }
        }
    }

    /// Record how the current part ended.
    fn close_part(&mut self, end_ms: u64, exit: &str) {
        let part_n = self.part;
        let mut files = BTreeMap::new();
        let mut unfinished = Vec::new();
        if let Ok(contents) = read_folder(&self.config.dir) {
            for (track, part, name) in contents.audio {
                if part == part_n {
                    files.insert(track.as_str().to_string(), name);
                    unfinished.push(track.as_str().to_string());
                }
            }
        }
        let mut captured = None;
        if let Some(stopped) = &self.stopped_line {
            for (track, name) in &stopped.files {
                files.insert(track.as_str().to_string(), name.clone());
                unfinished.retain(|other| other != track.as_str());
            }
            captured = Some(Captured {
                me: stopped.captured_me,
                them: stopped.captured_them,
            });
            self.manifest.captured.me |= stopped.captured_me;
            self.manifest.captured.them |= stopped.captured_them;
        }
        if let Some(part) = self.manifest.part_mut(part_n) {
            part.end_ms = Some(end_ms);
            part.exit = Some(exit.to_string());
            part.files = files;
            part.unfinished = unfinished;
            part.captured = captured;
        }
        let known = self.manifest.duration_ms.unwrap_or(0);
        self.manifest.duration_ms = Some(known.max(end_ms));
        self.manifest_dirty = true;
    }

    fn fail(&mut self, reason: &str) {
        self.phase = Phase::Failed;
        self.failure = Some(reason.to_string());
        self.restart_at = None;
        self.recording.store(false, Ordering::SeqCst);
        self.manifest.state = "failed".to_string();
        self.write_manifest_now();
        self.emit_state();
        if let Some(started) = self.started.take() {
            let _ = started.send(Err(MeetingError::new(
                reason,
                "the meeting recorder could not start",
            )));
        }
    }

    /// The helper's stdout closed without a stop having been asked for.
    fn on_unexpected_exit(&mut self) {
        let Some(mut helper) = self.helper.take() else {
            return;
        };
        let status = wait_until(&mut helper.child, Duration::from_secs(3)).or_else(|| {
            let _ = helper.child.kill();
            helper.child.wait().ok()
        });
        let code = status.and_then(|status| status.code());
        drop(helper.stdin.take());
        for reader in helper.readers.drain(..) {
            let _ = reader.join();
        }
        drop(helper);
        self.drain_helper_events();
        self.file_restart_pending = false;
        let end_ms = self.audio_end_ms();
        self.flush_chunkers();
        let exit = classify_unexpected_exit(code, self.ready_seen, self.last_error_kind);
        eprintln!(
            "[permagent-app] meeting recorder helper exited on its own (part {}, code {:?}, {:?})",
            self.part, code, exit
        );
        match exit {
            UnexpectedExit::Refused(refusal) => {
                self.close_part(end_ms, "refused");
                self.fail(refusal.reason());
            }
            UnexpectedExit::Crash | UnexpectedExit::PartTaken => {
                let label = if exit == UnexpectedExit::PartTaken {
                    "part-taken"
                } else {
                    "crash"
                };
                self.close_part(end_ms, label);
                let now_ms = self.now_ms();
                match self.policy.on_crash(now_ms, end_ms) {
                    RestartDecision::Restart { part, start_ms } => {
                        self.begin_restart(part, start_ms, RESTART_DELAY);
                    }
                    RestartDecision::GiveUp => self.fail("helper-crashed"),
                }
            }
        }
    }

    fn begin_restart(&mut self, part: u32, start_ms: u64, delay: Duration) {
        self.phase = Phase::Restarting;
        self.restart_at = Some((Instant::now() + delay, part, start_ms));
        // The next process starts with nothing showing on its side.
        let cleared = self.book.on_helper_restart();
        self.apply(cleared);
        self.raise("recorder-restarting", None, None);
        self.publish();
    }

    /// `file-failed`: stop this helper cleanly and carry on in a new part, but only if
    /// a new part could be written. On a full disk the next helper would refuse to
    /// start (`ERROR write` before `ready`) and that would end the meeting; the helper
    /// that is running still streams audio for the transcript, so it is left alone.
    fn restart_for_file(&mut self) {
        if !(self.config.can_write)(&self.config.dir) {
            if !self.audio_not_saved_told {
                self.audio_not_saved_told = true;
                self.raise("audio-not-saved", None, None);
            }
            return;
        }
        let now_ms = self.now_ms();
        match self.policy.on_file_failed(now_ms, 0) {
            RestartDecision::GiveUp => {
                if !self.audio_not_saved_told {
                    self.audio_not_saved_told = true;
                    self.raise("audio-not-saved", None, None);
                }
            }
            RestartDecision::Restart { part, .. } => {
                let outcome = self.stop_current(STOP_GRACE);
                let end_ms = self.audio_end_ms();
                self.flush_chunkers();
                self.close_part(end_ms, outcome.map_or("crash", exit_label));
                self.begin_restart(part, end_ms, Duration::ZERO);
            }
        }
    }

    // ── helper output ──

    fn on_line(&mut self, line: ParsedLine) {
        self.last_line_at = Some(Instant::now());
        match line {
            ParsedLine::Message(message) => self.on_message(message),
            ParsedLine::Malformed => {
                self.manifest.malformed_lines += 1;
                self.manifest_dirty = true;
            }
            ParsedLine::Unknown | ParsedLine::Empty => {}
        }
    }

    fn on_message(&mut self, message: HelperMessage) {
        if let HelperMessage::Part { n, ms } = &message {
            // Checked against what the helper was told, before any shift.
            if *n != self.part || *ms != self.part_start_ms {
                eprintln!(
                    "[permagent-app] meeting recorder helper reports part {n} at {ms} ms, \
                     expected part {} at {} ms",
                    self.part, self.part_start_ms
                );
            }
        }
        match shift_message(message, self.part_shift_ms) {
            HelperMessage::Ready {
                tracks,
                host_time_ns,
                wall_clock_ms,
            } => self.on_ready(&tracks, host_time_ns, wall_clock_ms),
            HelperMessage::Part { .. } => {}
            HelperMessage::Pcm { track, ms, samples } => self.on_pcm(track, ms, &samples),
            HelperMessage::Level { me, them } => self.on_level(me, them),
            HelperMessage::Warn(warn) => self.on_warn(&warn),
            HelperMessage::Stopped(stopped) => self.stopped_line = Some(stopped),
        }
    }

    fn on_ready(
        &mut self,
        tracks: &[Track],
        host_time_ns: Option<u64>,
        wall_clock_ms: Option<i64>,
    ) {
        self.ready_seen = true;
        let now = Instant::now();
        // A restarted part counts from this moment; the shell chose its `--start-ms` a
        // little earlier. The difference is added to every time the part reports.
        self.part_shift_ms = part_shift_ms(self.part, self.part_start_ms, self.clock_ms(now));
        let shift_ms = self.part_shift_ms;
        self.meeting_clock = Some((now, self.part_start_ms + shift_ms));
        let part_n = self.part;
        if let Some(part) = self.manifest.part_mut(part_n) {
            part.ready_delay_ms = Some(shift_ms);
            part.tracks = tracks
                .iter()
                .map(|track| track.as_str().to_string())
                .collect();
            part.host_time_ns = host_time_ns;
            part.wall_clock_ms = wall_clock_ms;
        }
        if self.manifest.started_wall_clock_ms.is_none() {
            self.manifest.started_wall_clock_ms = wall_clock_ms;
            self.manifest.started_host_time_ns = host_time_ns;
        }
        self.manifest_dirty = true;
        let was_restarting = self.phase == Phase::Restarting;
        if matches!(self.phase, Phase::Starting | Phase::Restarting) {
            self.phase = Phase::Recording;
        }
        if self.paused {
            self.write_command("pause");
        }
        if was_restarting {
            let note = WarningNote {
                cleared: true,
                ..WarningNote::default()
            };
            self.emit_warning("recorder-restarting", note);
            self.publish();
        } else {
            self.emit_state();
        }
        if let Some(started) = self.started.take() {
            let _ = started.send(Ok(()));
        }
    }

    fn on_pcm(&mut self, track: Track, ms: u64, samples: &[f32]) {
        let index = track.index();
        self.last_frame_at[index] = Some(Instant::now());
        let sound = has_sound(samples);
        if sound {
            match track {
                Track::Me => self.heard.me = true,
                Track::Them => self.heard.them = true,
            }
        }
        let effects = self.book.on_pcm(track, sound);
        self.apply(effects);
        let chunks = self.chunkers[index].push(ms, samples);
        for chunk in chunks {
            self.enqueue(chunk);
        }
    }

    fn on_level(&mut self, me: f32, them: f32) {
        let now_ms = self.now_ms();
        if !self.level_gate.allow(now_ms) {
            return;
        }
        // Three decimals, as the helper sends them (an f32 would print its binary tail).
        let unit = |level: f32| (f64::from(level) * 1_000.0).round() / 1_000.0;
        self.sink.emit(
            EVENT_LEVEL,
            json!({ "meetingId": self.config.meeting_id, "me": unit(me), "them": unit(them) }),
        );
    }

    fn on_warn(&mut self, warn: &HelperWarn) {
        let effects = self.book.on_warn(warn);
        if let Some((code, detail)) = &effects.record {
            self.manifest
                .note_warning(code, detail.as_deref(), warn.track, warn.ms);
            self.manifest_dirty = true;
        }
        if effects.mic_reset_to_auto {
            self.mic = None;
        }
        if effects.file_failed {
            self.file_restart_pending = true;
        }
        self.apply(effects);
    }

    fn enqueue(&mut self, chunk: Chunk) {
        let track = chunk.track;
        let (set_aside, reason) = match self.lanes[track.index()].push(chunk) {
            Pushed::Queued(dropped) => (dropped, "falling-behind"),
            Pushed::Closed(chunk) => (vec![chunk], "stopped"),
        };
        if set_aside.is_empty() {
            return;
        }
        for old in &set_aside {
            self.manifest.backfill.push(backfill_entry(
                track,
                old.offset_ms,
                old.duration_ms(),
                old.clear_ms,
                reason,
            ));
        }
        self.manifest_dirty = true;
        let due = self
            .last_behind_warning
            .map_or(true, |at| at.elapsed() >= WARNING_REPEAT);
        if reason == "falling-behind" && due {
            self.last_behind_warning = Some(Instant::now());
            self.raise("falling-behind", None, Some(track));
        }
    }

    fn on_pump_note(&mut self, note: PumpNote) {
        match note {
            PumpNote::Transcribed { stored } => {
                if self.transcription_down {
                    self.transcription_down = false;
                    let note = WarningNote {
                        cleared: true,
                        ..WarningNote::default()
                    };
                    self.emit_warning("transcription-unavailable", note);
                }
                if stored == Some(false) && !self.unstored_told {
                    self.unstored_told = true;
                    self.raise_info("segments-not-stored");
                }
            }
            PumpNote::Backfilled(entry) => {
                let reason = entry.reason.clone();
                self.manifest.backfill.push(entry);
                self.manifest_dirty = true;
                match reason.as_str() {
                    "not-set-up" | "unreachable" | "unauthorized" => {
                        if !self.transcription_down {
                            self.transcription_down = true;
                            self.raise("transcription-unavailable", Some(reason.as_str()), None);
                        }
                    }
                    _ => {
                        let due = self
                            .last_failed_warning
                            .map_or(true, |at| at.elapsed() >= WARNING_REPEAT);
                        if due {
                            self.last_failed_warning = Some(Instant::now());
                            self.raise("transcription-failed", Some(reason.as_str()), None);
                        }
                    }
                }
            }
            PumpNote::Finished => self.pumps_running = self.pumps_running.saturating_sub(1),
        }
    }

    // ── commands ──

    fn handle(&mut self, event: Event) -> bool {
        match event {
            Event::Helper { generation, line } => {
                if generation == self.generation {
                    self.on_line(line);
                }
            }
            Event::HelperError { generation, kind } => {
                if generation == self.generation {
                    self.last_error_kind = Some(kind);
                }
            }
            Event::StdoutClosed { generation } => {
                if generation == self.generation && self.helper.is_some() {
                    self.on_unexpected_exit();
                }
            }
            Event::Pump(note) => self.on_pump_note(note),
            Event::Control(control) => return self.on_control(control),
        }
        false
    }

    fn on_control(&mut self, control: Control) -> bool {
        match control {
            Control::Pause(reply) => {
                let _ = reply.send(self.set_paused(true));
            }
            Control::Resume(reply) => {
                let _ = reply.send(self.set_paused(false));
            }
            Control::SetMic(uid, reply) => {
                let _ = reply.send(self.set_mic(uid));
            }
            Control::Stop { mode, reply } => {
                let receipt = self.stop(mode);
                let _ = reply.send(receipt);
                return true;
            }
        }
        false
    }

    fn not_live() -> MeetingError {
        MeetingError::new("not-active", "no meeting is being recorded")
    }

    fn set_paused(&mut self, paused: bool) -> Result<(), MeetingError> {
        if !self.is_live() {
            return Err(Self::not_live());
        }
        if self.paused == paused {
            return Ok(());
        }
        self.paused = paused;
        if paused {
            // What was said just before the pause should not wait for the resume.
            self.flush_chunkers();
        }
        if self.ready_seen {
            self.write_command(if paused { "pause" } else { "resume" });
        }
        self.emit_state();
        Ok(())
    }

    fn set_mic(&mut self, uid: Option<String>) -> Result<(), MeetingError> {
        if !self.is_live() {
            return Err(Self::not_live());
        }
        let line = format!("mic {}", uid.as_deref().unwrap_or("auto"));
        self.mic = uid;
        self.write_command(&line);
        Ok(())
    }

    fn refuse(control: Control) {
        let stopping = || MeetingError::new("stopping", "the meeting is being stopped");
        match control {
            Control::Pause(reply) | Control::Resume(reply) | Control::SetMic(_, reply) => {
                let _ = reply.send(Err(stopping()));
            }
            // Dropping the reply tells a second `meeting_stop` that it lost the race.
            Control::Stop { .. } => {}
        }
    }

    /// Close the lanes, give the pumps `drain` to finish what was cut, and put the rest
    /// on the backfill list.
    fn finish_pumps(&mut self, drain: Duration) {
        for lane in &self.lanes {
            lane.close();
        }
        let deadline = Instant::now() + drain;
        while self.pumps_running > 0 {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            match self.next_event(left.min(TICK)) {
                Some(Event::Pump(note)) => self.on_pump_note(note),
                Some(Event::Control(control)) => Self::refuse(control),
                Some(_) | None => {}
            }
        }
        for track in Track::ALL {
            let (waiting, in_flight) = self.lanes[track.index()].abandon();
            for chunk in &waiting {
                self.manifest.backfill.push(backfill_entry(
                    track,
                    chunk.offset_ms,
                    chunk.duration_ms(),
                    chunk.clear_ms,
                    "stopped",
                ));
            }
            if let Some(flying) = in_flight {
                self.manifest.backfill.push(backfill_entry(
                    track,
                    flying.offset_ms,
                    flying.duration_ms,
                    flying.clear_ms,
                    "stopped",
                ));
            }
        }
        // Notes the pumps sent before they were stopped.
        while let Some(event) = self
            .deferred
            .pop_front()
            .or_else(|| self.events.try_recv().ok())
        {
            match event {
                Event::Pump(note) => self.on_pump_note(note),
                Event::Control(control) => Self::refuse(control),
                _ => {}
            }
        }
    }

    fn stop(&mut self, mode: StopMode) -> MeetingStopReceipt {
        self.phase = Phase::Stopping;
        self.restart_at = None;
        self.emit_state();
        if self.helper.is_some() {
            let outcome = self.stop_current(mode.grace());
            let end_ms = self.audio_end_ms();
            self.flush_chunkers();
            self.close_part(end_ms, outcome.map_or("crash", exit_label));
        } else {
            self.flush_chunkers();
        }
        self.finish_pumps(mode.drain());
        let request_in_flight = self.wait_for_requests(mode.request_wait());
        self.manifest.captured.me |= self.heard.me;
        self.manifest.captured.them |= self.heard.them;
        self.manifest.state = if self.failure.is_some() {
            "failed".to_string()
        } else {
            "stopped".to_string()
        };
        if mode != StopMode::Discard {
            self.write_manifest_now();
        }
        self.recording.store(false, Ordering::SeqCst);
        let mut receipt = self.receipt();
        receipt.request_in_flight = request_in_flight;
        // Kept before `stopped` is announced: whoever sees that state can collect it.
        *lock(&self.kept_receipt) = Some(receipt.clone());
        self.phase = Phase::Stopped;
        self.emit_state();
        receipt
    }

    /// After the lanes were abandoned: wait for the pumps to come back from a request
    /// that was already on its way. Returns whether one is still out.
    fn wait_for_requests(&mut self, wait: Duration) -> bool {
        let deadline = Instant::now() + wait;
        while self.pumps_running > 0 {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            match self.next_event(left.min(TICK)) {
                Some(Event::Pump(note)) => self.on_pump_note(note),
                Some(Event::Control(control)) => Self::refuse(control),
                Some(_) | None => {}
            }
        }
        self.pumps_running > 0
    }

    fn receipt(&self) -> MeetingStopReceipt {
        let mut files = Vec::new();
        let mut parts = Vec::new();
        for part in &self.manifest.parts {
            // Meeting time of the part's file time 0.
            let start_ms = part.start_ms + part.ready_delay_ms.unwrap_or(0);
            for (track, file) in &part.files {
                files.push(ReceiptFile {
                    part: part.n,
                    track: track.clone(),
                    file: file.clone(),
                    start_ms,
                    finished: !part.unfinished.contains(track),
                });
            }
            parts.push(ReceiptPart {
                n: part.n,
                start_ms,
                end_ms: part.end_ms,
                exit: part.exit.clone(),
            });
        }
        MeetingStopReceipt {
            meeting_id: self.config.meeting_id.clone(),
            state: if self.failure.is_some() {
                "failed"
            } else {
                "stopped"
            },
            reason: self.failure.clone(),
            duration_ms: self.manifest.duration_ms.unwrap_or(0),
            captured: self.manifest.captured,
            files,
            parts,
            warnings: self.manifest.warnings.clone(),
            backfill: self.manifest.backfill.len(),
            malformed_lines: self.manifest.malformed_lines,
            audio_dir: self.config.dir.to_string_lossy().into_owned(),
            uploads_sent: self
                .lanes
                .iter()
                .any(|lane| lane.posted.load(Ordering::SeqCst)),
            request_in_flight: false,
        }
    }

    // ── time ──

    fn tick(&mut self) {
        if self.is_live() {
            if let Some((at, part, start_ms)) = self.restart_at {
                if Instant::now() >= at {
                    self.restart_at = None;
                    // The time the helper was away is meeting time too.
                    let now_ms = self.clock_ms(Instant::now()).unwrap_or(start_ms);
                    self.spawn_part(part, start_ms.max(now_ms));
                }
            }
            if !self.ready_seen {
                if let Some(helper) = self.helper.as_mut() {
                    if helper.spawned_at.elapsed() > READY_TIMEOUT {
                        // Its closed stdout then reports it as a crash.
                        let _ = helper.child.kill();
                    }
                }
            }
            if self.file_restart_pending {
                self.file_restart_pending = false;
                if self.phase == Phase::Recording && self.helper.is_some() && self.ready_seen {
                    self.restart_for_file();
                }
            }
            for track in Track::ALL {
                let index = track.index();
                let stale = self.last_frame_at[index].is_some_and(|at| at.elapsed() > STALE_CHUNK);
                if stale && self.chunkers[index].has_open_chunk() {
                    if let Some(chunk) = self.chunkers[index].flush() {
                        self.enqueue(chunk);
                    }
                }
            }
        }
        if self.manifest_dirty && self.last_manifest_write.elapsed() >= MANIFEST_INTERVAL {
            self.write_manifest_now();
            self.publish();
        }
    }
}

// ── app state and commands ─────────────────────────────────────────────────

struct ActiveMeeting {
    meeting_id: String,
    control: Sender<Event>,
    status: Arc<Mutex<MeetingStatus>>,
    recording: Arc<AtomicBool>,
    kept_receipt: Arc<Mutex<Option<MeetingStopReceipt>>>,
}

impl ActiveMeeting {
    fn of(meeting_id: &str, launched: &Launched) -> Self {
        Self {
            meeting_id: meeting_id.to_string(),
            control: launched.control.clone(),
            status: launched.status.clone(),
            recording: launched.recording.clone(),
            kept_receipt: launched.kept_receipt.clone(),
        }
    }
}

/// Tauri-managed state of the meeting recorder.
pub struct MeetingRecorderState {
    active: Mutex<Option<ActiveMeeting>>,
    helper_probe: Mutex<Option<CachedProbe>>,
}

impl MeetingRecorderState {
    pub fn new() -> Self {
        Self {
            active: Mutex::new(None),
            helper_probe: Mutex::new(None),
        }
    }
}

/// Whether the active meeting is recording. The flag is the meeting's own: a failed
/// meeting that is still being wound down cannot answer for the one that replaced it.
fn recording_now(state: &MeetingRecorderState) -> bool {
    let active = lock(&state.active);
    let recording = active
        .as_ref()
        .is_some_and(|current| current.recording.load(Ordering::SeqCst));
    recording
}

/// Make room for a new meeting. A meeting that is live refuses (`already-recording`);
/// one that ended on its own and was never collected is told to finish and is let go.
fn release_finished(active: &mut Option<ActiveMeeting>) -> Result<(), MeetingError> {
    let Some(current) = active.as_ref() else {
        return Ok(());
    };
    let current_state = lock(&current.status).state;
    if current_state != "failed" && current_state != "stopped" {
        return Err(MeetingError::new(
            "already-recording",
            "a meeting is already being recorded",
        ));
    }
    let (reply, _unread) = mpsc::channel();
    let _ = current.control.send(Event::Control(Control::Stop {
        mode: StopMode::Normal,
        reply,
    }));
    *active = None;
    Ok(())
}

/// The own-sound rule for native code: while this is true, play no sound through a
/// webview (see `meeting_is_recording` in the module documentation).
pub fn is_recording(app: &AppHandle) -> bool {
    app.try_state::<MeetingRecorderState>()
        .is_some_and(|state| recording_now(&state))
}

fn capabilities(app: &AppHandle) -> MeetingCapabilities {
    let state = app.state::<MeetingRecorderState>();
    let helper = crate::system_audio::sidecar_path(app);
    let probe = probe_cached(&state.helper_probe, helper.as_deref());
    capabilities_for(cfg!(target_os = "macos"), macos_version(), probe)
}

struct StartRequest {
    meeting_id: String,
    sides: String,
    mic_device: Option<String>,
    include_bundle_id: Option<String>,
    language: Option<String>,
    vocabulary: Option<Value>,
}

fn normalise_language(language: Option<String>) -> Result<Option<String>, MeetingError> {
    let Some(language) = language else {
        return Ok(None);
    };
    let language = language.trim().to_ascii_lowercase();
    if language.is_empty() {
        return Ok(None);
    }
    let plain = language
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if language.len() > 16 || !plain {
        return Err(MeetingError::new(
            "invalid-language",
            "language must be auto or a language code",
        ));
    }
    Ok(Some(language))
}

fn normalise_vocabulary(vocabulary: Option<Value>) -> Result<Option<String>, MeetingError> {
    let invalid = || {
        MeetingError::new(
            "invalid-vocabulary",
            "vocabulary must be a small JSON object",
        )
    };
    match vocabulary {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(object)) => {
            if object.is_empty() {
                return Ok(None);
            }
            // serde_json escapes control characters, so the text has no raw CR or LF.
            let text = serde_json::to_string(&Value::Object(object)).map_err(|_| invalid())?;
            if text.len() > MAX_VOCABULARY_BYTES {
                return Err(invalid());
            }
            Ok(Some(text))
        }
        Some(_) => Err(invalid()),
    }
}

fn normalise_mic(mic: Option<String>) -> Result<Option<String>, MeetingError> {
    match mic {
        None => Ok(None),
        Some(uid) if uid == "auto" || uid.is_empty() => Ok(None),
        Some(uid) if valid_mic_uid(&uid) => Ok(Some(uid)),
        Some(_) => Err(MeetingError::new(
            "invalid-mic",
            "that is not a usable microphone identifier",
        )),
    }
}

fn start_blocking(
    app: &AppHandle,
    request: StartRequest,
) -> Result<MeetingStartReceipt, MeetingError> {
    if !valid_meeting_id(&request.meeting_id) {
        return Err(MeetingError::new(
            "invalid-meeting-id",
            "the meeting id must be letters, digits, '-', '_' or '.'",
        ));
    }
    let sides = Sides::parse(&request.sides)
        .ok_or_else(|| MeetingError::new("invalid-sides", "sides must be mic, system or both"))?;
    let mic_device = normalise_mic(request.mic_device)?;
    let language = normalise_language(request.language)?;
    let vocabulary = normalise_vocabulary(request.vocabulary)?;
    let own_bundle_id = app.config().identifier.clone();
    let include_bundle_id = request.include_bundle_id.filter(|id| !id.is_empty());
    crate::system_audio::validate_source_scope(include_bundle_id.as_deref(), &own_bundle_id)
        .map_err(|message| MeetingError::new("invalid-app", &message))?;
    if include_bundle_id.is_some() && !sides.has_system() {
        return Err(MeetingError::new(
            "invalid-app",
            "an application can only be chosen when the computer's sound is recorded",
        ));
    }

    let available = capabilities(app);
    if !available.recorder {
        return Err(MeetingError::new(
            available.reason.unwrap_or("recorder-unavailable"),
            "meeting recording is not available on this Mac or in this build",
        ));
    }
    if sides.has_system() && !available.system_audio {
        return Err(MeetingError::new(
            "system-audio-unavailable",
            "recording the computer's sound needs macOS 14.4 or newer",
        ));
    }
    let helper = crate::system_audio::sidecar_path(app)
        .ok_or_else(|| MeetingError::new("helper-missing", "the recorder helper is missing"))?;
    let app_data = app
        .path()
        .app_data_dir()
        .map_err(|_| MeetingError::new("audio-folder", "the app data folder is unknown"))?;
    let root = meetings_root(&app_data);

    let state = app.state::<MeetingRecorderState>();
    let launched = {
        // Held from the check to the registration, so two starts cannot both pass.
        let mut active = lock(&state.active);
        release_finished(&mut active)?;
        let dir = create_meeting_dir(&root, &request.meeting_id).map_err(|error| match error {
            CreateError::InvalidId => {
                MeetingError::new("invalid-meeting-id", "the meeting id is not usable")
            }
            CreateError::AlreadyRecorded => MeetingError::new(
                "meeting-exists",
                "this meeting id already holds a recording",
            ),
            CreateError::NotPrivate | CreateError::Io(_) => {
                MeetingError::new("audio-folder", "the meeting's audio folder cannot be used")
            }
        })?;
        let first_free_part = read_folder(&dir).map_or(0, |contents| contents.first_free_part());
        let config = MeetingConfig {
            meeting_id: request.meeting_id.clone(),
            sides,
            mic_device,
            include_bundle_id,
            own_bundle_id,
            helper,
            launch_prefix: Vec::new(),
            dir: dir.clone(),
            settings: PumpSettings {
                meeting_id: request.meeting_id.clone(),
                language,
                vocabulary,
            },
            can_write: crate::meeting_store::can_write_new_part,
        };
        let poster = Arc::new(DaemonPoster::new());
        let warm = poster.clone();
        std::thread::spawn(move || {
            // Load the speech model while the first words are being said.
            if let Some(status) = warm.warm() {
                eprintln!("[permagent-app] dictation engine warm-up answered {status}");
            }
        });
        let launched = launch(
            config,
            first_free_part,
            Arc::new(AppSink(app.clone())),
            poster,
        );
        *active = Some(ActiveMeeting::of(&request.meeting_id, &launched));
        (launched, dir)
    };
    let (launched, dir) = launched;
    let receipt = |state_name: &'static str| MeetingStartReceipt {
        meeting_id: request.meeting_id.clone(),
        state: state_name,
        sides: sides.as_str(),
        audio_dir: dir.to_string_lossy().into_owned(),
    };
    match launched.started.recv_timeout(START_WAIT) {
        Ok(Ok(())) => Ok(receipt("recording")),
        Ok(Err(error)) => {
            // It never recorded: end the supervisor and leave no empty folder behind.
            let _ = stop_blocking(app, Some(request.meeting_id.as_str()), StopMode::Normal);
            let nothing_recorded = read_folder(&dir)
                .is_ok_and(|contents| contents.audio.is_empty() && contents.other.is_empty());
            if nothing_recorded {
                let _ = discard_meeting_dir(&root, &request.meeting_id);
            }
            Err(error)
        }
        Err(_) => Ok(receipt("starting")),
    }
}

/// What a command needs of the active meeting.
struct ActiveHandle {
    meeting_id: String,
    control: Sender<Event>,
    kept_receipt: Arc<Mutex<Option<MeetingStopReceipt>>>,
}

/// The active meeting; `not-active` when there is none or the caller named another.
fn active_handle(
    state: &MeetingRecorderState,
    meeting_id: Option<&str>,
) -> Result<ActiveHandle, MeetingError> {
    let active = lock(&state.active);
    let Some(current) = active.as_ref() else {
        return Err(Supervisor::not_live());
    };
    if meeting_id.is_some_and(|wanted| wanted != current.meeting_id) {
        return Err(MeetingError::new(
            "not-active",
            "that meeting is not the one being recorded",
        ));
    }
    Ok(ActiveHandle {
        meeting_id: current.meeting_id.clone(),
        control: current.control.clone(),
        kept_receipt: current.kept_receipt.clone(),
    })
}

fn forget_active(state: &MeetingRecorderState, meeting_id: &str) {
    let mut active = lock(&state.active);
    if active
        .as_ref()
        .is_some_and(|current| current.meeting_id == meeting_id)
    {
        *active = None;
    }
}

fn take_kept(kept: &Mutex<Option<MeetingStopReceipt>>) -> Option<MeetingStopReceipt> {
    lock(kept).take()
}

/// Stop the active meeting and hand back its receipt. The supervisor keeps a copy of the
/// receipt, so a caller that gave up waiting (`stop-timeout`) loses nothing: the next
/// call finds the meeting stopped and gets the kept receipt at once.
fn stop_active(
    state: &MeetingRecorderState,
    meeting_id: Option<&str>,
    mode: StopMode,
    patience: Duration,
) -> Result<MeetingStopReceipt, MeetingError> {
    let handle = active_handle(state, meeting_id)?;
    let collected = |receipt: MeetingStopReceipt| {
        forget_active(state, &handle.meeting_id);
        receipt
    };
    if let Some(receipt) = take_kept(&handle.kept_receipt) {
        return Ok(collected(receipt));
    }
    let (reply, answer) = mpsc::channel();
    if handle
        .control
        .send(Event::Control(Control::Stop { mode, reply }))
        .is_err()
    {
        // The supervisor has gone: having stopped (its receipt is kept), or without a
        // word, and then its helper went with it.
        return match take_kept(&handle.kept_receipt) {
            Some(receipt) => Ok(collected(receipt)),
            None => {
                forget_active(state, &handle.meeting_id);
                Err(Supervisor::not_live())
            }
        };
    }
    match answer.recv_timeout(patience) {
        Ok(receipt) => {
            let _ = take_kept(&handle.kept_receipt);
            Ok(collected(receipt))
        }
        Err(mpsc::RecvTimeoutError::Timeout) => Err(MeetingError::new(
            "stop-timeout",
            "the recorder is still stopping; call meeting_stop again for the receipt",
        )),
        // The supervisor let go of this request: it finished an earlier stop (the
        // receipt is kept) or another caller's stop is still under way.
        Err(mpsc::RecvTimeoutError::Disconnected) => match take_kept(&handle.kept_receipt) {
            Some(receipt) => Ok(collected(receipt)),
            None => Err(MeetingError::new(
                "stopping",
                "the meeting is already being stopped",
            )),
        },
    }
}

fn stop_blocking(
    app: &AppHandle,
    meeting_id: Option<&str>,
    mode: StopMode,
) -> Result<MeetingStopReceipt, MeetingError> {
    let state = app.state::<MeetingRecorderState>();
    stop_active(&state, meeting_id, mode, mode.patience())
}

fn simple_control(
    app: &AppHandle,
    meeting_id: Option<&str>,
    make: impl FnOnce(Reply) -> Control,
) -> Result<(), MeetingError> {
    let state = app.state::<MeetingRecorderState>();
    let handle = active_handle(&state, meeting_id)?;
    let (reply, answer) = mpsc::channel();
    handle
        .control
        .send(Event::Control(make(reply)))
        .map_err(|_| Supervisor::not_live())?;
    // The supervisor answers between events; a stop in progress is the longest wait.
    answer
        .recv_timeout(StopMode::Normal.patience())
        .map_err(|_| MeetingError::new("stopping", "the meeting is being stopped"))?
}

async fn off_main<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, MeetingError> + Send + 'static,
) -> Result<T, MeetingError> {
    match tauri::async_runtime::spawn_blocking(work).await {
        Ok(result) => result,
        Err(_) => Err(MeetingError::new("internal", "the recorder task failed")),
    }
}

#[tauri::command]
pub async fn meeting_capabilities(app: AppHandle) -> Result<MeetingCapabilities, MeetingError> {
    off_main(move || Ok(capabilities(&app))).await
}

#[tauri::command]
pub async fn meeting_start(
    app: AppHandle,
    meeting_id: String,
    sides: String,
    mic_device: Option<String>,
    include_bundle_id: Option<String>,
    language: Option<String>,
    vocabulary: Option<Value>,
) -> Result<MeetingStartReceipt, MeetingError> {
    let request = StartRequest {
        meeting_id,
        sides,
        mic_device,
        include_bundle_id,
        language,
        vocabulary,
    };
    off_main(move || start_blocking(&app, request)).await
}

#[tauri::command]
pub async fn meeting_pause(app: AppHandle, meeting_id: Option<String>) -> Result<(), MeetingError> {
    off_main(move || simple_control(&app, meeting_id.as_deref(), Control::Pause)).await
}

#[tauri::command]
pub async fn meeting_resume(
    app: AppHandle,
    meeting_id: Option<String>,
) -> Result<(), MeetingError> {
    off_main(move || simple_control(&app, meeting_id.as_deref(), Control::Resume)).await
}

#[tauri::command]
pub async fn meeting_set_mic(
    app: AppHandle,
    uid: String,
    meeting_id: Option<String>,
) -> Result<(), MeetingError> {
    let uid = normalise_mic(Some(uid))?;
    off_main(move || {
        simple_control(&app, meeting_id.as_deref(), |reply| {
            Control::SetMic(uid, reply)
        })
    })
    .await
}

#[tauri::command]
pub async fn meeting_stop(
    app: AppHandle,
    meeting_id: Option<String>,
) -> Result<MeetingStopReceipt, MeetingError> {
    off_main(move || stop_blocking(&app, meeting_id.as_deref(), StopMode::Normal)).await
}

#[tauri::command]
pub async fn meeting_discard(
    app: AppHandle,
    meeting_id: String,
) -> Result<MeetingDiscardReceipt, MeetingError> {
    off_main(move || {
        if !valid_meeting_id(&meeting_id) {
            return Err(MeetingError::new(
                "invalid-meeting-id",
                "the meeting id is not usable",
            ));
        }
        let is_active = {
            let state = app.state::<MeetingRecorderState>();
            let active = lock(&state.active);
            let found = active
                .as_ref()
                .is_some_and(|current| current.meeting_id == meeting_id);
            found
        };
        let mut stopped = None;
        if is_active {
            // Never delete under a helper that may still be writing.
            let receipt = stop_blocking(&app, Some(meeting_id.as_str()), StopMode::Discard)?;
            stopped = Some((receipt.uploads_sent, receipt.request_in_flight));
        }
        let app_data = app
            .path()
            .app_data_dir()
            .map_err(|_| MeetingError::new("audio-folder", "the app data folder is unknown"))?;
        let outcome =
            discard_meeting_dir(&meetings_root(&app_data), &meeting_id).map_err(|_| {
                MeetingError::new("audio-folder", "the meeting's audio was not deleted")
            })?;
        Ok(MeetingDiscardReceipt {
            meeting_id,
            segments_may_remain: segments_may_remain(stopped, outcome.existed),
            existed: outcome.existed,
            removed_files: outcome.removed_files,
            left: outcome.left,
        })
    })
    .await
}

#[tauri::command]
pub fn meeting_status(app: AppHandle) -> MeetingStatus {
    let state = app.state::<MeetingRecorderState>();
    let active = lock(&state.active);
    // Bound to a name so the inner guard is released before `active` is.
    let status = match active.as_ref() {
        Some(current) => lock(&current.status).clone(),
        None => MeetingStatus::idle(),
    };
    status
}

#[tauri::command]
pub fn meeting_is_recording(app: AppHandle) -> bool {
    is_recording(&app)
}

/// App quit: stop the meeting with the ordinary grace for the helper to finish its
/// files (about 22 s at the very worst; a second or two is expected). Called from
/// `RunEvent::Exit`, before the daemon is stopped.
pub fn stop_for_exit(app: &AppHandle) {
    let Some(state) = app.try_state::<MeetingRecorderState>() else {
        return;
    };
    let recording = lock(&state.active).is_some();
    if recording {
        eprintln!("[permagent-app] stopping the meeting recorder before exit");
        let _ = stop_blocking(app, None, StopMode::Quit);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meeting_pump::{PostOutcome, ReplySegment};
    use base64::Engine as _;

    #[test]
    fn capabilities_follow_the_helper_marker_and_the_os_version() {
        let ready = HelperProbe::Ready;
        assert_eq!(
            capabilities_for(true, Some((14, 4)), ready),
            MeetingCapabilities {
                recorder: true,
                system_audio: true,
                reason: None
            }
        );
        assert_eq!(capabilities_for(true, Some((26, 2)), ready).reason, None);
        // 13.0 to 14.3: the microphone records, the system-audio toggle is not offered.
        for version in [(13, 0), (13, 6), (14, 0), (14, 3)] {
            let answer = capabilities_for(true, Some(version), ready);
            assert!(answer.recorder, "{version:?}");
            assert!(!answer.system_audio, "{version:?}");
            assert_eq!(answer.reason, Some("system-audio-needs-macos-14.4"));
        }
        // Below the helper's own minimum there is no recorder at all.
        let old = capabilities_for(true, Some((12, 7)), ready);
        assert_eq!((old.recorder, old.system_audio), (false, false));
        assert_eq!(old.reason, Some("os-too-old"));
        // An unreadable version withholds only the toggle.
        let unknown = capabilities_for(true, None, ready);
        assert_eq!((unknown.recorder, unknown.system_audio), (true, false));
        assert_eq!(unknown.reason, Some("os-version-unknown"));

        // No v2 helper: nothing is offered, whatever the system.
        for (probe, reason) in [
            (HelperProbe::Missing, "helper-missing"),
            (HelperProbe::Unreadable, "helper-unreadable"),
            (HelperProbe::Outdated, "helper-outdated"),
        ] {
            let answer = capabilities_for(true, Some((26, 2)), probe);
            assert_eq!((answer.recorder, answer.system_audio), (false, false));
            assert_eq!(answer.reason, Some(reason));
        }
        let elsewhere = capabilities_for(false, None, ready);
        assert_eq!((elsewhere.recorder, elsewhere.system_audio), (false, false));
        assert_eq!(elsewhere.reason, Some("unsupported-platform"));
    }

    #[test]
    fn capabilities_serialise_as_the_webview_reads_them() {
        let full = serde_json::to_value(capabilities_for(true, Some((15, 0)), HelperProbe::Ready));
        assert_eq!(
            full.unwrap(),
            json!({ "recorder": true, "systemAudio": true })
        );
        let none = serde_json::to_value(capabilities_for(true, None, HelperProbe::Missing));
        assert_eq!(
            none.unwrap(),
            json!({ "recorder": false, "systemAudio": false, "reason": "helper-missing" })
        );
    }

    #[test]
    fn os_versions_are_read_from_the_product_version() {
        assert_eq!(parse_os_version("14.4.1"), Some((14, 4)));
        assert_eq!(parse_os_version("14.4"), Some((14, 4)));
        assert_eq!(parse_os_version("15"), Some((15, 0)));
        assert_eq!(parse_os_version(" 26.2\n"), Some((26, 2)));
        assert_eq!(parse_os_version(""), None);
        assert_eq!(parse_os_version("fourteen"), None);
        assert_eq!(parse_os_version("14.x"), None);
        assert!((14, 3) < (14, 4) && (13, 9) < (14, 4) && (14, 10) > (14, 4));
    }

    #[test]
    fn only_a_helper_with_the_v2_marker_is_accepted() {
        let dir = std::env::temp_dir().join(format!("permagent-probe-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let helper = dir.join("permagent-audiocap");
        assert_eq!(probe_helper(&helper), HelperProbe::Missing);
        // The v1 helper carries only its own two markers.
        std::fs::write(
            &helper,
            b"\0\0PERMAGENT_AUDIOCAP_SCOPED_SOURCE_V1\0PERMAGENT_AUDIOCAP_EXISTING_PERMISSION_V1\0",
        )
        .unwrap();
        assert_eq!(probe_helper(&helper), HelperProbe::Outdated);
        std::fs::write(
            &helper,
            b"\xcf\xfa\xed\xfe...PERMAGENT_AUDIOCAP_PROTOCOL_V2\0...",
        )
        .unwrap();
        assert_eq!(probe_helper(&helper), HelperProbe::Ready);
        // A truncated marker is not the marker.
        std::fs::write(&helper, b"PERMAGENT_AUDIOCAP_PROTOCOL_V").unwrap();
        assert_eq!(probe_helper(&helper), HelperProbe::Outdated);
        assert_eq!(probe_helper(&dir), HelperProbe::Unreadable);

        // The cached answer follows the file.
        let cache = Mutex::new(None);
        assert_eq!(probe_cached(&cache, None), HelperProbe::Missing);
        assert_eq!(probe_cached(&cache, Some(&helper)), HelperProbe::Outdated);
        std::fs::write(&helper, b"now PERMAGENT_AUDIOCAP_PROTOCOL_V2 is here").unwrap();
        assert_eq!(probe_cached(&cache, Some(&helper)), HelperProbe::Ready);
        std::fs::remove_file(&helper).unwrap();
        assert_eq!(probe_cached(&cache, Some(&helper)), HelperProbe::Missing);
        std::fs::remove_dir_all(dir).unwrap();
        assert!(!contains_marker(b"anything", b""));
    }

    fn always_writable(_dir: &Path) -> bool {
        true
    }

    #[cfg(unix)]
    fn never_writable(_dir: &Path) -> bool {
        false
    }

    fn test_config(dir: &Path, script: &str) -> MeetingConfig {
        MeetingConfig {
            meeting_id: "rec-1".into(),
            sides: Sides::Both,
            mic_device: None,
            include_bundle_id: None,
            own_bundle_id: "ai.permagent.desktop".into(),
            helper: PathBuf::from("/bin/sh"),
            launch_prefix: vec!["-c".into(), script.into(), "fake-audiocap".into()],
            dir: dir.to_path_buf(),
            settings: PumpSettings {
                meeting_id: "rec-1".into(),
                language: None,
                vocabulary: None,
            },
            can_write: always_writable,
        }
    }

    #[test]
    fn helper_arguments_follow_protocol_v2() {
        let mut config = test_config(Path::new("/data/meetings/rec-1"), "");
        assert_eq!(
            helper_args(&config, None, 0, 0, 4242),
            [
                "--out",
                "/data/meetings/rec-1",
                "--parent-pid",
                "4242",
                "--sides",
                "both",
                "--mic-device",
                "auto",
                "--exclude-bundle-id",
                "ai.permagent.desktop",
            ]
        );
        // A restart names its part and where on meeting time it begins.
        config.sides = Sides::Mic;
        config.include_bundle_id = Some("us.zoom.xos".into());
        let args = helper_args(&config, Some("BuiltInMicrophoneDevice"), 3, 61_500, 7);
        assert_eq!(
            args[4..],
            [
                "--sides",
                "mic",
                "--mic-device",
                "BuiltInMicrophoneDevice",
                "--exclude-bundle-id",
                "ai.permagent.desktop",
                "--include-bundle-id",
                "us.zoom.xos",
                "--part",
                "3",
                "--start-ms",
                "61500",
            ]
        );
        // No v1 flag survives.
        assert!(!args.iter().any(|arg| arg == "--chunk-seconds"));
        assert!(valid_mic_uid("AppleUSBAudioEngine:Vendor:Model:1234:1"));
        for uid in ["", " uid", "uid ", "--out", "a\nstop", "a\u{0}b"] {
            assert!(!valid_mic_uid(uid), "{uid:?}");
        }
        assert_eq!(normalise_mic(Some("auto".into())), Ok(None));
        assert_eq!(normalise_mic(None), Ok(None));
        assert!(normalise_mic(Some("a\nstop".into())).is_err());
    }

    #[test]
    fn start_options_are_checked_before_anything_is_started() {
        assert_eq!(
            normalise_language(Some(" EN ".into())),
            Ok(Some("en".into()))
        );
        assert_eq!(
            normalise_language(Some("auto".into())),
            Ok(Some("auto".into()))
        );
        assert_eq!(normalise_language(Some("".into())), Ok(None));
        assert!(normalise_language(Some("en\r\nX-Injected: 1".into())).is_err());
        assert_eq!(
            normalise_vocabulary(Some(json!({ "names": ["Ana Silva"] }))),
            Ok(Some(r#"{"names":["Ana Silva"]}"#.to_string()))
        );
        assert_eq!(normalise_vocabulary(Some(json!({}))), Ok(None));
        assert_eq!(normalise_vocabulary(None), Ok(None));
        assert!(normalise_vocabulary(Some(json!(["Ana"]))).is_err());
        let line_break = normalise_vocabulary(Some(json!({ "title": "a\r\nb" }))).unwrap();
        assert!(!line_break.unwrap().contains('\n'));
        let huge = "x".repeat(MAX_VOCABULARY_BYTES);
        assert!(normalise_vocabulary(Some(json!({ "title": huge }))).is_err());
        assert_eq!(Sides::parse("both"), Some(Sides::Both));
        assert_eq!(Sides::parse("Both"), None);
        assert!(Sides::System.has_system() && !Sides::Mic.has_system());
    }

    #[test]
    fn levels_reach_the_webview_at_most_ten_times_a_second() {
        // The helper's own pace: nothing is lost.
        let mut gate = LevelGate::default();
        assert!((1..=50_u64).all(|tick| gate.allow(tick * 100)));
        // A little uneven: an event that comes early may be the eleventh in its second.
        let mut gate = LevelGate::default();
        let mut now_ms = 0;
        let mut passed = 0;
        for step in [
            100, 97, 104, 99, 100, 102, 98, 100, 101, 99, 100, 103, 97, 100, 100,
        ] {
            now_ms += step;
            passed += usize::from(gate.allow(now_ms));
        }
        assert_eq!(passed, 14);
        // A helper that sent a hundred a second would still be ten a second here.
        let mut gate = LevelGate::default();
        let passed = (0..300_u64).filter(|tick| gate.allow(tick * 10)).count();
        assert_eq!(passed, 30);
        // And never more than ten inside any one second.
        let mut gate = LevelGate::default();
        let times: Vec<u64> = (0..5_000_u64).filter(|ms| gate.allow(*ms)).collect();
        for window in times.windows(11) {
            assert!(window[10] - window[0] >= 1_000, "{window:?}");
        }
    }

    #[test]
    fn lines_are_read_whole_whatever_their_bytes_or_length() {
        let mut input = Vec::new();
        input.extend_from_slice(b"first\n");
        input.extend_from_slice(b"\xff\xfe not utf-8\n");
        input.extend_from_slice(&[b'x'; 100]);
        input.extend_from_slice(b"\n\nlast without newline");
        // A tiny internal buffer, so every line spans several reads.
        let mut reader = BufReader::with_capacity(7, std::io::Cursor::new(input));
        let mut buffer = Vec::new();
        let mut next = |buffer: &mut Vec<u8>| read_capped_line(&mut reader, buffer, 40).unwrap();
        assert_eq!(next(&mut buffer), LineRead::Line);
        assert_eq!(buffer, b"first");
        assert_eq!(next(&mut buffer), LineRead::Line);
        assert_eq!(
            String::from_utf8_lossy(&buffer),
            "\u{fffd}\u{fffd} not utf-8"
        );
        assert_eq!(next(&mut buffer), LineRead::TooLong);
        assert_eq!(next(&mut buffer), LineRead::Line);
        assert!(buffer.is_empty());
        assert_eq!(next(&mut buffer), LineRead::Line);
        assert_eq!(buffer, b"last without newline");
        assert_eq!(next(&mut buffer), LineRead::Eof);
        assert_eq!(next(&mut buffer), LineRead::Eof);
    }

    #[cfg(unix)]
    fn fake_helper(script: &str) -> Child {
        // A deterministic fake helper: no audio device, no permission.
        Command::new("/bin/sh")
            .args(["-c", script])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn stop_sends_stop_and_takes_in_the_last_line_before_returning() {
        let stopped = r#"{"t":"stopped","durationMs":4321,"files":{"me":"me.m4a"},"#.to_string()
            + r#""captured":{"me":true,"them":false}}"#;
        let script = format!(
            "while read line; do if [ \"$line\" = stop ]; then printf '%s\\n' '{stopped}'; \
             exit 0; fi; done; exit 9"
        );
        let mut child = fake_helper(&script);
        let mut stdin = child.stdin.take();
        let (events_tx, events) = mpsc::channel();
        let reader = spawn_stdout_reader(child.stdout.take().unwrap(), 7, events_tx);

        let outcome = stop_helper(
            &mut child,
            stdin.as_mut(),
            Duration::from_secs(10),
            Duration::from_secs(2),
        );
        assert_eq!(
            outcome,
            StopOutcome {
                how: StopHow::Graceful,
                code: Some(0)
            }
        );
        assert_eq!(exit_label(outcome), "clean");
        reader.join().unwrap();
        match events.try_recv() {
            Ok(Event::Helper {
                generation: 7,
                line: ParsedLine::Message(HelperMessage::Stopped(line)),
            }) => {
                assert_eq!(line.duration_ms, 4_321);
                assert_eq!(line.files, vec![(Track::Me, "me.m4a".to_string())]);
                assert!(line.captured_me && !line.captured_them);
            }
            _ => panic!("the stopped line was not delivered before the reader finished"),
        }
        assert!(matches!(
            events.try_recv(),
            Ok(Event::StdoutClosed { generation: 7 })
        ));
    }

    #[cfg(unix)]
    #[test]
    fn a_helper_that_ignores_stop_is_terminated_and_one_that_ignores_that_is_killed() {
        // Reads `stop` and carries on: SIGTERM ends it.
        let mut child = fake_helper("while read line; do :; done; sleep 30");
        let mut stdin = child.stdin.take();
        let outcome = stop_helper(
            &mut child,
            stdin.as_mut(),
            Duration::from_millis(300),
            Duration::from_secs(5),
        );
        assert_eq!(outcome.how, StopHow::Terminated);
        assert_eq!(outcome.code, None, "ended by the signal");
        assert_eq!(exit_label(outcome), "terminated");
        assert!(child.try_wait().unwrap().is_some());

        // Ignores SIGTERM as well: killed, and reaped.
        let mut child = fake_helper("trap '' TERM; while read line; do :; done; sleep 30");
        let mut stdin = child.stdin.take();
        let outcome = stop_helper(
            &mut child,
            stdin.as_mut(),
            Duration::from_millis(300),
            Duration::from_millis(300),
        );
        assert_eq!(outcome.how, StopHow::Killed);
        assert_eq!(exit_label(outcome), "terminated");
        assert!(child.try_wait().unwrap().is_some());
    }

    #[cfg(unix)]
    #[test]
    fn a_helper_that_already_exited_is_not_signalled_and_keeps_its_exit_code() {
        let mut child = fake_helper("exit 4");
        assert_eq!(child.wait().unwrap().code(), Some(4));
        let outcome = stop_helper(&mut child, None, Duration::ZERO, Duration::ZERO);
        assert_eq!(
            outcome,
            StopOutcome {
                how: StopHow::AlreadyExited,
                code: Some(4)
            }
        );
        assert_eq!(exit_label(outcome), "unfinished-file");
    }

    /// Records what would go to the webview.
    #[derive(Default)]
    struct RecordingSink(Mutex<Vec<(&'static str, Value)>>);

    impl MeetingSink for RecordingSink {
        fn emit(&self, event: &'static str, payload: Value) {
            lock(&self.0).push((event, payload));
        }
    }

    impl RecordingSink {
        fn all(&self, event: &str) -> Vec<Value> {
            lock(&self.0)
                .iter()
                .filter(|(name, _)| *name == event)
                .map(|(_, payload)| payload.clone())
                .collect()
        }

        fn states(&self) -> Vec<String> {
            self.all(EVENT_STATE)
                .iter()
                .map(|payload| payload["state"].as_str().unwrap_or_default().to_string())
                .collect()
        }
    }

    /// A daemon that is never asked: these tests cut no chunks.
    struct NoDaemon;

    impl ChunkPoster for NoDaemon {
        fn post(&self, _upload: &ChunkUpload, _settings: &PumpSettings) -> PostOutcome {
            PostOutcome::NotSetUp
        }
    }

    #[cfg(unix)]
    fn test_meeting_dir() -> (PathBuf, PathBuf) {
        let base =
            std::env::temp_dir().join(format!("permagent-recorder-test-{}", uuid::Uuid::new_v4()));
        let dir = create_meeting_dir(&meetings_root(&base), "rec-1").unwrap();
        (base, dir)
    }

    #[cfg(unix)]
    fn stop_meeting(launched: &Launched) -> MeetingStopReceipt {
        let (reply, receipt) = mpsc::channel();
        launched
            .control
            .send(Event::Control(Control::Stop {
                mode: StopMode::Normal,
                reply,
            }))
            .ok()
            .unwrap();
        receipt.recv_timeout(Duration::from_secs(60)).unwrap()
    }

    #[cfg(unix)]
    const FAKE_READY: &str =
        r#"{"t":"ready","sampleRate":16000,"tracks":["me","them"],"hostTimeNs":5,"wallClockMs":7}"#;

    #[cfg(unix)]
    #[test]
    fn a_meeting_runs_from_ready_to_a_receipt_against_a_fake_helper() {
        let (base, dir) = test_meeting_dir();
        let script = format!(
            "printf '%s\\n' '{FAKE_READY}'\n\
             printf '%s\\n' '{{\"t\":\"warn\",\"code\":\"no-system-audio\",\
             \"detail\":\"silent-so-far\"}}'\n\
             printf '%s\\n' 'this is not json'\n\
             printf '%s\\n' '{{\"t\":\"from-the-future\",\"x\":1}}'\n\
             while read line; do if [ \"$line\" = stop ]; then\n\
             printf '%s\\n' '{{\"t\":\"stopped\",\"durationMs\":900000,\
             \"files\":{{\"me\":\"me.m4a\"}},\"captured\":{{\"me\":true,\"them\":false}}}}'\n\
             exit 0; fi; done; exit 9"
        );
        let sink = Arc::new(RecordingSink::default());
        let launched = launch(
            test_config(&dir, &script),
            0,
            sink.clone(),
            Arc::new(NoDaemon),
        );
        assert_eq!(
            launched.started.recv_timeout(Duration::from_secs(30)),
            Ok(Ok(()))
        );
        let recording = launched.recording.clone();
        assert!(recording.load(Ordering::SeqCst), "the own-sound flag is up");
        assert_eq!(lock(&launched.status).state, "recording");

        let receipt = stop_meeting(&launched);
        assert_eq!(receipt.meeting_id, "rec-1");
        assert_eq!(receipt.state, "stopped");
        assert_eq!(receipt.reason, None);
        assert_eq!(receipt.duration_ms, 900_000);
        assert_eq!(
            receipt.captured,
            Captured {
                me: true,
                them: false
            }
        );
        assert_eq!(
            receipt.files,
            vec![ReceiptFile {
                part: 0,
                track: "me".into(),
                file: "me.m4a".into(),
                start_ms: 0,
                finished: true
            }]
        );
        assert_eq!(receipt.parts.len(), 1);
        assert_eq!(receipt.parts[0].exit.as_deref(), Some("clean"));
        assert_eq!(receipt.parts[0].end_ms, Some(900_000));
        assert_eq!(receipt.malformed_lines, 1);
        assert_eq!(receipt.backfill, 0);
        assert_eq!(receipt.warnings.len(), 1);
        assert_eq!(receipt.warnings[0].code, "no-system-audio");
        assert_eq!(receipt.warnings[0].detail.as_deref(), Some("silent-so-far"));

        assert!(
            !recording.load(Ordering::SeqCst),
            "the own-sound flag is down"
        );
        assert_eq!(
            sink.states(),
            ["starting", "recording", "stopping", "stopped"]
        );
        // The helper's silence line reached the webview as the soft hint, never as a
        // permission verdict, and the far side was never claimed.
        let warnings = sink.all(EVENT_WARNING);
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0]["code"], "far-side-quiet");
        assert_eq!(warnings[0]["meetingId"], "rec-1");
        assert!(warnings[0].get("cleared").is_none());
        assert!(sink.all(EVENT_SYSTEM_AUDIO_READY).is_empty());

        // The manifest beside the audio says the same.
        let manifest = crate::meeting_store::read_manifest(&dir).unwrap();
        assert_eq!(manifest.state, "stopped");
        assert_eq!(manifest.started_wall_clock_ms, Some(7));
        assert_eq!(manifest.started_host_time_ns, Some(5));
        assert_eq!(manifest.duration_ms, Some(900_000));
        assert_eq!(manifest.parts[0].captured, Some(receipt.captured));
        std::fs::remove_dir_all(base).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_crashed_helper_is_started_again_as_the_next_part() {
        let (base, dir) = test_meeting_dir();
        // The first run says ready and dies; a run started with `--part 1` behaves.
        let script = format!(
            "printf '%s\\n' '{FAKE_READY}'\n\
             case \" $* \" in *' --part 1 '*) ;; *) exit 7;; esac\n\
             while read line; do if [ \"$line\" = stop ]; then\n\
             printf '%s\\n' '{{\"t\":\"stopped\",\"durationMs\":900000,\"files\":{{}},\
             \"captured\":{{\"me\":false,\"them\":false}}}}'\n\
             exit 0; fi; done; exit 9"
        );
        let sink = Arc::new(RecordingSink::default());
        let launched = launch(
            test_config(&dir, &script),
            0,
            sink.clone(),
            Arc::new(NoDaemon),
        );
        assert_eq!(
            launched.started.recv_timeout(Duration::from_secs(30)),
            Ok(Ok(()))
        );
        // Wait for the second part to be ready: the restart warning is taken back.
        let deadline = Instant::now() + Duration::from_secs(30);
        let restarted = || {
            sink.all(EVENT_WARNING).iter().any(|warning| {
                warning["code"] == "recorder-restarting" && warning["cleared"] == true
            })
        };
        while !restarted() {
            assert!(
                Instant::now() < deadline,
                "the helper was not started again"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(lock(&launched.status).part, 1);

        let receipt = stop_meeting(&launched);
        assert_eq!(receipt.state, "stopped");
        assert_eq!(receipt.parts.len(), 2);
        assert_eq!(receipt.parts[0].n, 0);
        assert_eq!(receipt.parts[0].exit.as_deref(), Some("crash"));
        assert_eq!(receipt.parts[1].n, 1);
        assert_eq!(receipt.parts[1].exit.as_deref(), Some("clean"));
        // The new part begins where the old one's audio ended, or later.
        assert!(receipt.parts[1].start_ms >= receipt.parts[0].end_ms.unwrap());
        // The new part counts from its own `ready`. The shell adds the time between
        // choosing `--start-ms` and that `ready` to everything the part reports, so
        // its lines are not early.
        let manifest = crate::meeting_store::read_manifest(&dir).unwrap();
        assert_eq!(manifest.parts[0].ready_delay_ms, Some(0));
        let delay = manifest.parts[1].ready_delay_ms.expect("part 1 got ready");
        assert_eq!(
            receipt.parts[1].start_ms,
            manifest.parts[1].start_ms + delay
        );
        assert_eq!(receipt.duration_ms, 900_000 + delay);
        // A recovered crash never changed the state the webview shows.
        assert_eq!(
            sink.states(),
            ["starting", "recording", "stopping", "stopped"]
        );
        let codes: Vec<(String, bool)> = sink
            .all(EVENT_WARNING)
            .iter()
            .map(|warning| {
                (
                    warning["code"].as_str().unwrap_or_default().to_string(),
                    warning["cleared"] == true,
                )
            })
            .collect();
        assert_eq!(
            codes,
            [
                ("recorder-restarting".to_string(), false),
                ("recorder-restarting".to_string(), true)
            ]
        );
        std::fs::remove_dir_all(base).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_helper_that_refuses_fails_the_start_with_its_reason() {
        let (base, dir) = test_meeting_dir();
        // Below macOS 14.4 the real helper answers a system side like this.
        let script = "echo 'ERROR unsupported-os system audio needs macOS 14.4' >&2; exit 3";
        let sink = Arc::new(RecordingSink::default());
        let launched = launch(
            test_config(&dir, script),
            0,
            sink.clone(),
            Arc::new(NoDaemon),
        );
        let started = launched
            .started
            .recv_timeout(Duration::from_secs(30))
            .unwrap();
        assert_eq!(started.unwrap_err().code, "unsupported-os");
        assert!(!launched.recording.load(Ordering::SeqCst));
        assert_eq!(lock(&launched.status).state, "failed");

        let receipt = stop_meeting(&launched);
        assert_eq!(receipt.state, "failed");
        assert_eq!(receipt.reason.as_deref(), Some("unsupported-os"));
        assert_eq!(receipt.parts.len(), 1, "a refusal is not retried");
        assert_eq!(receipt.parts[0].exit.as_deref(), Some("refused"));
        assert_eq!(sink.states(), ["starting", "failed", "stopping", "stopped"]);
        let states = sink.all(EVENT_STATE);
        assert_eq!(states[1]["reason"], "unsupported-os");
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn a_restarted_parts_times_are_moved_by_the_wait_for_its_ready() {
        // Part 0 defines meeting time.
        assert_eq!(part_shift_ms(0, 0, None), 0);
        assert_eq!(part_shift_ms(0, 0, Some(350)), 0);
        // Part 1 was given --start-ms 61000; its `ready` came when the shell's meeting
        // clock read 61420: everything it reports is 420 ms later than it says.
        assert_eq!(part_shift_ms(1, 61_000, Some(61_420)), 420);
        // Never earlier than the helper says, and nothing to add without a clock.
        assert_eq!(part_shift_ms(1, 61_000, Some(60_900)), 0);
        assert_eq!(part_shift_ms(2, 61_000, None), 0);
    }

    #[test]
    fn a_warning_carries_only_what_applies_and_information_is_marked() {
        assert_eq!(
            warning_payload("rec-1", "mic-gone", WarningNote::default()),
            json!({ "meetingId": "rec-1", "code": "mic-gone" })
        );
        let cleared = WarningNote {
            track: Some(Track::Them),
            cleared: true,
            ..WarningNote::default()
        };
        assert_eq!(
            warning_payload("rec-1", "far-side-quiet", cleared),
            json!({
                "meetingId": "rec-1", "code": "far-side-quiet", "track": "them",
                "cleared": true
            })
        );
        let sleep = WarningNote {
            detail: Some("sleep"),
            ms: Some(9_000),
            duration_ms: Some(120_000),
            ..WarningNote::default()
        };
        assert_eq!(
            warning_payload("rec-1", "gap", sleep),
            json!({
                "meetingId": "rec-1", "code": "gap", "detail": "sleep", "ms": 9_000,
                "durationMs": 120_000
            })
        );
        // Not a fault to show: the webview is told so in the payload itself.
        let info = WarningNote {
            info: true,
            ..WarningNote::default()
        };
        assert_eq!(
            warning_payload("rec-1", "segments-not-stored", info),
            json!({ "meetingId": "rec-1", "code": "segments-not-stored", "info": true })
        );
    }

    #[test]
    fn the_caller_is_told_when_the_daemon_may_still_hold_lines() {
        // The active meeting was stopped for the discard: the shell knows.
        assert!(!segments_may_remain(Some((false, false)), true));
        assert!(segments_may_remain(Some((true, false)), true));
        assert!(segments_may_remain(Some((false, true)), true));
        // Not the active meeting: a recording that existed is assumed to have lines.
        assert!(segments_may_remain(None, true));
        assert!(!segments_may_remain(None, false));
        let receipt = MeetingDiscardReceipt {
            meeting_id: "rec-1".into(),
            existed: true,
            removed_files: 3,
            left: Vec::new(),
            segments_may_remain: true,
        };
        assert_eq!(
            serde_json::to_value(receipt).unwrap(),
            json!({
                "meetingId": "rec-1", "existed": true, "removedFiles": 3, "left": [],
                "segmentsMayRemain": true
            })
        );
    }

    #[test]
    fn quitting_waits_no_longer_than_an_ordinary_stop() {
        assert_eq!(StopMode::Quit.grace(), StopMode::Normal.grace());
        assert_eq!(StopMode::Quit.grace(), Duration::from_secs(10));
        // stop, SIGTERM, and the margin a command allows the supervisor: no transcription
        // is waited for when the app is going.
        assert_eq!(StopMode::Quit.patience(), Duration::from_secs(22));
        assert_eq!(StopMode::Normal.patience(), Duration::from_secs(42));
        // A discard waits for a request already on its way, and for nothing else.
        assert_eq!(StopMode::Discard.request_wait(), Duration::from_secs(15));
        assert_eq!(StopMode::Normal.request_wait(), Duration::ZERO);
        assert_eq!(StopMode::Discard.patience(), Duration::from_secs(28));
    }

    /// Ready, then nothing until `stop`.
    #[cfg(unix)]
    fn waiting_helper_script() -> String {
        format!(
            "printf '%s\\n' '{FAKE_READY}'\n\
             while read line; do if [ \"$line\" = stop ]; then\n\
             printf '%s\\n' '{{\"t\":\"stopped\",\"durationMs\":900000,\"files\":{{}},\
             \"captured\":{{\"me\":false,\"them\":false}}}}'\n\
             exit 0; fi; done; exit 9"
        )
    }

    /// Part 0 reports a failed file and exits 4 when stopped at 600 s; any later part is
    /// healthy and stops at 900 s.
    #[cfg(unix)]
    fn failing_file_helper_script() -> String {
        format!(
            "printf '%s\\n' '{FAKE_READY}'\n\
             code=0; end=900000\n\
             case \" $* \" in *' --part '*) ;; *) code=4; end=600000\n\
             printf '%s\\n' '{{\"t\":\"warn\",\"code\":\"file-failed\",\"track\":\"me\",\
             \"ms\":1000}}';;\n\
             esac\n\
             while read line; do if [ \"$line\" = stop ]; then\n\
             printf '{{\"t\":\"stopped\",\"durationMs\":%s,\"files\":{{}},\
             \"captured\":{{\"me\":true,\"them\":false}}}}\\n' \"$end\"\n\
             exit $code; fi; done; exit 9"
        )
    }

    /// Ready, half a second of a steady tone on "me", then nothing until `stop`.
    #[cfg(unix)]
    fn speaking_helper_script() -> String {
        let mut bytes = Vec::with_capacity(1_600 * 4);
        for index in 0..1_600 {
            let sample: f32 = if index % 2 == 0 { 0.05 } else { -0.05 };
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
        format!(
            "printf '%s\\n' '{FAKE_READY}'\n\
             for ms in 0 100 200 300 400; do\n\
             printf '{{\"t\":\"pcm\",\"track\":\"me\",\"ms\":%s,\"n\":1600,\"b64\":\"%s\"}}\\n' \
             \"$ms\" '{b64}'\n\
             done\n\
             while read line; do if [ \"$line\" = stop ]; then\n\
             printf '%s\\n' '{{\"t\":\"stopped\",\"durationMs\":900000,\"files\":{{}},\
             \"captured\":{{\"me\":true,\"them\":false}}}}'\n\
             exit 0; fi; done; exit 9"
        )
    }

    #[cfg(unix)]
    fn wait_for_warning(sink: &RecordingSink, code: &str, cleared: bool) {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let seen = sink
                .all(EVENT_WARNING)
                .iter()
                .any(|warning| warning["code"] == code && (warning["cleared"] == true) == cleared);
            if seen {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "no {code} warning (cleared: {cleared})"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[cfg(unix)]
    fn wait_for_state(status: &Mutex<MeetingStatus>, state: &str) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while lock(status).state != state {
            assert!(
                Instant::now() < deadline,
                "the meeting never became {state}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[cfg(unix)]
    fn warning_codes(sink: &RecordingSink) -> Vec<(String, bool)> {
        sink.all(EVENT_WARNING)
            .iter()
            .map(|warning| {
                (
                    warning["code"].as_str().unwrap_or_default().to_string(),
                    warning["cleared"] == true,
                )
            })
            .collect()
    }

    #[cfg(unix)]
    #[test]
    fn a_meeting_started_over_an_uncollected_failed_one_is_recording_throughout() {
        let state = MeetingRecorderState::new();
        assert!(!recording_now(&state));
        // The first meeting fails at once, and nobody collects it.
        let (failed_base, failed_dir) = test_meeting_dir();
        let failed = launch(
            test_config(&failed_dir, "exit 3"),
            0,
            Arc::new(RecordingSink::default()),
            Arc::new(NoDaemon),
        );
        let started = failed
            .started
            .recv_timeout(Duration::from_secs(30))
            .unwrap();
        assert_eq!(started.unwrap_err().code, "unsupported-os");
        *lock(&state.active) = Some(ActiveMeeting::of("rec-1", &failed));
        assert!(!recording_now(&state));

        // `meeting_start` replaces it: the old one is told to finish, the new one starts.
        let (base, dir) = test_meeting_dir();
        let next = {
            let mut active = lock(&state.active);
            release_finished(&mut active).unwrap();
            let next = launch(
                test_config(&dir, &waiting_helper_script()),
                0,
                Arc::new(RecordingSink::default()),
                Arc::new(NoDaemon),
            );
            *active = Some(ActiveMeeting::of("rec-1", &next));
            next
        };
        assert_eq!(
            next.started.recv_timeout(Duration::from_secs(30)),
            Ok(Ok(()))
        );
        // The failed meeting finishes its stop after the new one has started. With one
        // flag for both, this is the moment the new meeting stopped counting as recording.
        wait_for_state(&failed.status, "stopped");
        assert!(!failed.recording.load(Ordering::SeqCst));
        assert!(next.recording.load(Ordering::SeqCst));
        assert!(
            recording_now(&state),
            "the own-sound rule holds for the new meeting"
        );
        assert!(lock(&next.status).recording);

        // A live meeting is not replaced.
        let refused = release_finished(&mut lock(&state.active));
        assert_eq!(refused.unwrap_err().code, "already-recording");
        assert!(recording_now(&state));

        let receipt = stop_active(&state, None, StopMode::Normal, Duration::from_secs(60)).unwrap();
        assert_eq!(receipt.state, "stopped");
        assert!(!recording_now(&state));
        assert!(lock(&state.active).is_none());
        std::fs::remove_dir_all(failed_base).unwrap();
        std::fs::remove_dir_all(base).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_receipt_nobody_waited_for_is_kept_for_the_next_stop() {
        let state = MeetingRecorderState::new();
        let (base, dir) = test_meeting_dir();
        let launched = launch(
            test_config(&dir, &waiting_helper_script()),
            0,
            Arc::new(RecordingSink::default()),
            Arc::new(NoDaemon),
        );
        assert_eq!(
            launched.started.recv_timeout(Duration::from_secs(30)),
            Ok(Ok(()))
        );
        *lock(&state.active) = Some(ActiveMeeting::of("rec-1", &launched));

        // A caller with no patience at all: the stop is under way, the answer is not in.
        let first = stop_active(&state, None, StopMode::Normal, Duration::ZERO);
        assert_eq!(first.unwrap_err().code, "stop-timeout");
        // The recorder finishes on its own. The meeting is still listed, as stopped.
        wait_for_state(&launched.status, "stopped");
        assert!(lock(&state.active).is_some());
        assert!(!recording_now(&state));

        // The next stop gets the kept receipt, at once and whole.
        let receipt = stop_active(&state, Some("rec-1"), StopMode::Normal, Duration::ZERO).unwrap();
        assert_eq!(receipt.meeting_id, "rec-1");
        assert_eq!(receipt.state, "stopped");
        assert_eq!(receipt.duration_ms, 900_000);
        assert_eq!(receipt.parts.len(), 1);
        assert_eq!(receipt.parts[0].exit.as_deref(), Some("clean"));
        // It is handed over once, and the meeting is then gone from the slot.
        assert!(lock(&state.active).is_none());
        assert!(lock(&launched.kept_receipt).is_none());
        let again = stop_active(&state, None, StopMode::Normal, Duration::ZERO);
        assert_eq!(again.unwrap_err().code, "not-active");
        std::fs::remove_dir_all(base).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_file_on_a_full_disk_keeps_the_helper_and_the_transcript_going() {
        let (base, dir) = test_meeting_dir();
        let mut config = test_config(&dir, &failing_file_helper_script());
        config.can_write = never_writable;
        let sink = Arc::new(RecordingSink::default());
        let launched = launch(config, 0, sink.clone(), Arc::new(NoDaemon));
        assert_eq!(
            launched.started.recv_timeout(Duration::from_secs(30)),
            Ok(Ok(()))
        );
        wait_for_warning(&sink, "audio-not-saved", false);
        // The helper that was streaming audio is still the one running, and recording.
        assert_eq!(lock(&launched.status).part, 0);
        assert_eq!(lock(&launched.status).state, "recording");
        assert!(launched.recording.load(Ordering::SeqCst));

        let receipt = stop_meeting(&launched);
        assert_eq!(receipt.state, "stopped");
        assert_eq!(receipt.reason, None);
        assert_eq!(receipt.parts.len(), 1, "no new part was started");
        assert_eq!(receipt.parts[0].exit.as_deref(), Some("unfinished-file"));
        assert_eq!(
            warning_codes(&sink),
            [
                ("file-failed".to_string(), false),
                ("audio-not-saved".to_string(), false)
            ]
        );
        assert_eq!(
            sink.states(),
            ["starting", "recording", "stopping", "stopped"]
        );
        std::fs::remove_dir_all(base).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_file_with_room_on_the_disk_carries_on_in_a_new_part() {
        let (base, dir) = test_meeting_dir();
        let sink = Arc::new(RecordingSink::default());
        let launched = launch(
            test_config(&dir, &failing_file_helper_script()),
            0,
            sink.clone(),
            Arc::new(NoDaemon),
        );
        assert_eq!(
            launched.started.recv_timeout(Duration::from_secs(30)),
            Ok(Ok(()))
        );
        wait_for_warning(&sink, "recorder-restarting", true);
        assert_eq!(lock(&launched.status).part, 1);

        let receipt = stop_meeting(&launched);
        assert_eq!(receipt.state, "stopped");
        assert_eq!(receipt.parts.len(), 2);
        // The first helper was stopped cleanly; it said where its audio ended.
        assert_eq!(receipt.parts[0].exit.as_deref(), Some("unfinished-file"));
        assert_eq!(receipt.parts[0].end_ms, Some(600_000));
        // The new part begins exactly there.
        assert_eq!(receipt.parts[1].n, 1);
        assert_eq!(receipt.parts[1].start_ms, 600_000);
        assert_eq!(receipt.parts[1].exit.as_deref(), Some("clean"));
        assert_eq!(receipt.duration_ms, 900_000);
        assert_eq!(
            warning_codes(&sink),
            [
                ("file-failed".to_string(), false),
                ("recorder-restarting".to_string(), false),
                ("recorder-restarting".to_string(), true)
            ]
        );
        std::fs::remove_dir_all(base).unwrap();
    }

    /// Holds every request until it is released, then answers "not set up".
    struct HeldDaemon {
        entered: Mutex<Sender<()>>,
        release: Mutex<Receiver<()>>,
    }

    impl ChunkPoster for HeldDaemon {
        fn post(&self, _upload: &ChunkUpload, _settings: &PumpSettings) -> PostOutcome {
            let _ = lock(&self.entered).send(());
            let _ = lock(&self.release).recv();
            PostOutcome::NotSetUp
        }
    }

    #[cfg(unix)]
    #[test]
    fn discarding_waits_for_a_request_that_is_already_on_its_way() {
        let (base, dir) = test_meeting_dir();
        let (entered_tx, entered) = mpsc::channel();
        let (release, release_rx) = mpsc::channel();
        let daemon = Arc::new(HeldDaemon {
            entered: Mutex::new(entered_tx),
            release: Mutex::new(release_rx),
        });
        let launched = launch(
            test_config(&dir, &speaking_helper_script()),
            0,
            Arc::new(RecordingSink::default()),
            daemon,
        );
        assert_eq!(
            launched.started.recv_timeout(Duration::from_secs(30)),
            Ok(Ok(()))
        );
        // Half a second of speech, then nothing: the chunk is cut and sent.
        entered
            .recv_timeout(Duration::from_secs(30))
            .expect("a chunk was sent for transcription");

        let (reply, receipt) = mpsc::channel();
        launched
            .control
            .send(Event::Control(Control::Stop {
                mode: StopMode::Discard,
                reply,
            }))
            .ok()
            .unwrap();
        // The helper stops at once, but the receipt (and so the deletion) waits for
        // the request: its answer must not store lines for a meeting already deleted.
        assert!(receipt.recv_timeout(Duration::from_millis(1_500)).is_err());
        release.send(()).unwrap();
        let receipt = receipt.recv_timeout(Duration::from_secs(60)).unwrap();
        assert!(
            receipt.uploads_sent,
            "a clip of this meeting went to the daemon"
        );
        assert!(!receipt.request_in_flight);
        assert!(segments_may_remain(
            Some((receipt.uploads_sent, receipt.request_in_flight)),
            true
        ));
        std::fs::remove_dir_all(base).unwrap();
    }

    /// Transcribes every clip as one line and says the daemon did not store it.
    struct UnstoringDaemon;

    impl ChunkPoster for UnstoringDaemon {
        fn post(&self, upload: &ChunkUpload, _settings: &PumpSettings) -> PostOutcome {
            PostOutcome::Transcribed(TranscribeReply {
                text: "hello".into(),
                engine: Some("whisper_cpp".into()),
                segments: vec![ReplySegment {
                    start_ms: upload.offset_ms + 100,
                    end_ms: upload.offset_ms + 400,
                    text: "hello".into(),
                }],
                segments_stored: Some(false),
                ..TranscribeReply::default()
            })
        }
    }

    #[cfg(unix)]
    #[test]
    fn speech_becomes_a_segment_and_the_unstored_notice_is_marked_as_information() {
        let (base, dir) = test_meeting_dir();
        let sink = Arc::new(RecordingSink::default());
        let launched = launch(
            test_config(&dir, &speaking_helper_script()),
            0,
            sink.clone(),
            Arc::new(UnstoringDaemon),
        );
        assert_eq!(
            launched.started.recv_timeout(Duration::from_secs(30)),
            Ok(Ok(()))
        );
        let deadline = Instant::now() + Duration::from_secs(30);
        while sink.all(EVENT_SEGMENT).is_empty() {
            assert!(
                Instant::now() < deadline,
                "the speech was never transcribed"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        let receipt = stop_meeting(&launched);
        // The chunk began at meeting time 0; its line is where the daemon put it.
        assert_eq!(
            sink.all(EVENT_SEGMENT),
            vec![json!({
                "meetingId": "rec-1", "track": "me", "startMs": 100, "endMs": 400,
                "text": "hello", "engine": "whisper_cpp"
            })]
        );
        assert_eq!(receipt.backfill, 0);
        assert!(receipt.uploads_sent);
        assert!(receipt.captured.me, "the shell heard the microphone itself");
        // Until the segment store exists every meeting gets this once: marked as
        // information, so the webview does not show a fault.
        assert_eq!(
            sink.all(EVENT_WARNING),
            vec![json!({ "meetingId": "rec-1", "code": "segments-not-stored", "info": true })]
        );
        // Every line came before the meeting was announced as stopped.
        let names: Vec<&'static str> = lock(&sink.0).iter().map(|(name, _)| *name).collect();
        let segment_at = names
            .iter()
            .position(|name| *name == EVENT_SEGMENT)
            .unwrap();
        let stopped_at = names.iter().rposition(|name| *name == EVENT_STATE).unwrap();
        assert!(segment_at < stopped_at);
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn a_lane_hands_out_one_chunk_at_a_time_and_gives_back_what_it_could_not_send() {
        let chunk = |offset_ms: u64| Chunk {
            track: Track::Them,
            offset_ms,
            samples: vec![0.0; 1_600 * 10],
            clear_ms: 500,
        };
        let lane = Lane::new(Track::Them);
        assert!(matches!(lane.push(chunk(0)), Pushed::Queued(dropped) if dropped.is_empty()));
        assert!(matches!(lane.push(chunk(1_000)), Pushed::Queued(_)));
        assert!(matches!(lane.push(chunk(2_000)), Pushed::Queued(_)));
        assert_eq!(lane.next().map(|chunk| chunk.offset_ms), Some(0));
        // Reported while the lane is live.
        let mut reported = false;
        assert!(lane.finish(|| reported = true));
        assert!(reported);
        assert_eq!(lane.next().map(|chunk| chunk.offset_ms), Some(1_000));

        // The meeting stops with one chunk in flight and one waiting.
        let (waiting, in_flight) = lane.abandon();
        assert_eq!(waiting.len(), 1);
        assert_eq!(waiting[0].offset_ms, 2_000);
        let in_flight = in_flight.expect("the chunk being sent");
        assert_eq!((in_flight.offset_ms, in_flight.duration_ms), (1_000, 1_000));
        // Nothing is reported or handed out afterwards, and a retry wait ends at once.
        assert!(!lane.finish(|| panic!("reported after the meeting stopped")));
        assert!(lane.next().is_none());
        assert!(!lane.sleep(60_000));
        assert!(matches!(lane.push(chunk(3_000)), Pushed::Closed(_)));

        // A closed lane lets its pump finish what is queued.
        let lane = Lane::new(Track::Me);
        assert!(matches!(lane.push(chunk(0)), Pushed::Queued(_)));
        lane.close();
        assert_eq!(lane.next().map(|chunk| chunk.offset_ms), Some(0));
        assert!(lane.finish(|| {}));
        assert!(lane.next().is_none());
        assert!(lane.sleep(1));
    }

    #[test]
    fn segments_reach_the_webview_on_meeting_time_and_empty_lines_do_not() {
        let sink = RecordingSink::default();
        let chunk = Chunk {
            track: Track::Them,
            offset_ms: 61_500,
            samples: vec![0.0; 1_600 * 20],
            clear_ms: 900,
        };
        let reply: TranscribeReply = serde_json::from_value(json!({
            "text": "hello there. general kenobi.",
            "engine": "whisper_cpp",
            "segments": [
                { "startMs": 61_600, "endMs": 62_300, "text": " hello there." },
                { "startMs": 62_300, "endMs": 62_400, "text": "   " },
                { "startMs": 62_500, "endMs": 63_400, "text": "general kenobi." }
            ]
        }))
        .unwrap();
        emit_segments(&sink, "rec-1", Track::Them, &chunk, &reply);
        assert_eq!(
            sink.all(EVENT_SEGMENT),
            vec![
                json!({
                    "meetingId": "rec-1", "track": "them", "startMs": 61_600, "endMs": 62_300,
                    "text": "hello there.", "engine": "whisper_cpp"
                }),
                json!({
                    "meetingId": "rec-1", "track": "them", "startMs": 62_500, "endMs": 63_400,
                    "text": "general kenobi.", "engine": "whisper_cpp"
                }),
            ]
        );

        // A daemon without segments: one line covering the chunk.
        let sink = RecordingSink::default();
        let old: TranscribeReply = serde_json::from_value(json!({ "text": "hi" })).unwrap();
        emit_segments(&sink, "rec-1", Track::Me, &chunk, &old);
        assert_eq!(
            sink.all(EVENT_SEGMENT),
            vec![json!({
                "meetingId": "rec-1", "track": "me", "startMs": 61_500, "endMs": 63_500,
                "text": "hi", "engine": "unknown"
            })]
        );
        // Silence transcribes to nothing, and nothing is sent.
        let sink = RecordingSink::default();
        emit_segments(
            &sink,
            "rec-1",
            Track::Me,
            &chunk,
            &TranscribeReply::default(),
        );
        assert!(sink.all(EVENT_SEGMENT).is_empty());
    }
}
