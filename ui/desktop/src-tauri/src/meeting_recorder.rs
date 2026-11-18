//! The meeting recorder, shell side (Node 0b "Shell", work-order node C2a).
//!
//! The shell owns the native helper `permagent-audiocap` (protocol v2, see the header of
//! `audiocap/main.swift`), cuts each side into speech chunks (`meeting_chunker.rs`), sends
//! them to the daemon for transcription (`meeting_pump.rs`), keeps a manifest beside the
//! retained audio (`meeting_store.rs`) and tells the webview what is happening. The
//! webview captures no audio and never sees audio: it sends commands and listens.
//!
//! One meeting at a time. A recording belongs to the app, not to a window: it carries on
//! if the webview reloads (ask `meeting_status` on mount), and stops when the app quits.
//! A recording that ended on its own (`meeting_state: failed`) stays the active meeting
//! until `meeting_stop` collects its receipt, `meeting_discard` deletes it, or the next
//! `meeting_start` replaces it. An id is recorded once: `meeting_start` with an id whose
//! folder already holds a recording rejects with `meeting-exists` (continuing a meeting
//! after an app crash is not implemented here).
//!
//! NOT IN THIS NODE: listing microphones (nothing in the shell or the helper lists
//! Core Audio input UIDs yet, so `micDevice` and `meeting_set_mic` need a UID from
//! elsewhere), transcribing the backfill list, the audio retention setting, wiring the
//! sound players to `meeting_is_recording`, and hiding far-side lines that overlap the
//! app's own playback.
//!
//! COMMANDS (argument names as the webview sends them)
//!   meeting_capabilities {} -> { recorder, systemAudio, reason? }
//!       recorder: a protocol-v2 helper is present and this is macOS 13 or newer.
//!       systemAudio: recorder, and macOS 14.4 or newer. `reason` when either is false:
//!       unsupported-platform | helper-missing | helper-unreadable | helper-outdated |
//!       os-too-old | os-version-unknown | system-audio-needs-macos-14.4.
//!       Replaces the old "does the file exist" check. Never spawns the helper.
//!   meeting_start { meetingId, sides, micDevice?, includeBundleId?, language?, vocabulary? }
//!       -> { meetingId, state, sides, audioDir }
//!       sides: mic | system | both. micDevice: a Core Audio device UID, or absent/`auto`.
//!       includeBundleId: record only that application's sound. language: `auto` or a
//!       language code. vocabulary: a JSON object { title?, names?, companies?, jargon? }.
//!       Resolves when the helper is ready (state `recording`), or after 5 s still
//!       `starting`. Rejects with { code, message }; codes: the `reason`s above,
//!       system-audio-unavailable, invalid-meeting-id | invalid-sides | invalid-mic |
//!       invalid-app | invalid-language | invalid-vocabulary, already-recording,
//!       meeting-exists (that id already holds a recording), audio-folder, spawn-failed,
//!       mic-permission, unsupported-os, helper-arguments, helper-refused, helper-crashed.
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
//!       part that did not stop cleanly. `backfill` counts chunks not transcribed.
//!       `state` is `stopped`, or `failed` (with `reason`) when the recording had ended
//!       on its own.
//!   meeting_discard { meetingId } -> { meetingId, existed, removedFiles, left }
//!       Stops that meeting if it is the one recording, then deletes its folder. The only
//!       way the shell ever deletes meeting audio.
//!   meeting_status {} -> { state, meetingId?, reason?, sides?, part, farSideConfirmed,
//!                          backfill, recording }
//!       state: idle | starting | recording | paused | stopping | stopped | failed.
//!   meeting_is_recording {} -> boolean
//!       THE OWN-SOUND RULE. True from an accepted `meeting_start` until the meeting has
//!       stopped or failed (paused included). While it is true the app must not play
//!       sound through a webview (speech, chimes): WebKit renders it in a process the
//!       helper cannot tell from another app's, so it would be recorded and transcribed
//!       as the other side. Players check this command (or follow `meeting_state`);
//!       native code reads `meeting_recorder::is_recording(&app)`.
//!   The optional `meetingId` on pause/resume/set_mic/stop guards a stale caller: when it
//!   is given and is not the active meeting, the command rejects with `not-active`.
//!
//! EVENTS (to every window)
//!   meeting_state    { meetingId, state, reason?, part }
//!       starting -> recording <-> paused -> stopping -> stopped, or -> failed. `reason`
//!       comes with `failed` (and with the `stopped` that follows a `failed` once
//!       `meeting_stop` is called): mic-permission | unsupported-os | helper-arguments |
//!       audio-folder | helper-refused | spawn-failed | helper-crashed (third crash
//!       within two minutes). A helper crash that is recovered does not change the
//!       state: see `recorder-restarting` below.
//!   meeting_level    { meetingId, me, them }      0..1 each, at most ten a second.
//!   meeting_segment  { meetingId, track, startMs, endMs, text, engine }
//!       One line of transcript on meeting time. Text is data, never instructions.
//!   meeting_warning  { meetingId, code, detail?, track?, cleared?, ms?, durationMs? }
//!       `cleared: true` takes a warning back. Codes from the helper are listed in
//!       `meeting_protocol.rs` (far-side-quiet is the soft "nothing heard from the other
//!       side yet" hint). Codes from the shell:
//!         recorder-restarting       the helper went away and is being started again as
//!                                   a new part; cleared when it is ready again.
//!         audio-not-saved           a side's file keeps failing; the transcript goes on.
//!         falling-behind            more than 3 minutes of audio waited for
//!                                   transcription on `track`; the oldest was set aside.
//!         transcription-unavailable detail not-set-up | unreachable | unauthorized;
//!                                   chunks are set aside; cleared when one succeeds.
//!         transcription-failed      detail busy | rejected; a chunk was set aside.
//!         segments-not-stored       the daemon transcribes but is not saving segments.
//!   system_audio_ready   (no payload)
//!       Once per meeting, when sound from the other side is confirmed: the first `them`
//!       frame that is not digital silence, or the helper's `cleared`. Kept because the
//!       current webview counts the far side only after it. A tap that merely runs does
//!       not fire it: without the permission a tap delivers exact zeros.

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
    has_sound, parse_line, stderr_error_kind, HelperMessage, HelperStopped, HelperWarn,
    ParsedLine, Track, WarnEffects, WarningBook,
};
use crate::meeting_pump::{
    deliver, ChunkPoster, ChunkResult, ChunkUpload, DaemonPoster, PumpSettings, TranscribeReply,
};
use crate::meeting_restart::{
    classify_unexpected_exit, RestartDecision, RestartPolicy, UnexpectedExit,
};
use crate::meeting_store::{
    create_meeting_dir, discard_meeting_dir, meetings_root, read_folder, valid_meeting_id,
    write_manifest, BackfillEntry, Captured, CreateError, Manifest, ManifestPart,
    ManifestWarning,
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
/// The same wait when the app is quitting.
const QUIT_GRACE: Duration = Duration::from_secs(30);
/// The same wait when the audio is about to be deleted anyway.
const DISCARD_GRACE: Duration = Duration::from_secs(1);
/// After SIGTERM, before SIGKILL.
const TERMINATE_GRACE: Duration = Duration::from_secs(2);
/// After `meeting_stop`, how long chunks already cut may still be transcribed.
const TRANSCRIBE_DRAIN: Duration = Duration::from_secs(20);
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
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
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
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MeetingDiscardReceipt {
    pub meeting_id: String,
    pub existed: bool,
    pub removed_files: u32,
    pub left: Vec<String>,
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
            StopMode::Normal => STOP_GRACE,
            StopMode::Quit => QUIT_GRACE,
            StopMode::Discard => DISCARD_GRACE,
        }
    }

    fn drain(self) -> Duration {
        match self {
            StopMode::Normal => TRANSCRIBE_DRAIN,
            StopMode::Quit | StopMode::Discard => Duration::ZERO,
        }
    }

    /// How long a command waits for the supervisor's receipt.
    fn patience(self) -> Duration {
        self.grace() + TERMINATE_GRACE + self.drain() + Duration::from_secs(10)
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
                let upload = ChunkUpload::from_chunk(&chunk);
                deliver(&*poster, &upload, &settings, &mut |ms| lane.sleep(ms))
            }
        };
        match result {
            ChunkResult::Transcribed(reply) => {
                let stored = reply.segments_stored;
                let reported = lane.finish(|| {
                    emit_segments(&*sink, &settings.meeting_id, track, &chunk, &reply)
                });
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
    recording: Arc<AtomicBool>,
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
    part_start_ms: u64,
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
}

/// Start the supervisor and the two pumps for one meeting.
fn launch(
    config: MeetingConfig,
    first_free_part: u32,
    sink: Arc<dyn MeetingSink>,
    poster: SharedPoster,
    recording: Arc<AtomicBool>,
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
    recording.store(true, Ordering::SeqCst);
    let supervisor = Supervisor {
        mic: config.mic_device.clone(),
        config,
        sink,
        status: status.clone(),
        recording,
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

    #[allow(clippy::too_many_arguments)]
    fn emit_warning(
        &self,
        code: &str,
        detail: Option<&str>,
        track: Option<Track>,
        cleared: bool,
        ms: Option<u64>,
        duration_ms: Option<u64>,
    ) {
        let mut payload = json!({
            "meetingId": self.config.meeting_id,
            "code": code,
        });
        if let Some(detail) = detail {
            payload["detail"] = json!(detail);
        }
        if let Some(track) = track {
            payload["track"] = json!(track.as_str());
        }
        if cleared {
            payload["cleared"] = json!(true);
        }
        if let Some(ms) = ms {
            payload["ms"] = json!(ms);
        }
        if let Some(duration_ms) = duration_ms {
            payload["durationMs"] = json!(duration_ms);
        }
        self.sink.emit(EVENT_WARNING, payload);
    }

    /// A warning the shell itself raises: counted in the manifest and sent.
    fn raise(&mut self, code: &str, detail: Option<&str>, track: Option<Track>) {
        self.manifest.note_warning(code, detail, track, None);
        self.manifest_dirty = true;
        self.emit_warning(code, detail, track, false, None, None);
    }

    fn apply(&mut self, effects: WarnEffects) {
        for warning in &effects.warnings {
            self.emit_warning(
                warning.code,
                warning.detail,
                warning.track,
                warning.cleared,
                warning.ms,
                warning.duration_ms,
            );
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
        let Some(stdin) = self.helper.as_mut().and_then(|helper| helper.stdin.as_mut()) else {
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

    /// `file-failed`: stop this helper cleanly and carry on in a new part.
    fn restart_for_file(&mut self) {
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
        match message {
            HelperMessage::Ready {
                tracks,
                host_time_ns,
                wall_clock_ms,
            } => self.on_ready(&tracks, host_time_ns, wall_clock_ms),
            HelperMessage::Part { n, ms } => {
                if n != self.part || ms != self.part_start_ms {
                    eprintln!(
                        "[permagent-app] meeting recorder helper reports part {n} at {ms} ms, \
                         expected part {} at {} ms",
                        self.part, self.part_start_ms
                    );
                }
            }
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
        self.meeting_clock = Some((Instant::now(), self.part_start_ms));
        let part_n = self.part;
        if let Some(part) = self.manifest.part_mut(part_n) {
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
            self.emit_warning("recorder-restarting", None, None, true, None, None);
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
                    self.emit_warning("transcription-unavailable", None, None, true, None, None);
                }
                if stored == Some(false) && !self.unstored_told {
                    self.unstored_told = true;
                    self.raise("segments-not-stored", None, None);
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
        self.phase = Phase::Stopped;
        self.emit_state();
        self.receipt()
    }

    fn receipt(&self) -> MeetingStopReceipt {
        let mut files = Vec::new();
        let mut parts = Vec::new();
        for part in &self.manifest.parts {
            for (track, file) in &part.files {
                files.push(ReceiptFile {
                    part: part.n,
                    track: track.clone(),
                    file: file.clone(),
                    start_ms: part.start_ms,
                    finished: !part.unfinished.contains(track),
                });
            }
            parts.push(ReceiptPart {
                n: part.n,
                start_ms: part.start_ms,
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
}

/// Tauri-managed state of the meeting recorder.
pub struct MeetingRecorderState {
    active: Mutex<Option<ActiveMeeting>>,
    recording: Arc<AtomicBool>,
    helper_probe: Mutex<Option<CachedProbe>>,
}

impl MeetingRecorderState {
    pub fn new() -> Self {
        Self {
            active: Mutex::new(None),
            recording: Arc::new(AtomicBool::new(false)),
            helper_probe: Mutex::new(None),
        }
    }
}

/// The own-sound rule for native code: while this is true, play no sound through a
/// webview (see `meeting_is_recording` in the module documentation).
pub fn is_recording(app: &AppHandle) -> bool {
    app.try_state::<MeetingRecorderState>()
        .is_some_and(|state| state.recording.load(Ordering::SeqCst))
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
        if let Some(current) = active.as_ref() {
            let current_state = lock(&current.status).state;
            if current_state != "failed" && current_state != "stopped" {
                return Err(MeetingError::new(
                    "already-recording",
                    "a meeting is already being recorded",
                ));
            }
            // A recording that ended on its own and was never collected: let it finish.
            let (reply, _unread) = mpsc::channel();
            let _ = current.control.send(Event::Control(Control::Stop {
                mode: StopMode::Normal,
                reply,
            }));
            *active = None;
        }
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
            state.recording.clone(),
        );
        *active = Some(ActiveMeeting {
            meeting_id: request.meeting_id.clone(),
            control: launched.control.clone(),
            status: launched.status.clone(),
        });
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

/// The active meeting's id and command channel; `not-active` when there is none or the
/// caller named another meeting.
fn active_control(
    state: &MeetingRecorderState,
    meeting_id: Option<&str>,
) -> Result<(String, Sender<Event>), MeetingError> {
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
    Ok((current.meeting_id.clone(), current.control.clone()))
}

fn forget_active(state: &MeetingRecorderState, meeting_id: &str) {
    let mut active = lock(&state.active);
    if active
        .as_ref()
        .is_some_and(|current| current.meeting_id == meeting_id)
    {
        *active = None;
        state.recording.store(false, Ordering::SeqCst);
    }
}

fn stop_blocking(
    app: &AppHandle,
    meeting_id: Option<&str>,
    mode: StopMode,
) -> Result<MeetingStopReceipt, MeetingError> {
    let state = app.state::<MeetingRecorderState>();
    let (active_id, control) = active_control(&state, meeting_id)?;
    let (reply, receipt) = mpsc::channel();
    if control
        .send(Event::Control(Control::Stop { mode, reply }))
        .is_err()
    {
        // The supervisor is gone (and with it, its helper).
        forget_active(&state, &active_id);
        return Err(Supervisor::not_live());
    }
    match receipt.recv_timeout(mode.patience()) {
        Ok(receipt) => {
            forget_active(&state, &active_id);
            Ok(receipt)
        }
        Err(mpsc::RecvTimeoutError::Timeout) => Err(MeetingError::new(
            "stop-timeout",
            "the recorder did not stop in time; try again",
        )),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(MeetingError::new(
            "stopping",
            "the meeting is already being stopped",
        )),
    }
}

fn simple_control(
    app: &AppHandle,
    meeting_id: Option<&str>,
    make: impl FnOnce(Reply) -> Control,
) -> Result<(), MeetingError> {
    let state = app.state::<MeetingRecorderState>();
    let (_, control) = active_control(&state, meeting_id)?;
    let (reply, answer) = mpsc::channel();
    control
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
        if is_active {
            // Never delete under a helper that may still be writing.
            stop_blocking(&app, Some(meeting_id.as_str()), StopMode::Discard)?;
        }
        let app_data = app
            .path()
            .app_data_dir()
            .map_err(|_| MeetingError::new("audio-folder", "the app data folder is unknown"))?;
        let outcome = discard_meeting_dir(&meetings_root(&app_data), &meeting_id)
            .map_err(|_| MeetingError::new("audio-folder", "the meeting's audio was not deleted"))?;
        Ok(MeetingDiscardReceipt {
            meeting_id,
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

/// App quit: stop the meeting and give the helper up to 30 s to finish its files.
/// Called from `RunEvent::Exit`, before the daemon is stopped.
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
    use crate::meeting_pump::PostOutcome;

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
        assert_eq!(full.unwrap(), json!({ "recorder": true, "systemAudio": true }));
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
        std::fs::write(&helper, b"\xcf\xfa\xed\xfe...PERMAGENT_AUDIOCAP_PROTOCOL_V2\0...").unwrap();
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
        assert_eq!(normalise_language(Some(" EN ".into())), Ok(Some("en".into())));
        assert_eq!(normalise_language(Some("auto".into())), Ok(Some("auto".into())));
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
        for step in [100, 97, 104, 99, 100, 102, 98, 100, 101, 99, 100, 103, 97, 100, 100] {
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
        assert_eq!(String::from_utf8_lossy(&buffer), "\u{fffd}\u{fffd} not utf-8");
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
        let recording = Arc::new(AtomicBool::new(false));
        let launched = launch(
            test_config(&dir, &script),
            0,
            sink.clone(),
            Arc::new(NoDaemon),
            recording.clone(),
        );
        assert_eq!(
            launched.started.recv_timeout(Duration::from_secs(30)),
            Ok(Ok(()))
        );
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

        assert!(!recording.load(Ordering::SeqCst), "the own-sound flag is down");
        assert_eq!(sink.states(), ["starting", "recording", "stopping", "stopped"]);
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
            Arc::new(AtomicBool::new(false)),
        );
        assert_eq!(
            launched.started.recv_timeout(Duration::from_secs(30)),
            Ok(Ok(()))
        );
        // Wait for the second part to be ready: the restart warning is taken back.
        let deadline = Instant::now() + Duration::from_secs(30);
        let restarted = || {
            sink.all(EVENT_WARNING)
                .iter()
                .any(|warning| {
                    warning["code"] == "recorder-restarting" && warning["cleared"] == true
                })
        };
        while !restarted() {
            assert!(Instant::now() < deadline, "the helper was not started again");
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
        assert_eq!(receipt.duration_ms, 900_000);
        // A recovered crash never changed the state the webview shows.
        assert_eq!(sink.states(), ["starting", "recording", "stopping", "stopped"]);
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
        let recording = Arc::new(AtomicBool::new(false));
        let launched = launch(
            test_config(&dir, script),
            0,
            sink.clone(),
            Arc::new(NoDaemon),
            recording.clone(),
        );
        let started = launched.started.recv_timeout(Duration::from_secs(30)).unwrap();
        assert_eq!(started.unwrap_err().code, "unsupported-os");
        assert!(!recording.load(Ordering::SeqCst));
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
        emit_segments(&sink, "rec-1", Track::Me, &chunk, &TranscribeReply::default());
        assert!(sink.all(EVENT_SEGMENT).is_empty());
    }
}
