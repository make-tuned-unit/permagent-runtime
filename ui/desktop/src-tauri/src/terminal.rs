use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::{mpsc, Arc, Mutex};

use portable_pty::{native_pty_system, CommandBuilder, MasterPty, PtySize};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};

use crate::shell_marks::{self, CommandEvent, ShellMarks};

// ── Supervised-session tee (S2, #428) ───────────────────────────────────────
//
// A SUPERVISED Claude Code session (epic #399) runs its stream-json protocol
// inside this visible PTY. The daemon's gate parser + session registry live in
// the daemon process, so the PTY reader tees every raw output chunk of a
// supervised session to the daemon's ingest route. Plain terminals never tee —
// the frontend passes `supervised_session_id` only for launches tagged by the
// daemon's `project_launch` event.
//
// Ordering matters (the parser reassembles NDJSON lines across chunks), so a
// single forwarder thread drains an mpsc channel sequentially — never parallel
// fire-and-forget POSTs. The daemon address/port mirror daemon.rs.
// Endpoint and bearer are resolved from the same immutable native runtime target.
/// Coalesce bursts up to this many bytes per POST so heavy output doesn't
/// become a POST-per-4KiB-read storm.
const TEE_COALESCE_CAP_BYTES: usize = 64 * 1024;
/// Give up teeing after this many consecutive delivery failures (daemon down);
/// gates can't be observed anyway and the session stays visible in the tab.
const TEE_MAX_CONSECUTIVE_FAILURES: u32 = 20;

enum TeeFrame {
    Data(String),
    Eof,
}

/// Drain-and-coalesce: starting from `first`, greedily append already-queued
/// Data frames (up to `cap` bytes) and report whether an Eof was consumed.
/// Pure so the batching contract is unit-testable.
fn coalesce_frames(first: TeeFrame, rx: &mpsc::Receiver<TeeFrame>, cap: usize) -> (String, bool) {
    let mut data = String::new();
    let mut eof = false;
    match first {
        TeeFrame::Data(d) => data.push_str(&d),
        TeeFrame::Eof => eof = true,
    }
    while !eof && data.len() < cap {
        match rx.try_recv() {
            Ok(TeeFrame::Data(d)) => data.push_str(&d),
            Ok(TeeFrame::Eof) => eof = true,
            Err(_) => break,
        }
    }
    (data, eof)
}

/// Spawn the forwarder thread for one supervised session and return the
/// sender the PTY reader feeds. Failure posture: log-and-continue on
/// transient errors, stop for good on 404 (the daemon no longer knows the
/// session — e.g. it restarted) or after sustained failure; the reader's
/// sends then drop silently (`let _`), never blocking the terminal.
fn spawn_supervised_tee(
    supervised_session_id: String,
    pty_session_id: String,
) -> mpsc::Sender<TeeFrame> {
    let (tx, rx) = mpsc::channel::<TeeFrame>();
    std::thread::spawn(move || {
        let token = match crate::daemon::read_daemon_token() {
            Ok(t) => t,
            Err(e) => {
                eprintln!("[permagent-app] supervised tee: no daemon token, not teeing: {e}");
                return;
            }
        };
        // Loopback, with the daemon token: never through an environment proxy.
        let client = match crate::daemon::daemon_client(None) {
            Ok(client) => client,
            Err(e) => {
                eprintln!("[permagent-app] supervised tee: {e}; not teeing");
                return;
            }
        };
        let mut consecutive_failures: u32 = 0;
        loop {
            let first = match rx.recv() {
                Ok(f) => f,
                // Reader thread gone without an explicit Eof (shouldn't
                // happen — it always sends Eof) — treat as end of stream.
                Err(_) => TeeFrame::Eof,
            };
            let (data, eof) = coalesce_frames(first, &rx, TEE_COALESCE_CAP_BYTES);
            let body = serde_json::json!({
                "supervised_session_id": supervised_session_id,
                "pty_session_id": pty_session_id,
                "data": data,
                "eof": eof,
            });
            let send = client
                .post(crate::runtime_target::target().url("/terminal/supervised/output"))
                .bearer_auth(&token)
                .json(&body)
                .send();
            match tauri::async_runtime::block_on(send) {
                Ok(resp) if resp.status().as_u16() == 404 => {
                    eprintln!(
                        "[permagent-app] supervised tee: daemon does not know session {supervised_session_id} — stopping tee"
                    );
                    return;
                }
                Ok(resp) if !resp.status().is_success() => {
                    consecutive_failures += 1;
                    eprintln!(
                        "[permagent-app] supervised tee: ingest returned {} for {supervised_session_id}",
                        resp.status()
                    );
                }
                Ok(_) => consecutive_failures = 0,
                Err(e) => {
                    consecutive_failures += 1;
                    if consecutive_failures == 1 {
                        eprintln!(
                            "[permagent-app] supervised tee: delivery failed for {supervised_session_id}: {e}"
                        );
                    }
                }
            }
            if consecutive_failures >= TEE_MAX_CONSECUTIVE_FAILURES {
                eprintln!(
                    "[permagent-app] supervised tee: {TEE_MAX_CONSECUTIVE_FAILURES} consecutive failures — stopping tee for {supervised_session_id}"
                );
                return;
            }
            if eof {
                return;
            }
        }
    });
    tx
}

struct PtySession {
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    child: Box<dyn portable_pty::Child + Send>,
    output: Arc<Mutex<String>>,
    /// Stream position matching `PtyDataPayload::seq`, so a replay can say
    /// exactly which emitted chunks it already contains.
    produced: Arc<std::sync::atomic::AtomicU64>,
    /// The grid the PTY had from each stream position on — the spawn size at
    /// 0, then one mark per `resize_pty` that changed it. A reattaching xterm
    /// (pop-out, redock, Build pane remount) needs this to replay the tail at
    /// the geometry each byte was painted for; see `GridMark`.
    grid_marks: Mutex<Vec<GridMark>>,
    /// Finished commands that no panel has claimed, oldest first; see
    /// `take_pty_command_output`.
    unclaimed: Arc<Mutex<Vec<PtyCommandEndedPayload>>>,
    /// Directory the shell started in. Carried so an ADOPTED session can be
    /// labelled without asking the shell — see `list_pty_sessions`.
    cwd: String,
    /// When the session was opened, so a reconciling client can present the
    /// oldest work first (and a human can recognise "the one from an hour ago").
    started_at: String,
}

