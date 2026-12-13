//! Per-run shell tool call timing and timeout observability.
//!
//! Each invocation appends two JSON lines to `<state root>/logs/shell_calls.jsonl`
//! (same directory as `llm_request.*.jsonl`, not rotated): an `event:"start"`
//! line before the command is spawned and an `event:"end"` line when it
//! returns, joined by `call_id`. A call killed with the process leaves a start
//! with no end, so the longest call of a run is never silently missing.
//! Pre-2026-10-13 files hold one un-tagged line per call (the end shape
//! without `event`/`call_id`); readers must keep accepting them. A summary
//! line is printed on the harness receipt at exit and mirrored into the
//! receipts sidecar when configured.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

use crate::config::paths::Paths;

pub const LOG_FILE: &str = "shell_calls.jsonl";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TimeoutSource {
    Caller,
    DefaultCap,
    None,
}

#[derive(Debug, Clone, Serialize)]
pub struct ShellCallRecord {
    pub elapsed_ms: u64,
    pub timed_out: bool,
    pub timeout_source: TimeoutSource,
    pub timeout_secs: Option<u64>,
    pub exit_code: Option<i32>,
    pub command_prefix: String,
}

/// Identifies one shell call across its start and end lines. Empty when
/// receipts are inactive (nothing was written, so there is nothing to join).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallId(Option<String>);

#[derive(Serialize)]
struct StartLine<'a> {
    event: &'static str,
    call_id: &'a str,
    started_at: u64,
    command_prefix: String,
    timeout_source: TimeoutSource,
    timeout_secs: Option<u64>,
}

#[derive(Serialize)]
struct EndLine<'a> {
    event: &'static str,
    call_id: &'a str,
    ended_at: u64,
    #[serde(flatten)]
    record: &'a ShellCallRecord,
}

struct Summary {
    count: AtomicU64,
    over_60s: AtomicU64,
    over_300s: AtomicU64,
    max_ms: AtomicU64,
    timed_out: AtomicU64,
    default_cap_hits: AtomicU64,
}

impl Summary {
    const fn new() -> Self {
        Self {
            count: AtomicU64::new(0),
            over_60s: AtomicU64::new(0),
            over_300s: AtomicU64::new(0),
            max_ms: AtomicU64::new(0),
            timed_out: AtomicU64::new(0),
            default_cap_hits: AtomicU64::new(0),
        }
    }