pub struct PtySessions(Mutex<HashMap<String, PtySession>>);

impl PtySessions {
    pub fn new() -> Self {
        Self(Mutex::new(HashMap::new()))
    }
}

/// "From stream position `seq` on, the PTY was `cols` x `rows`."
///
/// WHY (reported 2026-09-24): popping the Build terminal out into its own
/// window showed several stale copies of the harness's pinned prompt frame,
/// some cut at ~46 columns, some wrapped. The harness paints that frame with
/// DECSTBM and absolute rows (`CSI row;1H`), which only mean what they meant
/// for the grid the PTY had at the time. The replay below spans every size the
/// docked pane has had, and the new window parsed all of it at its own size —
/// scattering old frames through its screen and scrollback. With these marks
/// the client re-grids its xterm at each one while replaying (replayGeometry.ts
/// in the UI), so the replay goes through the same resizes and reflows the
/// original terminal did, and only then fits to its own container.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct GridMark {
    seq: u64,
    cols: u16,
    rows: u16,
}

/// Enough history for any replay window; a pane dragged back and forth for an
/// hour does not grow this without bound. Only marks inside the 2 MB replay
/// window (plus the one in force at its start) are ever returned.
const MAX_GRID_MARKS: usize = 1024;

/// Record a grid change at `seq`, skipping a same-size resize.
fn push_grid_mark(marks: &mut Vec<GridMark>, mark: GridMark) {
    if let Some(last) = marks.last() {
        if last.cols == mark.cols && last.rows == mark.rows {
            return;
        }
    }
    marks.push(mark);
    if marks.len() > MAX_GRID_MARKS {
        let excess = marks.len() - MAX_GRID_MARKS;
        marks.drain(..excess);
    }
}

/// The marks a replay of stream positions `(start, end]` needs: the one in
/// force at `start`, then every change strictly inside the window.
fn grid_marks_for_window(marks: &[GridMark], start: u64, end: u64) -> Vec<GridMark> {
    let mut out = Vec::new();
    if let Some(initial) = marks.iter().rev().find(|m| m.seq <= start) {
        out.push(*initial);
    }
    out.extend(
        marks
            .iter()
            .filter(|m| m.seq > start && m.seq < end)
            .copied(),
    );
    out
}

#[derive(Clone, Serialize)]
struct PtyDataPayload {
    session_id: String,
    data: String,
    /// Total bytes this session has produced, INCLUDING this chunk.
    ///
    /// The replay buffer and this event stream carry the same bytes, so a
    /// client that subscribes and then fetches the replay would write the
    /// overlap twice — splicing stale output into whatever the TUI is drawing
    /// now. `seq` lets the client discard exactly the chunks the replay
    /// already contains. See `get_pty_output`.
    seq: u64,
}

/// Decode a PTY byte stream without corrupting a multibyte character split
/// across `read(2)` boundaries. Invalid complete sequences still degrade to a
/// replacement glyph, but an incomplete suffix is carried into the next read.
pub(crate) fn decode_pty_chunk(carry: &mut Vec<u8>, input: &[u8], flush: bool) -> String {
    let mut bytes = std::mem::take(carry);
    bytes.extend_from_slice(input);
    let mut out = String::new();
    let mut cursor = 0usize;

    while cursor < bytes.len() {
        match std::str::from_utf8(&bytes[cursor..]) {
            Ok(valid) => {
                out.push_str(valid);
                cursor = bytes.len();
            }
            Err(error) => {
                let valid_end = cursor + error.valid_up_to();
                if valid_end > cursor {
                    // from_utf8 just proved this exact prefix valid.
                    out.push_str(std::str::from_utf8(&bytes[cursor..valid_end]).unwrap());
                    cursor = valid_end;
                }
                match error.error_len() {
                    Some(invalid_len) => {
                        out.push('�');
                        cursor = (cursor + invalid_len).min(bytes.len());
                    }
                    None if flush => {
                        out.push_str(&String::from_utf8_lossy(&bytes[cursor..]));
                        cursor = bytes.len();
                    }
                    None => {
                        carry.extend_from_slice(&bytes[cursor..]);
                        break;
                    }
                }
            }
        }
    }

    out
}

// ── Bundled CLIs on the terminal's PATH ─────────────────────────────────────
//
// The Build tab's launch buttons type a command into this PTY, and the PTY is
// a LOGIN shell (`-l` below) — so it inherits the user's PATH and knows
// nothing about the app bundle. The "Permagent" button has run
// `permagent run --recipe permagent-coding --interactive` since it was added,
// while the bundle shipped no `permagent` at all; it only ever worked where a
// hand-built CLI happened to be on PATH. The CLI is now an externalBin
// sidecar (tauri.conf.json), which puts it in Contents/MacOS/ next to this
// executable, and this makes the spawned shell able to see it.
//
// APPENDED, never prepended. A user who has deliberately installed their own
// `permagent` (a cargo build, a symlink in ~/.local/bin) must keep getting
// theirs — the bundle is the fallback for a clean install, not an override.
// Verified 2026-08-19 that this survives the login shell: macOS
// /etc/zprofile runs path_helper, which rebuilds PATH as the /etc/paths
// entries followed by the pre-existing ones in their original order, and rc
// files prepend. An appended directory therefore stays last; a prepended one
// would not reliably stay first anyway.

/// Directory holding the executables shipped inside the app bundle
/// (`Contents/MacOS`, where Tauri places every `externalBin` sidecar).
///
/// In `tauri dev` this is `target/debug`, which usually holds no sidecars —
/// the terminal then behaves exactly as it did before, falling through to the
/// developer's own PATH.
fn bundled_bin_dir() -> Option<std::path::PathBuf> {
    let exe = std::env::current_exe().ok()?;
    Some(exe.parent()?.to_path_buf())
}

/// `existing` with `bundled` appended as the lowest-priority entry.
///
/// Pure so the precedence contract is testable without a bundle: the whole
/// point is the ORDER, and the order is the part a future edit can silently
/// invert.
fn path_with_bundled_bin_last(existing: &str, bundled: &str) -> String {
    if bundled.is_empty() {
        return existing.to_string();
    }
    if existing.is_empty() {
        return bundled.to_string();
    }
    if existing.split(':').any(|entry| entry == bundled) {
        // Already reachable — re-adding it would only lengthen PATH.
        return existing.to_string();
    }
    format!("{existing}:{bundled}")
}

#[derive(Clone, Serialize)]
pub struct SpawnResult {
    session_id: String,
    cwd: String,
}

#[derive(Clone, Serialize)]
struct PtyExitPayload {
    session_id: String,
    code: Option<u32>,
}

/// A command of this PTY ended. The fields are those of `shell_marks::ShellCommand`
/// and `CommandEvent::Ended`; its output stands between `start` and `end`.
#[derive(Clone, Serialize)]
struct PtyCommandEndedPayload {
    session_id: String,
    number: u64,
    command: String,
    folder: String,
    exit_code: i32,
    start: u64,
    end: u64,
    duration_ms: u64,
}

/// What the panels hear of an event: that a command ended, if zsh knew it.
///
/// As for the daemon (`COMMAND_NOT_FOUND`), nothing when a short one was not found. The
/// time decides here, and not whether its start was reported, which only the reporter
/// knows: a coding session that ends with this status ran for longer.
fn ended_payload(session_id: &str, event: &CommandEvent) -> Option<PtyCommandEndedPayload> {
    let CommandEvent::Ended {
        command,
        end,
        exit_code,
        duration,
    } = event
    else {
        return None;
    };
    if *exit_code == shell_marks::COMMAND_NOT_FOUND && *duration < shell_marks::REPORT_RUNNING_AFTER
    {
        return None;
    }
    Some(PtyCommandEndedPayload {
        session_id: session_id.to_string(),
        number: command.number,
        command: command.text.clone()?,
        folder: command.folder.clone(),
        exit_code: *exit_code,
        start: command.start,
        end: *end,
        duration_ms: duration.as_millis() as u64,
    })
}

/// Most finished commands a PTY keeps until a panel claims them, and most bytes of
/// their text. The oldest are dropped first: an agent that ended while no panel was
/// there is among the last. Their output is not kept here but in the replay buffer.
const MAX_UNCLAIMED: usize = 32;
const MAX_UNCLAIMED_BYTES: usize = 32 * 1024;

fn keep_unclaimed(unclaimed: &mut Vec<PtyCommandEndedPayload>, ended: PtyCommandEndedPayload) {
    unclaimed.push(ended);
    while unclaimed.len() > MAX_UNCLAIMED
        || unclaimed.iter().map(|c| c.command.len()).sum::<usize>() > MAX_UNCLAIMED_BYTES
    {
        unclaimed.remove(0);
    }
}

/// `None` when another panel was first, or when the command was dropped.
fn claim(
    unclaimed: &mut Vec<PtyCommandEndedPayload>,
    number: u64,
) -> Option<PtyCommandEndedPayload> {
    let at = unclaimed.iter().position(|c| c.number == number)?;
    Some(unclaimed.remove(at))
}