    fn record(&self, entry: &ShellCallRecord) {
        self.count.fetch_add(1, Ordering::Relaxed);
        if entry.elapsed_ms > 60_000 {
            self.over_60s.fetch_add(1, Ordering::Relaxed);
        }
        if entry.elapsed_ms > 300_000 {
            self.over_300s.fetch_add(1, Ordering::Relaxed);
        }
        self.max_ms.fetch_max(entry.elapsed_ms, Ordering::Relaxed);
        if entry.timed_out {
            self.timed_out.fetch_add(1, Ordering::Relaxed);
            if entry.timeout_source == TimeoutSource::DefaultCap {
                self.default_cap_hits.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    fn reset(&self) {
        self.count.store(0, Ordering::Relaxed);
        self.over_60s.store(0, Ordering::Relaxed);
        self.over_300s.store(0, Ordering::Relaxed);
        self.max_ms.store(0, Ordering::Relaxed);
        self.timed_out.store(0, Ordering::Relaxed);
        self.default_cap_hits.store(0, Ordering::Relaxed);
    }

    fn receipt_line(&self, started: u64, unfinished: u64) -> String {
        format!(
            "receipt shell_calls n={} started={} unfinished={} over_60s={} over_300s={} \
             max_ms={} timed_out={} default_cap_hits={}",
            self.count.load(Ordering::Relaxed),
            started,
            unfinished,
            self.over_60s.load(Ordering::Relaxed),
            self.over_300s.load(Ordering::Relaxed),
            self.max_ms.load(Ordering::Relaxed),
            self.timed_out.load(Ordering::Relaxed),
            self.default_cap_hits.load(Ordering::Relaxed),
        )
    }
}

static SUMMARY: LazyLock<Summary> = LazyLock::new(Summary::new);
static WRITE_LOCK: Mutex<()> = Mutex::new(());
static NEXT_CALL: AtomicU64 = AtomicU64::new(1);
/// Byte length of the log when this run's summary was reset: the file is
/// append-only for the session, so the receipt only counts lines after it.
static RUN_START_OFFSET: AtomicU64 = AtomicU64::new(0);

/// Resolve which timeout limit applied for this invocation.
pub fn timeout_source(
    caller_timeout_secs: Option<u64>,
    effective_timeout_secs: Option<u64>,
) -> (TimeoutSource, Option<u64>) {
    if caller_timeout_secs.filter(|v| *v > 0).is_some() {
        return (TimeoutSource::Caller, caller_timeout_secs);
    }
    if effective_timeout_secs.filter(|v| *v > 0).is_some() {
        return (TimeoutSource::DefaultCap, effective_timeout_secs);
    }
    (TimeoutSource::None, None)
}

/// First ~120 characters of the command, with `NAME=value` assignments redacted.
pub fn command_prefix(command: &str) -> String {
    let mut out = String::new();
    for word in command.split_whitespace() {
        if out.len() >= 120 {
            break;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        if let Some((key, _value)) = word.split_once('=') {
            if looks_like_env_assignment(key, word) {
                out.push_str(key);
                out.push_str("=<redacted>");
                continue;
            }
        }
        let remaining = 120 - out.len();
        if word.len() <= remaining {
            out.push_str(word);
        } else {
            let end = word
                .char_indices()
                .take_while(|(i, c)| i + c.len_utf8() <= remaining)
                .last()
                .map_or(0, |(i, c)| i + c.len_utf8());
            out.push_str(word.get(..end).unwrap_or(""));
            break;
        }
    }
    out
}

fn looks_like_env_assignment(key: &str, word: &str) -> bool {
    if key.is_empty() || word.starts_with('-') {
        return false;
    }
    key.chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

pub fn log_path() -> PathBuf {
    Paths::in_state_dir("logs").join(LOG_FILE)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Write the start line for a shell call, before the command is spawned.
/// Never fails the caller. Only headless harness runs (receipts active)
/// record: an interactive app session would otherwise grow an unrotated file
/// forever.
pub fn begin(command: &str, timeout_source: TimeoutSource, timeout_secs: Option<u64>) -> CallId {
    if !crate::receipts::is_active() {
        return CallId(None);
    }
    let id = format!(
        "{}-{}",
        std::process::id(),
        NEXT_CALL.fetch_add(1, Ordering::Relaxed)
    );
    append_jsonl(
        &log_path(),
        &StartLine {
            event: "start",
            call_id: &id,
            started_at: now_ms(),
            command_prefix: command_prefix(command),
            timeout_source,
            timeout_secs,
        },
    );
    CallId(Some(id))
}

/// Write the end line for a call opened by [`begin`] and update the run
/// summary. Never fails the caller.
pub fn end(call_id: CallId, entry: ShellCallRecord) {
    let Some(id) = call_id.0 else {
        return;
    };
    if !crate::receipts::is_active() {
        return;
    }
    SUMMARY.record(&entry);
    append_jsonl(
        &log_path(),
        &EndLine {
            event: "end",
            call_id: &id,
            ended_at: now_ms(),
            record: &entry,
        },
    );
    crate::receipts::write_sidecar();
}

/// Compatibility for callers that only know the outcome: writes a start and
/// an end back to back.
pub fn record(entry: ShellCallRecord) {
    let id = begin(
        &entry.command_prefix,
        entry.timeout_source,
        entry.timeout_secs,
    );
    end(id, entry);
}

/// Reset per-run summary counters (the jsonl file is append-only for the session).
pub fn reset_run_summary() {
    SUMMARY.reset();
    let len = std::fs::metadata(log_path()).map(|m| m.len()).unwrap_or(0);
    RUN_START_OFFSET.store(len, Ordering::Relaxed);
}

/// Count `(starts, starts without a matching end)` in JSONL text. Lines
/// without an `event` (the old single-line format) and unparseable lines are
/// ignored: they are neither starts nor unfinished.
fn count_starts(text: &str) -> (u64, u64) {
    let mut open: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut ended_early: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut starts = 0u64;
    for line in text.lines() {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let Some(id) = value.get("call_id").and_then(|v| v.as_str()) else {
            continue;
        };
        match value.get("event").and_then(|v| v.as_str()) {
            Some("start") => {
                starts += 1;
                if !ended_early.remove(id) {
                    open.insert(id.to_string());
                }
            }
            Some("end") if !open.remove(id) => {
                ended_early.insert(id.to_string());
            }
            _ => {}
        }
    }
    (starts, open.len() as u64)
}

/// Read the log from `offset` and count starts and unfinished calls. A missing
/// or unreadable file counts as zero.
fn file_counts(path: &Path, offset: u64) -> (u64, u64) {
    let Ok(bytes) = std::fs::read(path) else {
        return (0, 0);
    };
    let from = if offset as usize <= bytes.len() {
        offset as usize
    } else {
        0
    };
    count_starts(&String::from_utf8_lossy(&bytes[from..]))
}

/// Stable harness receipt line for this run's shell calls. `started` and
/// `unfinished` come from the file, not memory, so a crash cannot lose them.
pub fn receipt_line() -> String {
    let (started, unfinished) = file_counts(&log_path(), RUN_START_OFFSET.load(Ordering::Relaxed));
    SUMMARY.receipt_line(started, unfinished)
}

fn append_jsonl<T: Serialize>(path: &Path, entry: &T) {
    let _guard = WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let result = (|| -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let line = serde_json::to_string(entry).map_err(std::io::Error::other)?;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?;
        writeln!(file, "{line}")
    })();
    if let Err(e) = result {
        tracing::warn!(
            target: "permagentd::brain",
            "shell_call_log: could not append {}: {e}",
            path.display()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn command_prefix_redacts_env_and_truncates() {
        let long = "x".repeat(200);
        let prefix = command_prefix(&format!("SECRET_TOKEN=abc123 run {long}"));
        assert!(prefix.contains("SECRET_TOKEN=<redacted>"));
        assert!(!prefix.contains("abc123"));
        assert!(prefix.len() <= 120);
    }

    #[test]
    fn timeout_source_distinguishes_caller_and_default_cap() {
        assert_eq!(
            timeout_source(Some(30), Some(30)),
            (TimeoutSource::Caller, Some(30))
        );
        assert_eq!(
            timeout_source(None, Some(600)),
            (TimeoutSource::DefaultCap, Some(600))
        );
        assert_eq!(timeout_source(None, None), (TimeoutSource::None, None));
    }

    #[test]
    fn receipt_line_format_is_stable() {
        // A local summary: the process-wide one is shared with every shell test.
        let summary = Summary::new();
        summary.record(&ShellCallRecord {
            elapsed_ms: 90_000,
            timed_out: false,
            timeout_source: TimeoutSource::None,
            timeout_secs: None,
            exit_code: Some(0),
            command_prefix: "echo hi".into(),
        });
        summary.record(&ShellCallRecord {
            elapsed_ms: 400_000,
            timed_out: true,
            timeout_source: TimeoutSource::DefaultCap,
            timeout_secs: Some(300),
            exit_code: None,
            command_prefix: "sleep 999".into(),
        });
        assert_eq!(
            summary.receipt_line(3, 1),
            "receipt shell_calls n=2 started=3 unfinished=1 over_60s=2 over_300s=1 \
             max_ms=400000 timed_out=1 default_cap_hits=1"
        );
        summary.reset();
        assert_eq!(
            summary.receipt_line(0, 0),
            "receipt shell_calls n=0 started=0 unfinished=0 over_60s=0 over_300s=0 max_ms=0 \
             timed_out=0 default_cap_hits=0"
        );
    }

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("shell-call-log-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join(LOG_FILE)
    }

    fn sample_end() -> ShellCallRecord {
        ShellCallRecord {
            elapsed_ms: 7,
            timed_out: false,
            timeout_source: TimeoutSource::None,
            timeout_secs: None,
            exit_code: Some(0),
            command_prefix: "echo hi".into(),
        }
    }

    #[test]
    fn start_and_end_lines_share_a_call_id() {
        let path = scratch("link");
        let record = sample_end();
        append_jsonl(
            &path,
            &StartLine {
                event: "start",
                call_id: "9-1",
                started_at: 1,
                command_prefix: "echo hi".into(),
                timeout_source: TimeoutSource::Caller,
                timeout_secs: Some(5),
            },
        );
        append_jsonl(
            &path,
            &EndLine {
                event: "end",
                call_id: "9-1",
                ended_at: 2,
                record: &record,
            },
        );
        let text = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<serde_json::Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines[0]["event"], "start");
        assert_eq!(lines[1]["event"], "end");
        assert_eq!(lines[0]["call_id"], lines[1]["call_id"]);
        assert_eq!(lines[0]["timeout_source"], "caller");
        assert_eq!(lines[1]["elapsed_ms"], 7);
        assert_eq!(lines[1]["exit_code"], 0);
        assert_eq!(file_counts(&path, 0), (1, 0));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn unmatched_start_is_counted_unfinished_and_old_lines_are_ignored() {
        let path = scratch("unfinished");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let old = r#"{"elapsed_ms":5,"timed_out":false,"timeout_source":"none","timeout_secs":null,"exit_code":0,"command_prefix":"ls"}"#;
        let text = format!(
            "{old}\n\
             {{\"event\":\"start\",\"call_id\":\"1-1\",\"started_at\":1}}\n\
             {{\"event\":\"start\",\"call_id\":\"1-2\",\"started_at\":2}}\n\
             {{\"event\":\"end\",\"call_id\":\"1-1\",\"ended_at\":3}}\n\
             not json\n"
        );
        std::fs::write(&path, &text).unwrap();
        assert_eq!(file_counts(&path, 0), (2, 1));
        // An offset past the first (old) line skips it without changing the counts.
        assert_eq!(file_counts(&path, old.len() as u64 + 1), (2, 1));
        // A missing file counts as zero.
        assert_eq!(file_counts(&path.with_extension("missing"), 0), (0, 0));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn begin_and_end_are_inert_when_receipts_are_inactive() {
        // Receipts are never activated in unit tests that do not call
        // receipts::activate, so nothing may be written or counted.
        if crate::receipts::is_active() {
            return;
        }
        let id = begin("echo hi", TimeoutSource::None, None);
        assert_eq!(id, CallId(None));
        end(id, sample_end());
    }

    #[test]
    fn append_writes_json_with_timeout_fields() {
        let dir = std::env::temp_dir().join(format!("shell-call-log-{}", std::process::id()));
        let path = dir.join(LOG_FILE);
        let _ = std::fs::remove_dir_all(&dir);
        append_jsonl(
            &path,
            &ShellCallRecord {
                elapsed_ms: 42,
                timed_out: true,
                timeout_source: TimeoutSource::Caller,
                timeout_secs: Some(1),
                exit_code: None,
                command_prefix: "sleep 5".into(),
            },
        );
        let text = std::fs::read_to_string(&path).unwrap();
        let value: serde_json::Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
        assert_eq!(value["elapsed_ms"], 42);
        assert_eq!(value["timed_out"], true);
        assert_eq!(value["timeout_source"], "caller");
        assert_eq!(value["timeout_secs"], 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