#[tauri::command]
pub async fn spawn_pty_session(
    app: AppHandle,
    shell: Option<String>,
    cwd: Option<String>,
    cols: u16,
    rows: u16,
    supervised_session_id: Option<String>,
) -> Result<SpawnResult, String> {
    let session_id = format!("pty-{}", uuid::Uuid::new_v4());

    let pty_system = native_pty_system();
    let pair = pty_system
        .openpty(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|e| format!("Failed to open PTY: {e}"))?;

    let shell_path = shell.unwrap_or_else(|| {
        let env_shell = std::env::var("SHELL").unwrap_or_default();
        // Prefer zsh on macOS — bash is deprecated and lacks OSC 7 CWD reporting.
        if env_shell.is_empty() || env_shell == "/bin/bash" {
            if std::path::Path::new("/bin/zsh").exists() {
                "/bin/zsh".to_string()
            } else {
                env_shell
            }
        } else {
            env_shell
        }
    });

    // Resolve the working directory: use provided cwd, or fall back to HOME.
    // A project-supplied cwd that is missing must fail closed — falling back to
    // HOME here is how a wrong a project root silently opened the wrong tree.
    if let Some(dir) = cwd.as_ref() {
        let path = std::path::Path::new(dir);
        if !path.is_dir() {
            return Err(format!(
                "Working directory does not exist on this machine: {dir}"
            ));
        }
    }
    let resolved_cwd = cwd
        .clone()
        .unwrap_or_else(|| std::env::var("HOME").unwrap_or_else(|_| "/".to_string()));

    let mut cmd = CommandBuilder::new(&shell_path);
    cmd.arg("-l"); // login shell
    cmd.env("TERM", "xterm-256color");
    cmd.env("COLORTERM", "truecolor");
    // TUI CLIs (Claude Code, Cursor Agent, the Permagent harness) honor
    // NO_COLOR and skip their orange/brand palettes. The app process can
    // inherit NO_COLOR from a parent IDE; strip it and force truecolor so
    // those animations render in this PTY the way they do in iTerm.
    cmd.env_remove("NO_COLOR");
    cmd.env("FORCE_COLOR", "3");
    cmd.env("CLICOLOR_FORCE", "1");
    // Remove env vars that prevent tools from running inside Permagent's terminal.
    // CLAUDECODE is set by Claude Code sessions and blocks nested `claude` invocations.
    cmd.env_remove("CLAUDECODE");
    cmd.env_remove("CLAUDE_CODE_SESSION");
    // Make the CLIs we ship reachable by name, without shadowing the user's.
    if let Some(dir) = bundled_bin_dir() {
        let existing = std::env::var("PATH").unwrap_or_default();
        cmd.env(
            "PATH",
            path_with_bundled_bin_last(&existing, &dir.to_string_lossy()),
        );
    }
    let is_zsh = shell_path.contains("zsh");
    let shell_token = uuid::Uuid::new_v4().simple().to_string();
    if is_zsh {
        cmd.env(shell_marks::TOKEN_ENV, &shell_token);
        cmd.env(shell_marks::INIT_ENV, shell_marks::ZSH_INIT);
    }
    if let Some(dir) = cwd {
        cmd.cwd(dir);
    } else {
        cmd.cwd(&resolved_cwd);
    }

    let child = pair
        .slave
        .spawn_command(cmd)
        .map_err(|e| format!("Failed to spawn shell: {e}"))?;

    let writer = pair
        .master
        .take_writer()
        .map_err(|e| format!("Failed to get PTY writer: {e}"))?;

    // Spawn reader thread to forward PTY output
    let mut reader = pair
        .master
        .try_clone_reader()
        .map_err(|e| format!("Failed to get PTY reader: {e}"))?;

    // S2 (#428): supervised sessions tee raw output to the daemon's gate
    // parser. `None` for plain terminals — zero overhead on the common path.
    let tee_tx = supervised_session_id
        .as_ref()
        .map(|sup| spawn_supervised_tee(sup.clone(), session_id.clone()));

    let sid = session_id.clone();
    let app_handle = app.clone();
    let output = Arc::new(Mutex::new(String::new()));
    let reader_output = output.clone();
    // Monotonic byte count, never reset by replay-buffer truncation — it is a
    // stream POSITION, not a length.
    let produced = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let reader_produced = produced.clone();
    let unclaimed = Arc::new(Mutex::new(Vec::new()));
    let reader_unclaimed = unclaimed.clone();
    let mut marks = ShellMarks::new(shell_token);
    let reports = shell_marks::spawn_reporter();
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        let mut utf8_carry = Vec::with_capacity(4);
        loop {
            let (data, eof) = match reader.read(&mut buf) {
                Ok(0) => (decode_pty_chunk(&mut utf8_carry, &[], true), true),
                Ok(n) => (decode_pty_chunk(&mut utf8_carry, &buf[..n], false), false),
                Err(_) => break,
            };
            if !data.is_empty() {
                // The position advances UNDER the replay lock, so a reader of
                // both (`get_pty_output`, `resize_pty`'s grid mark) sees a
                // position that is exactly the end of the buffer — the grid
                // marks are byte offsets into it and must not drift a chunk.
                let bump = || {
                    reader_produced
                        .fetch_add(data.len() as u64, std::sync::atomic::Ordering::SeqCst)
                        + data.len() as u64
                };
                let seq = match reader_output.lock() {
                    Ok(mut replay) => {
                        let seq = bump();
                        replay.push_str(&data);
                        const MAX_REPLAY_BYTES: usize = 2 * 1024 * 1024;
                        if replay.len() > MAX_REPLAY_BYTES {
                            let mut cut = replay.len() - MAX_REPLAY_BYTES;
                            while !replay.is_char_boundary(cut) {
                                cut += 1;
                            }
                            replay.drain(..cut);
                        }
                        seq
                    }
                    Err(_) => bump(),
                };
                let events = marks.feed(&data, seq);
                if let Some(tx) = &tee_tx {
                    // Never blocks (unbounded); a dead forwarder is fine.
                    let _ = tx.send(TeeFrame::Data(data.clone()));
                }
                let _ = app_handle.emit(
                    "pty_data",
                    PtyDataPayload {
                        session_id: sid.clone(),
                        data,
                        seq,
                    },
                );
                for event in events {
                    if let Some(ended) = ended_payload(&sid, &event) {
                        // Kept before a panel can hear of it and claim it.
                        if let Ok(mut unclaimed) = reader_unclaimed.lock() {
                            keep_unclaimed(&mut unclaimed, ended.clone());
                        }
                        let _ = app_handle.emit("pty_command_ended", ended);
                    }
                    let _ = reports.send(event);
                }
            }
            if eof {
                break;
            }
        }
        if let Some(tx) = &tee_tx {
            // Tell the daemon the PTY closed: a supervised session that dies
            // without a `type:"result"` is failed through the completion seam
            // instead of parking at its goal timeout.
            let _ = tx.send(TeeFrame::Eof);
        }
        let _ = app_handle.emit(
            "pty_exit",
            PtyExitPayload {
                session_id: sid,
                code: None,
            },
        );
    });

    let mut writer = writer;
    if is_zsh {
        let _ = writer.write_all(shell_marks::ZSH_FIRST_LINE.as_bytes());
        let _ = writer.flush();
    }

    let session = PtySession {
        master: pair.master,
        writer,
        child,
        output,
        produced,
        grid_marks: Mutex::new(vec![GridMark { seq: 0, cols, rows }]),
        unclaimed,
        cwd: resolved_cwd.clone(),
        started_at: chrono::Utc::now().to_rfc3339(),
    };

    app.state::<PtySessions>()
        .0
        .lock()
        .unwrap()
        .insert(session_id.clone(), session);

    Ok(SpawnResult {
        session_id,
        cwd: resolved_cwd,
    })
}

/// The bounded scrollback, plus the stream position it covers.
///
/// A reattaching terminal subscribes to `pty_data` BEFORE calling this (so no
/// bytes are missed during the round trip) and then drops every queued chunk
/// whose `seq` is <= `seq` here. Without that the client wrote the overlap
/// twice: live output first, then the replay containing the same bytes on top
/// of it, splicing stale text into the line the TUI was drawing — reported
/// 2026-08-04 as harness text stuck in Claude Code's input box.
#[derive(Clone, Serialize)]
pub struct PtyReplay {
    data: String,
    /// Stream position of the END of `data`.
    seq: u64,
    /// The grid in force at the start of `data` and every change inside it,
    /// so the client can replay each byte at the size it was painted for.
    grid: Vec<GridMark>,
    /// Finished commands that no panel has claimed. A panel that comes back missed
    /// their events, so it learns of them here.
    ended: Vec<PtyCommandEndedPayload>,
}

#[tauri::command]
pub async fn get_pty_output(app: AppHandle, session_id: String) -> Result<PtyReplay, String> {
    let sessions = app.state::<PtySessions>();
    let map = sessions.0.lock().unwrap();
    let session = map
        .get(&session_id)
        .ok_or_else(|| "Session not found".to_string())?;
    // Position and bytes are read under the one lock the reader thread
    // advances both under, so `seq` is exactly the end of `data` — the grid
    // marks are byte offsets into it.
    let (data, seq) = {
        let replay = session
            .output
            .lock()
            .map_err(|_| "Output buffer unavailable".to_string())?;
        (
            replay.clone(),
            session.produced.load(std::sync::atomic::Ordering::SeqCst),
        )
    };
    let start = seq.saturating_sub(data.len() as u64);
    let grid = session
        .grid_marks
        .lock()
        .map(|marks| grid_marks_for_window(&marks, start, seq))
        .unwrap_or_default();
    let ended = session
        .unclaimed
        .lock()
        .map(|unclaimed| unclaimed.clone())
        .unwrap_or_default();
    Ok(PtyReplay {
        data,
        seq,
        grid,
        ended,
    })
}

/// What the replay still holds of the stream between the positions `start` and `end`:
/// all of it, its later part, or nothing. `replay_end` is the position of the replay's
/// end. Never anything from outside the two positions, not even for positions that make
/// no sense: that is the output of other commands.
fn output_between(replay: &str, replay_end: u64, start: u64, end: u64) -> &str {
    let replay_start = replay_end.saturating_sub(replay.len() as u64);
    let index = |position: u64| position.saturating_sub(replay_start) as usize;
    replay
        .get(index(start)..index(end).min(replay.len()))
        .unwrap_or_default()
}

/// The output of a finished command, for the first panel that asks. Two panels
/// can show one PTY (a tab on its way into its own window or back, a terminal in
/// a second workspace) and both learn that the command ended, from its event or
/// from the replay. The first claims it by its number, the other gets `None`. The
/// claim is kept here because the panels can live in different windows.
///
/// An empty text is a claim too: the command printed nothing, or its output has left
/// the replay. The panel then has nothing to summarize, but still completes the Grow
/// action that the command was started for.
#[tauri::command]
pub async fn take_pty_command_output(
    app: AppHandle,
    session_id: String,
    number: u64,
) -> Result<Option<String>, String> {
    let sessions = app.state::<PtySessions>();
    let map = sessions.0.lock().unwrap();
    let session = map
        .get(&session_id)
        .ok_or_else(|| "Session not found".to_string())?;
    let mut unclaimed = session
        .unclaimed
        .lock()
        .map_err(|_| "Finished commands unavailable".to_string())?;
    let Some(ended) = claim(&mut unclaimed, number) else {
        return Ok(None);
    };
    let replay = session
        .output
        .lock()
        .map_err(|_| "Output buffer unavailable".to_string())?;
    let replay_end = session.produced.load(std::sync::atomic::Ordering::SeqCst);
    let output = output_between(&replay, replay_end, ended.start, ended.end);
    Ok(Some(output.to_string()))
}

#[tauri::command]
pub async fn write_to_pty(app: AppHandle, session_id: String, data: String) -> Result<(), String> {
    let sessions = app.state::<PtySessions>();
    let mut map = sessions.0.lock().unwrap();
    let session = map
        .get_mut(&session_id)
        .ok_or_else(|| "Session not found".to_string())?;
    session
        .writer
        .write_all(data.as_bytes())
        .map_err(|e| format!("Write failed: {e}"))?;
    session
        .writer
        .flush()
        .map_err(|e| format!("Flush failed: {e}"))?;
    Ok(())
}

#[tauri::command]
pub async fn resize_pty(
    app: AppHandle,
    session_id: String,
    cols: u16,
    rows: u16,
) -> Result<(), String> {
    let sessions = app.state::<PtySessions>();
    let map = sessions.0.lock().unwrap();
    let session = map
        .get(&session_id)
        .ok_or_else(|| "Session not found".to_string())?;
    session
        .master
        .resize(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|e| format!("Resize failed: {e}"))?;
    // Mark where in the stream the new grid starts. Read the position under
    // the replay lock so the mark lands on a chunk boundary of the buffer.
    let seq = session
        .output
        .lock()
        .map(|_replay| session.produced.load(std::sync::atomic::Ordering::SeqCst))
        .unwrap_or_else(|_| session.produced.load(std::sync::atomic::Ordering::SeqCst));
    if let Ok(mut marks) = session.grid_marks.lock() {
        push_grid_mark(&mut marks, GridMark { seq, cols, rows });
    }
    Ok(())
}

/// One live PTY, as the shell sees it from outside.
///
/// WHY THIS EXISTS (reported 2026-08-19: "I minimised for ten minutes and my
/// coding session was gone").
///
/// It was not gone. The PTY was still running — a `claude` process under
/// `/bin/zsh -l`, an hour old, owned by this process. What died was the
/// FRONTEND's memory of its id. `TerminalManager` kept its tab list in a
/// module-level variable, which survives a React unmount but not a
/// re-evaluation of the JS realm — and a WKWebView whose window is fully
/// occluded for minutes is exactly when macOS reclaims the WebContent process
/// and the page comes back freshly evaluated. With the id gone the manager
/// opened a new tab, `Terminal` saw no session and spawned a second shell over
/// the first, and an hour of work looked lost.
///
/// The registry has always been the real source of truth; nothing could ask it
/// anything. This is the missing question. `browser.rs` learned the same lesson
/// for native webviews (`reap_orphan_browsers`, "the React shell's memory of
/// which webview_ids exist dies with the page") — the terminal needs the
/// opposite operation: adopt, not reap, because a shell holds work and a
/// webview holds a URL.
#[derive(Clone, Serialize)]
pub struct PtySessionInfo {
    pub session_id: String,
    /// Directory the shell was started in.
    pub cwd: String,
    /// RFC 3339, so the client can order oldest-first.
    pub started_at: String,
    /// False once the child has exited. A dead session is still listed — the
    /// client shows its scrollback rather than pretending it never happened —
    /// but it is never adopted as a live tab.
    pub alive: bool,
    /// Bytes the session has produced. Zero means a shell that has printed
    /// nothing at all, which is the one kind safe to ignore.
    pub produced: u64,
}

/// Every PTY this process owns, live or exited.
///
/// Ordered oldest-first so a reconciling client restores the session the user
/// has had open longest as the first tab.
#[tauri::command]
pub async fn list_pty_sessions(app: AppHandle) -> Result<Vec<PtySessionInfo>, String> {
    let sessions = app.state::<PtySessions>();
    let mut map = sessions.0.lock().unwrap();
    let mut out: Vec<PtySessionInfo> = map
        .iter_mut()
        .map(|(id, session)| {
            // `try_wait` needs &mut and does not block; a child that has not
            // exited reports None, which is the answer we want.
            let alive = !matches!(session.child.try_wait(), Ok(Some(_)));
            PtySessionInfo {
                session_id: id.clone(),
                cwd: session.cwd.clone(),
                started_at: session.started_at.clone(),
                alive,
                produced: session.produced.load(std::sync::atomic::Ordering::SeqCst),
            }
        })
        .collect();
    out.sort_by(|a, b| {
        a.started_at
            .cmp(&b.started_at)
            .then_with(|| a.session_id.cmp(&b.session_id))
    });
    Ok(out)
}

#[tauri::command]
pub async fn kill_pty(app: AppHandle, session_id: String) -> Result<(), String> {
    let sessions = app.state::<PtySessions>();
    let mut map = sessions.0.lock().unwrap();
    if let Some(mut session) = map.remove(&session_id) {
        let _ = session.child.kill();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mark(seq: u64, cols: u16, rows: u16) -> GridMark {
        GridMark { seq, cols, rows }
    }

    #[test]
    fn grid_marks_skip_same_size_resizes_and_stay_bounded() {
        let mut marks = vec![mark(0, 80, 24)];
        push_grid_mark(&mut marks, mark(10, 80, 24));
        assert_eq!(marks, vec![mark(0, 80, 24)]);
        push_grid_mark(&mut marks, mark(20, 90, 30));
        assert_eq!(marks.last(), Some(&mark(20, 90, 30)));
        for i in 0..(MAX_GRID_MARKS as u64 * 2) {
            push_grid_mark(&mut marks, mark(100 + i, 40 + (i % 2) as u16, 24));
        }
        assert_eq!(marks.len(), MAX_GRID_MARKS);
    }

    #[test]
    fn a_replay_window_gets_the_grid_in_force_at_its_start_plus_changes_inside() {
        let marks = [
            mark(0, 46, 30),
            mark(40, 90, 30),
            mark(120, 90, 24),
            mark(200, 160, 45),
        ];
        // Window (100, 200]: 90x30 was in force at 100; 90x24 starts inside;
        // the mark AT the end applies to no byte in the window.
        assert_eq!(
            grid_marks_for_window(&marks, 100, 200),
            vec![mark(40, 90, 30), mark(120, 90, 24)]
        );
        // A mark exactly at the start is the one in force.
        assert_eq!(
            grid_marks_for_window(&marks, 40, 60),
            vec![mark(40, 90, 30)]
        );
        assert_eq!(grid_marks_for_window(&[], 0, 10), vec![]);
    }

    #[test]
    fn a_command_gets_its_own_output_and_nothing_from_before_or_after() {
        // The replay holds the stream positions 90 to 100.
        let between = |start, end| output_between("0123456789", 100, start, end);
        assert_eq!(between(92, 96), "2345");
        assert_eq!(between(90, 100), "0123456789");
        assert_eq!(between(94, 94), "", "it printed nothing");
        // What came before 90 has rolled out.
        assert_eq!(between(20, 96), "012345");
        assert_eq!(between(20, 90), "");
        assert_eq!(between(20, 40), "");
        // Positions that no command has. They too must not give foreign output.
        assert_eq!(between(96, 92), "");
        assert_eq!(between(104, 108), "");
        assert_eq!(output_between("ü", 2, 1, 2), "", "cuts a character");
    }

    #[test]
    fn panels_hear_of_the_end_of_a_known_command_unless_a_short_one_was_not_found() {
        let command = shell_marks::ShellCommand {
            number: 3,
            text: Some("claude".to_string()),
            folder: "/w/app".to_string(),
            start: 40,
            started_at: std::time::Instant::now(),
        };
        let heard = |command: &shell_marks::ShellCommand, exit_code, duration| {
            let event = CommandEvent::Ended {
                command: command.clone(),
                end: 70,
                exit_code,
                duration,
            };
            ended_payload("pty-1", &event)
        };
        let long = shell_marks::REPORT_RUNNING_AFTER;
        let short = long / 2;

        assert!(ended_payload("pty-1", &CommandEvent::Started(command.clone())).is_none());
        assert!(heard(&command, shell_marks::COMMAND_NOT_FOUND, short).is_none());
        assert!(heard(&command, shell_marks::COMMAND_NOT_FOUND, long).is_some());
        let ended = heard(&command, 1, short).expect("every other status counts");
        assert_eq!(
            serde_json::to_value(ended).unwrap(),
            serde_json::json!({
                "session_id": "pty-1",
                "number": 3,
                "command": "claude",
                "folder": "/w/app",
                "exit_code": 1,
                "start": 40,
                "end": 70,
                "duration_ms": short.as_millis() as u64,
            })
        );
        let unknown = shell_marks::ShellCommand {
            text: None,
            ..command
        };
        assert!(heard(&unknown, 0, long).is_none(), "zsh did not know it");
    }

    #[test]
    fn a_finished_command_is_claimed_once_and_the_oldest_are_dropped_first() {
        let ended = |number: u64, command: &str| PtyCommandEndedPayload {
            session_id: "pty-1".to_string(),
            number,
            command: command.to_string(),
            folder: "/w".to_string(),
            exit_code: 0,
            start: 0,
            end: 0,
            duration_ms: 0,
        };
        let numbers = |kept: &[PtyCommandEndedPayload]| -> Vec<u64> {
            kept.iter().map(|c| c.number).collect()
        };
        let count = MAX_UNCLAIMED as u64;
        let mut unclaimed = Vec::new();
        for number in 0..count + 8 {
            keep_unclaimed(&mut unclaimed, ended(number, "ls"));
        }
        assert_eq!(
            numbers(&unclaimed),
            (8..count + 8).collect::<Vec<u64>>(),
            "too many"
        );

        // Leaves room for one `ls`.
        let long = "x".repeat(MAX_UNCLAIMED_BYTES - 2);
        keep_unclaimed(&mut unclaimed, ended(count + 8, &long));
        assert_eq!(numbers(&unclaimed), [count + 7, count + 8], "too much text");

        let first = claim(&mut unclaimed, count + 7).map(|c| c.number);
        assert_eq!(first, Some(count + 7));
        assert!(claim(&mut unclaimed, count + 7).is_none(), "claimed twice");
        assert!(claim(&mut unclaimed, 0).is_none(), "was dropped");
        assert_eq!(numbers(&unclaimed), [count + 8]);
    }

    #[test]
    fn split_utf8_box_glyphs_survive_every_read_boundary() {
        let frame = "┌─┬─┐\n└─┴─┘";
        for split in 1..frame.len() {
            let mut carry = Vec::new();
            let mut decoded = decode_pty_chunk(&mut carry, &frame.as_bytes()[..split], false);
            decoded.push_str(&decode_pty_chunk(
                &mut carry,
                &frame.as_bytes()[split..],
                false,
            ));
            decoded.push_str(&decode_pty_chunk(&mut carry, &[], true));
            assert_eq!(decoded, frame, "UTF-8 split at byte {split}");
            assert!(!decoded.contains('�'));
        }
    }

    #[test]
    fn incomplete_final_utf8_degrades_only_when_the_stream_ends() {
        let bytes = "┘".as_bytes();
        let mut carry = Vec::new();
        assert_eq!(decode_pty_chunk(&mut carry, &bytes[..2], false), "");
        assert_eq!(carry, bytes[..2]);
        assert_eq!(decode_pty_chunk(&mut carry, &[], true), "�");
    }

    #[test]
    fn coalesce_merges_queued_data_in_order() {
        let (tx, rx) = mpsc::channel();
        tx.send(TeeFrame::Data("b".to_string())).unwrap();
        tx.send(TeeFrame::Data("c".to_string())).unwrap();
        let (data, eof) = coalesce_frames(TeeFrame::Data("a".to_string()), &rx, 1024);
        assert_eq!(data, "abc");
        assert!(!eof);
    }

    #[test]
    fn coalesce_stops_at_eof_and_reports_it() {
        let (tx, rx) = mpsc::channel();
        tx.send(TeeFrame::Eof).unwrap();
        tx.send(TeeFrame::Data("late".to_string())).unwrap();
        let (data, eof) = coalesce_frames(TeeFrame::Data("a".to_string()), &rx, 1024);
        assert_eq!(data, "a");
        assert!(eof, "eof frame must terminate the batch");
        // The late frame stays queued (it is dead data after eof — the
        // forwarder exits after posting the eof batch).
    }

    #[test]
    fn coalesce_respects_byte_cap() {
        let (tx, rx) = mpsc::channel();
        tx.send(TeeFrame::Data("y".repeat(10))).unwrap();
        tx.send(TeeFrame::Data("z".repeat(10))).unwrap();
        let (data, eof) = coalesce_frames(TeeFrame::Data("x".repeat(10)), &rx, 15);
        // First append crosses the cap, second stays queued for the next POST.
        assert_eq!(data.len(), 20);
        assert!(!eof);
        let (rest, _) = coalesce_frames(rx.recv().unwrap(), &rx, 15);
        assert_eq!(rest, "z".repeat(10));
    }

    #[test]
    fn eof_first_frame_posts_empty_final_batch() {
        let (_tx, rx) = mpsc::channel::<TeeFrame>();
        let (data, eof) = coalesce_frames(TeeFrame::Eof, &rx, 1024);
        assert_eq!(data, "");
        assert!(eof);
    }

    #[test]
    fn bundled_bin_dir_is_appended_not_prepended() {
        let path = path_with_bundled_bin_last(
            "/usr/bin:/bin:/Users/dev/.local/bin",
            "/Applications/Permagent.app/Contents/MacOS",
        );
        assert_eq!(
            path, "/usr/bin:/bin:/Users/dev/.local/bin:/Applications/Permagent.app/Contents/MacOS",
            "the bundle is the FALLBACK. A user who installed their own CLI \
             into ~/.local/bin must keep resolving to theirs; prepending would \
             silently replace it with whatever version this build shipped."
        );
    }

    #[test]
    fn bundled_bin_dir_is_not_added_twice() {
        let dir = "/Applications/Permagent.app/Contents/MacOS";
        assert_eq!(
            path_with_bundled_bin_last(&format!("/usr/bin:{dir}"), dir),
            format!("/usr/bin:{dir}")
        );
    }

    #[test]
    fn empty_inputs_degrade_to_the_other_side() {
        assert_eq!(path_with_bundled_bin_last("", "/a"), "/a");
        assert_eq!(path_with_bundled_bin_last("/a", ""), "/a");
    }

    #[test]
    fn pty_strips_no_color_and_forces_truecolor() {
        let src = include_str!("terminal.rs");
        assert!(
            src.contains("env_remove(\"NO_COLOR\")"),
            "inherited NO_COLOR is what turned Claude's orange ✻ and Cursor's \
             palette into the default fg"
        );
        assert!(src.contains("FORCE_COLOR"));
        assert!(src.contains("COLORTERM"));
        assert!(src.contains("truecolor"));
    }

    // ── Build-tab launcher guard ────────────────────────────────────────────
    //
    // The class of defect: a control that points at something that isn't
    // there. The Build tab's "Permagent" button ran
    // `permagent run --recipe permagent-coding --interactive` from the day it
    // was added, and no build ever produced a `permagent` binary for the
    // bundle — Contents/MacOS/ held permagent-app and permagentd only. It
    // worked on exactly one machine, because a hand-built CLI happened to sit
    // on that user's PATH, and was broken for every clean install.
    //
    // Nothing in the type system connects a button's command string to what
    // the bundler stages, so this guard reads both real artefacts: the button
    // definitions in ProjectChip.tsx, and `bundle.externalBin` in
    // tauri.conf.json (the sidecars Tauri places in Contents/MacOS — the same
    // directory `bundled_bin_dir` puts on the terminal's PATH above).
    //
    // `include_str!` on purpose rather than a runtime read: it resolves at
    // compile time relative to this file, so moving or renaming either
    // artefact is a build error rather than a guard that silently stops
    // guarding.

    const PROJECT_CHIP_TSX: &str =
        include_str!("../../../command-center/src/components/build/ProjectChip.tsx");
    const TAURI_CONF_JSON: &str = include_str!("../tauri.conf.json");

    /// CLIs the user installs themselves. Each entry is a decision: we do not
    /// ship these, the button is expected to fail with "command not found"
    /// until the user installs it, and its tooltip says how.
    const USER_INSTALLED_CLIS: &[&str] = &["claude", "codex", "cursor-agent"];

    /// Every command string handed to `onLaunch` in ProjectChip.tsx.
    fn build_tab_launch_commands() -> Vec<String> {
        const CALL: &str = "onLaunch(project, ";
        const FORWARDER_ARG: &str = "agent)";
        let mut out = Vec::new();
        let mut rest = PROJECT_CHIP_TSX;
        while let Some(at) = rest.find(CALL) {
            rest = &rest[at + CALL.len()..];
            // The one call that does not name a command is the component's
            // own forwarder, `onLaunch(project, agent)`, which re-emits what a
            // button below already passed literally. Anything else non-literal
            // is a launcher this guard cannot check — fail rather than skip it.
            if rest.starts_with(FORWARDER_ARG) {
                continue;
            }
            let quote = match rest.chars().next() {
                Some(q @ ('\'' | '"' | '`')) => q,
                _ => panic!(
                    "ProjectChip.tsx passes a non-literal command to onLaunch: \
                     `{}`. Every Build-tab launcher must name its executable \
                     literally so this guard can check that it is shipped.",
                    rest.chars().take(40).collect::<String>()
                ),
            };
            rest = &rest[quote.len_utf8()..];
            let end = rest
                .find(quote)
                .expect("unterminated command string literal in ProjectChip.tsx");
            out.push(rest[..end].to_string());
            rest = &rest[end..];
        }
        out
    }

    /// Executables Tauri stages into `Contents/MacOS` (`bundle.externalBin`,
    /// minus the target triple the bundler strips).
    fn bundled_executables() -> Vec<String> {
        let conf: serde_json::Value =
            serde_json::from_str(TAURI_CONF_JSON).expect("tauri.conf.json must be valid JSON");
        conf["bundle"]["externalBin"]
            .as_array()
            .expect("bundle.externalBin must be an array")
            .iter()
            .map(|v| {
                v.as_str()
                    .expect("externalBin entries are strings")
                    .rsplit('/')
                    .next()
                    .unwrap()
                    .to_string()
            })
            .collect()
    }

    #[test]
    fn every_build_tab_launcher_is_shipped_or_user_installed() {
        let commands = build_tab_launch_commands();
        assert!(
            commands.len() >= 4,
            "expected the Build tab's launch buttons to be found in \
             ProjectChip.tsx, got {commands:?}. If the buttons moved, point \
             this guard at their new home — do not delete it."
        );
        let bundled = bundled_executables();
        for command in &commands {
            let program = command
                .split_whitespace()
                .next()
                .expect("a launch command names a program");
            assert!(
                USER_INSTALLED_CLIS.contains(&program) || bundled.iter().any(|b| b == program),
                "The Build tab offers to launch `{program}` (from `{command}`), \
                 but nothing ships it: it is not in tauri.conf.json's \
                 bundle.externalBin {bundled:?}, and it is not one of the \
                 third-party CLIs the user installs themselves \
                 {USER_INSTALLED_CLIS:?}. On a clean install that button does \
                 nothing but print `command not found`. Either add the binary \
                 to the bundle (see scripts/copy-cli.sh and build:cli in \
                 package.json) or add it to USER_INSTALLED_CLIS with a tooltip \
                 telling the user how to install it."
            );
        }
    }

    /// The specific regression, pinned: dropping the CLI from the bundle
    /// while leaving the button in place is what shipped before.
    #[test]
    fn the_permagent_cli_is_bundled_because_a_button_launches_it() {
        let bundled = bundled_executables();
        assert!(
            bundled.iter().any(|b| b == "permagent"),
            "bundle.externalBin must stage the `permagent` CLI — the Build \
             tab's Permagent button runs it. Found: {bundled:?}"
        );
    }
}
