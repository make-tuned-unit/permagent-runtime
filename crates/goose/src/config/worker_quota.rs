//! Local-first usage/quota probing for external coding-harness CLIs
//! (`codex`, `claude_code`, `cursor`, `antigravity`, etc.).
//!
//! Reads documented local session logs (`~/.codex/sessions/**/*.jsonl`,
//! `~/.claude/projects/**/*.jsonl`) combined with Permagent's own 24-hour
//! dispatch counts. Never makes network requests, never reads credentials or
//! auth files, and never blocks startup.
//!
//! What each tool really tells us:
//! * Codex writes `rate_limits` readings (percent used per window, with the
//!   window length and reset time) and, when it runs out, a `task_complete`
//!   event whose error is `usage_limit_exceeded`. A later error-free
//!   `task_complete` (or usable credits) means it works again.
//! * Claude Code does not log its limit at all, only token usage and the odd
//!   rate-limit error line. We report tokens and never invent a percentage.
//!
//! Cost: these logs run to hundreds of MB. The Claude reader therefore keeps a
//! per-file cache with a byte offset and parses only newly appended complete
//! lines on refresh; the whole-window read happens once per file.

use chrono::{DateTime, Duration, Local, NaiveDateTime, TimeZone, Utc};
use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt::Display;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::SystemTime;

/// Health status of a worker's usage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaStatus {
    Ok,
    NearLimit,
    RateLimited,
    /// The tool has told us it is out of usage (until a reset time, when known).
    OutOfUsage,
    Unknown,
}

impl QuotaStatus {
    /// Penalty rank for routing: `Ok`/`Unknown` (0) < `NearLimit` (1) < `RateLimited` (2)
    /// < `OutOfUsage` (3). Out-of-usage workers are additionally skipped outright by
    /// the selector whenever another eligible worker exists.
    pub fn routing_penalty(self) -> u8 {
        match self {
            Self::Ok | Self::Unknown => 0,
            Self::NearLimit => 1,
            Self::RateLimited => 2,
            Self::OutOfUsage => 3,
        }
    }
}

/// Whether the reading behind a quota was actually made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadState {
    /// Read (the figures, or their honest absence, are what the logs say).
    #[default]
    Read,
    /// The first reading has not finished yet.
    Checking,
    /// The logs exist but could not be read.
    Unreadable,
}

impl ReadState {
    fn is_read(&self) -> bool {
        *self == ReadState::Read
    }
}

/// One rate-limit window as the tool reported it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuotaWindow {
    /// Plain label derived from the window length: "5-hour", "weekly", "3-day"...
    pub label: String,
    /// Window length in minutes, when the record carried it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_minutes: Option<u64>,
    /// Percent used (`0.0..=100.0`).
    pub used_percent: f64,
    /// Percent left (`0.0..=100.0`).
    pub left_percent: f64,
    /// ISO-8601 UTC time this window resets, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<String>,
}

/// Normalized usage/quota snapshot for a single worker.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkerQuota {
    pub worker_key: String,
    /// Windows the tool reported (real labels, used/left, reset). Empty when the
    /// tool reports none or when every reported window has already reset.
    #[serde(default)]
    pub windows: Vec<QuotaWindow>,
    /// When usage returns (out of usage) or the soonest window reset otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<String>,
    /// ISO-8601 UTC time of the log record this reading came from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_at: Option<String>,
    /// Rolling 5-hour token volume from local session logs, when exact % limit isn't exposed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens_5h: Option<u64>,
    /// `tokens_5h` is a floor: the scan hit its size cap before the 5-hour mark.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tokens_5h_at_least: bool,
    /// The plan's own allowance is used up but purchased credits are carrying the work.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub using_credits: bool,
    /// Number of Permagent goal dispatches to this worker in the last 24 hours.
    pub dispatches_24h: usize,
    pub status: QuotaStatus,
    /// `Checking` until the first reading completes; `Unreadable` when the logs
    /// could not be read. Never a quiet "no usage".
    #[serde(default, skip_serializing_if = "ReadState::is_read")]
    pub read_state: ReadState,
    /// Provenance of the reading (e.g. `codex_sessions`, `claude_sessions`, `permagent_dispatches`).
    pub source: String,
    /// Concise human- and agent-readable summary of current headroom.
    pub summary: String,
}

impl WorkerQuota {
    /// Utilization bucket (0..=100) of the most constrained window, for tie-breaking
    /// between equal-tier workers.
    pub fn headroom_bucket(&self) -> Option<u8> {
        self.windows
            .iter()
            .map(|w| w.used_percent)
            .fold(None, |acc: Option<f64>, p| {
                Some(acc.map_or(p, |a| a.max(p)))
            })
            .map(|pct| {
                let clamped = pct.clamp(0.0, 100.0);
                // Bucket in 10% steps so tiny 1–2% differences still balance on 24h dispatches.
                ((clamped / 10.0).floor() as u8).min(10)
            })
    }

    /// The tool is known to be out of usage right now.
    pub fn is_out_of_usage(&self) -> bool {
        self.status == QuotaStatus::OutOfUsage
    }

    /// Reset time as a UTC instant, when known.
    pub fn resets_at_utc(&self) -> Option<DateTime<Utc>> {
        self.resets_at.as_deref().and_then(parse_rfc3339_utc)
    }

    /// Human sentence for refusals: "out of usage until Mon, Dec 21, 7:00 PM".
    pub fn out_of_usage_sentence(&self) -> String {
        match self.resets_at_utc() {
            Some(t) => format!("out of usage until {}", format_local_time(t)),
            None => "out of usage (reset time unknown)".to_string(),
        }
    }

    /// Set the dispatch count and its summary fragment. The log readers build
    /// their figures without it so one scan can serve every caller's own count.
    fn with_dispatches(mut self, n: usize) -> Self {
        self.dispatches_24h = n;
        if self.source == "permagent_dispatches" {
            self.summary = dispatch_only_summary(n);
        } else if self.read_state != ReadState::Read {
            // Nothing was read, so there is nothing to add a count to.
        } else if n > 0 {
            self.summary = format!("{} · {n} dispatches (24h)", self.summary);
        }
        self
    }
}

// ── adapters: which log format a worker's tool writes ────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Adapter {
    Codex,
    Claude,
}

/// Classify a tool by its program, so a second worker that runs the same CLI
/// under another key is recognised too. Falls back to the shipped worker keys.
fn adapter_for(worker_key: &str, bin: Option<&str>) -> Option<Adapter> {
    if let Some(bin) = bin {
        let base = Path::new(bin)
            .file_name()
            .and_then(|b| b.to_str())
            .unwrap_or(bin)
            .to_ascii_lowercase();
        match base.as_str() {
            "codex" => return Some(Adapter::Codex),
            "claude" | "claude-code" => return Some(Adapter::Claude),
            _ => {}
        }
    }
    match worker_key {
        "codex" => Some(Adapter::Codex),
        "claude_code" => Some(Adapter::Claude),
        _ => None,
    }
}

fn adapter_for_worker(worker_key: &str) -> Option<Adapter> {
    use crate::config::agent_identity::{load_agent_config, WorkerEngineKind};
    let config = load_agent_config();
    let bin = config
        .workers
        .get(worker_key)
        .and_then(|w| match &w.engine {
            WorkerEngineKind::ExternalCli { bin, .. } | WorkerEngineKind::SupervisedCli { bin } => {
                Some(bin.clone())
            }
            _ => None,
        });
    adapter_for(worker_key, bin.as_deref())
}

struct Tool {
    adapter: Adapter,
    /// Held while this tool's logs are being scanned: one uncached probe at a time.
    scan: Mutex<()>,
    /// A background refresh is already running.
    refreshing: AtomicBool,
    /// Last result (with 0 dispatches) and when it was taken. Never expires, so
    /// the agent brief can always use the last known value.
    last: Mutex<Option<(std::time::Instant, WorkerQuota)>>,
}

static CODEX_TOOL: Lazy<Tool> = Lazy::new(|| Tool::new(Adapter::Codex));
static CLAUDE_TOOL: Lazy<Tool> = Lazy::new(|| Tool::new(Adapter::Claude));

/// How long a result is reused. The Home card polls and routing asks per goal.
const PROBE_MEMO_SECS: u64 = 15;

impl Tool {
    fn new(adapter: Adapter) -> Self {
        Self {
            adapter,
            scan: Mutex::new(()),
            refreshing: AtomicBool::new(false),
            last: Mutex::new(None),
        }
    }

    fn of(adapter: Adapter) -> &'static Tool {
        match adapter {
            Adapter::Codex => &CODEX_TOOL,
            Adapter::Claude => &CLAUDE_TOOL,
        }
    }

    fn known(&self) -> Option<(std::time::Instant, WorkerQuota)> {
        self.last.lock().ok().and_then(|l| l.clone())
    }

    fn scan_now(&self) -> WorkerQuota {
        let q = scan_adapter(self.adapter);
        if let Ok(mut last) = self.last.lock() {
            *last = Some((std::time::Instant::now(), q.clone()));
        }
        q
    }

    /// Fresh-enough value, scanning (once at a time) when stale.
    fn current(&self) -> WorkerQuota {
        if let Some((at, q)) = self.known() {
            if at.elapsed().as_secs() < PROBE_MEMO_SECS {
                return q;
            }
        }
        let _guard = self.scan.lock().unwrap_or_else(|p| p.into_inner());
        // Someone else may have scanned while we waited.
        if let Some((at, q)) = self.known() {
            if at.elapsed().as_secs() < PROBE_MEMO_SECS {
                return q;
            }
        }
        self.scan_now()
    }

    /// Last known value immediately; a stale or missing one is refreshed on a
    /// background thread. Never waits on a scan.
    fn current_without_waiting(&self) -> Option<WorkerQuota> {
        let known = self.known();
        let stale = known
            .as_ref()
            .is_none_or(|(at, _)| at.elapsed().as_secs() >= PROBE_MEMO_SECS);
        if stale
            && self
                .refreshing
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        {
            let tool: &'static Tool = Tool::of(self.adapter);
            // The guard clears `refreshing` however the thread ends, a panicking
            // scan or a failed spawn included, so refreshing cannot stay stuck on.
            let guard = RefreshGuard(&tool.refreshing);
            let _ = std::thread::Builder::new()
                .name("quota-refresh".into())
                .spawn(move || {
                    let _guard = guard;
                    let _scan = tool.scan.lock().unwrap_or_else(|p| p.into_inner());
                    tool.scan_now();
                });
        }
        known.map(|(_, q)| q)
    }
}

/// Clears the "refresh running" flag when dropped.
struct RefreshGuard(&'static AtomicBool);

impl Drop for RefreshGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Start both tools' first readings on background threads, so the first Home
/// card or agent turn finds them done. Returns at once: startup never waits.
pub fn warm_quota_readings() {
    for adapter in [Adapter::Codex, Adapter::Claude] {
        let _ = Tool::of(adapter).current_without_waiting();
    }
}

/// Where the tools keep their logs by default. Unit tests of this crate never
/// look in the real home directory: they pass a directory (or set
/// `CODEX_HOME` / `CLAUDE_CONFIG_DIR`) explicitly.
fn home_dir_for_logs() -> Option<PathBuf> {
    if cfg!(test) {
        None
    } else {
        dirs::home_dir()
    }
}

fn scan_adapter(adapter: Adapter) -> WorkerQuota {
    let now = Utc::now();
    match adapter {
        Adapter::Codex => {
            let base = std::env::var_os("CODEX_HOME")
                .map(PathBuf::from)
                .or_else(|| home_dir_for_logs().map(|h| h.join(".codex")))
                .map(|p| p.join("sessions"));
            match base {
                Some(dir) => read_codex_quota_at(&dir, 0, now, &Local),
                None => read_dispatch_only_quota("codex", 0),
            }
        }
        Adapter::Claude => {
            let base = std::env::var_os("CLAUDE_CONFIG_DIR")
                .map(PathBuf::from)
                .or_else(|| home_dir_for_logs().map(|h| h.join(".claude")))
                .map(|p| p.join("projects"));
            match base {
                Some(dir) => read_claude_quota_at(&dir, 0, now, &Local),
                None => read_dispatch_only_quota("claude_code", 0),
            }
        }
    }
}

fn retarget(mut q: WorkerQuota, worker_key: &str, dispatches_24h: usize) -> WorkerQuota {
    q.worker_key = worker_key.to_string();
    q.with_dispatches(dispatches_24h)
}

/// Probe live local quota/usage telemetry for a single worker key. May wait for
/// a scan; agent-turn code should use [`probe_worker_quota_nonblocking`].
pub fn probe_worker_quota(worker_key: &str, dispatches_24h: usize) -> WorkerQuota {
    match adapter_for_worker(worker_key) {
        Some(adapter) => retarget(Tool::of(adapter).current(), worker_key, dispatches_24h),
        None => read_dispatch_only_quota(worker_key, dispatches_24h),
    }
}

/// The last known quota for a worker, immediately. A stale or missing value is
/// refreshed on a background thread; with nothing known yet this returns the
/// dispatch-only (unknown) quota. Never waits on a log scan.
pub fn probe_worker_quota_nonblocking(worker_key: &str, dispatches_24h: usize) -> WorkerQuota {
    probe_worker_quota_nonblocking_with_adapter(
        worker_key,
        adapter_for_worker(worker_key),
        dispatches_24h,
    )
}

/// Same as [`probe_worker_quota_nonblocking`], using a binary name already
/// loaded from `AgentConfig` so hot HTTP polling never re-reads `agent.yaml` or
/// `config.yaml` on every worker.
pub fn probe_worker_quota_nonblocking_with_bin(
    worker_key: &str,
    bin: Option<&str>,
    dispatches_24h: usize,
) -> WorkerQuota {
    probe_worker_quota_nonblocking_with_adapter(
        worker_key,
        adapter_for(worker_key, bin),
        dispatches_24h,
    )
}

fn probe_worker_quota_nonblocking_with_adapter(
    worker_key: &str,
    adapter: Option<Adapter>,
    dispatches_24h: usize,
) -> WorkerQuota {
    match adapter {
        Some(adapter) => match Tool::of(adapter).current_without_waiting() {
            Some(q) => retarget(q, worker_key, dispatches_24h),
            // The first reading is still running: say so, never "idle".
            None => checking_quota(worker_key, dispatches_24h),
        },
        None => read_dispatch_only_quota(worker_key, dispatches_24h),
    }
}

/// Probe quota snapshots for a set of worker keys.
pub fn probe_all_worker_quotas(
    worker_keys: &[&str],
    dispatches_24h: &HashMap<String, usize>,
) -> HashMap<String, WorkerQuota> {
    let mut out = HashMap::with_capacity(worker_keys.len());
    for &key in worker_keys {
        let count = dispatches_24h.get(key).copied().unwrap_or(0);
        out.insert(key.to_string(), probe_worker_quota(key, count));
    }
    out
}

/// Format a compact, agent-readable capacity summary for available CLI workers
/// so the coordinator can recommend where to route tasks based on live headroom.
pub fn format_capacity_summary(
    quotas: &HashMap<String, WorkerQuota>,
    available: &HashMap<String, bool>,
) -> Option<String> {
    let mut keys: Vec<&String> = quotas
        .keys()
        .filter(|k| available.get(*k).copied().unwrap_or(false))
        .collect();
    if keys.is_empty() {
        return None;
    }
    keys.sort();
    let mut lines = Vec::with_capacity(keys.len());
    for k in keys {
        if let Some(q) = quotas.get(k) {
            let tag = match q.status {
                QuotaStatus::OutOfUsage => "OUT OF USAGE",
                QuotaStatus::RateLimited => "RATE LIMITED",
                QuotaStatus::NearLimit => "NEAR LIMIT",
                QuotaStatus::Ok => "ok",
                QuotaStatus::Unknown => "available",
            };
            lines.push(format!("- {k} [{tag}]: {}", q.summary));
        }
    }
    if lines.is_empty() {
        None
    } else {
        Some(lines.join("\n"))
    }
}

fn dispatch_only_summary(dispatches_24h: usize) -> String {
    if dispatches_24h == 0 {
        "no usage data; idle (0 dispatches in 24h)".to_string()
    } else if dispatches_24h == 1 {
        "no usage data; 1 dispatch in 24h".to_string()
    } else {
        format!("no usage data; {dispatches_24h} dispatches in 24h")
    }
}

/// The value shown before the first reading has finished.
pub fn checking_quota(worker_key: &str, dispatches_24h: usize) -> WorkerQuota {
    let mut q = read_dispatch_only_quota(worker_key, dispatches_24h);
    q.read_state = ReadState::Checking;
    q.source = "checking".to_string();
    q.summary = "checking usage".to_string();
    q
}

/// The value when a tool's logs exist but could not be read.
pub fn unreadable_quota(worker_key: &str, source: &str) -> WorkerQuota {
    let mut q = read_dispatch_only_quota(worker_key, 0);
    q.read_state = ReadState::Unreadable;
    q.source = source.to_string();
    q.summary = "could not read its usage logs".to_string();
    q
}

pub fn read_dispatch_only_quota(worker_key: &str, dispatches_24h: usize) -> WorkerQuota {
    WorkerQuota {
        worker_key: worker_key.to_string(),
        windows: Vec::new(),
        resets_at: None,
        observed_at: None,
        tokens_5h: None,
        tokens_5h_at_least: false,
        using_credits: false,
        dispatches_24h,
        status: QuotaStatus::Unknown,
        read_state: ReadState::Read,
        source: "permagent_dispatches".to_string(),
        summary: dispatch_only_summary(dispatches_24h),
    }
}

// ── time helpers ─────────────────────────────────────────────────────────

/// "Mon, Dec 21, 7:00 PM" in `tz`.
fn format_in<Tz: TimeZone>(t: DateTime<Utc>, tz: &Tz) -> String
where
    Tz::Offset: Display,
{
    t.with_timezone(tz)
        .format("%a, %b %-d, %-I:%M %p")
        .to_string()
}

/// "Mon, Dec 21, 7:00 PM" in the machine's local zone (daylight saving included).
pub fn format_local_time(t: DateTime<Utc>) -> String {
    format_in(t, &Local)
}

/// Plain label for a window length.
pub fn window_label(minutes: Option<u64>) -> String {
    match minutes {
        None => "usage".to_string(),
        Some(300) => "5-hour".to_string(),
        Some(10080) => "weekly".to_string(),
        Some(m) if m < 60 => format!("{m}-minute"),
        Some(m) if m % 1440 == 0 && m >= 2880 => format!("{}-day", m / 1440),
        Some(m) if m % 60 == 0 => format!("{}-hour", m / 60),
        Some(m) => format!("{m}-minute"),
    }
}

fn parse_rfc3339_utc(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|d| d.with_timezone(&Utc))
}

fn epoch_to_utc(v: &serde_json::Value) -> Option<DateTime<Utc>> {
    if let Some(secs) = v.as_i64() {
        Utc.timestamp_opt(secs, 0).single()
    } else {
        v.as_str().and_then(parse_rfc3339_utc)
    }
}

fn local_to_utc<Tz: TimeZone>(naive: &NaiveDateTime, tz: &Tz) -> Option<DateTime<Utc>> {
    tz.from_local_datetime(naive)
        .earliest()
        .map(|d| d.with_timezone(&Utc))
}

/// Parse "… or try again at Dec 21st, 2026 7:00 PM." (local time) from a Codex
/// usage-limit message.
fn parse_try_again_at<Tz: TimeZone>(message: &str, tz: &Tz) -> Option<DateTime<Utc>> {
    let (_, rest) = message.split_once("try again at ")?;
    let rest = rest.trim();
    let rest = rest.trim_end_matches(['.', ' ']);
    // Drop ordinal suffixes: "21st" -> "21".
    let chars: Vec<char> = rest.chars().collect();
    let mut cleaned = String::with_capacity(rest.len());
    let mut i = 0;
    while i < chars.len() {
        if i > 0 && chars[i - 1].is_ascii_digit() && i + 1 < chars.len() {
            let pair: String = chars[i..i + 2]
                .iter()
                .collect::<String>()
                .to_ascii_lowercase();
            let after_alpha = chars.get(i + 2).is_some_and(|c| c.is_alphabetic());
            if matches!(pair.as_str(), "st" | "nd" | "rd" | "th") && !after_alpha {
                i += 2;
                continue;
            }
        }
        cleaned.push(chars[i]);
        i += 1;
    }
    let naive = NaiveDateTime::parse_from_str(cleaned.trim(), "%b %d, %Y %I:%M %p").ok()?;
    local_to_utc(&naive, tz)
}

/// Parse "You've hit your limit · resets Dec 14 at 7am (America/Halifax)" from a
/// Claude Code limit line. The message gives no year and names a zone we cannot
/// resolve without a zone database, so it is read in `tz` (the user's own zone,
/// which is the one Claude Code prints) and placed in the first year that puts
/// it after the message was logged.
fn parse_claude_reset<Tz: TimeZone>(
    text: &str,
    logged_at: DateTime<Utc>,
    tz: &Tz,
) -> Option<DateTime<Utc>> {
    use chrono::{Datelike, NaiveDate, NaiveTime};
    let (_, rest) = text.split_once("resets ")?;
    let mut words = rest.split_whitespace();
    let month = match words.next()?.to_ascii_lowercase().get(..3)? {
        "jan" => 1,
        "feb" => 2,
        "mar" => 3,
        "apr" => 4,
        "may" => 5,
        "jun" => 6,
        "jul" => 7,
        "aug" => 8,
        "sep" => 9,
        "oct" => 10,
        "nov" => 11,
        "dec" => 12,
        _ => return None,
    };
    let day: u32 = words
        .next()?
        .trim_end_matches(|c: char| !c.is_ascii_digit())
        .parse()
        .ok()?;
    if words.next()? != "at" {
        return None;
    }
    let clock = words.next()?.to_ascii_lowercase();
    let (digits, pm) = match (clock.strip_suffix("pm"), clock.strip_suffix("am")) {
        (Some(d), _) => (d, true),
        (None, Some(d)) => (d, false),
        _ => return None,
    };
    let (h, m) = match digits.split_once(':') {
        Some((h, m)) => (h.parse::<u32>().ok()?, m.parse::<u32>().ok()?),
        None => (digits.parse::<u32>().ok()?, 0),
    };
    if !(1..=12).contains(&h) {
        return None;
    }
    let hour = (h % 12) + if pm { 12 } else { 0 };
    let time = NaiveTime::from_hms_opt(hour, m, 0)?;
    let year0 = logged_at.with_timezone(tz).year();
    for year in [year0, year0 + 1] {
        let naive = NaiveDate::from_ymd_opt(year, month, day)?.and_time(time);
        if let Some(t) = local_to_utc(&naive, tz) {
            if t > logged_at {
                if t > logged_at + Duration::days(CLAUDE_RESET_MAX_DAYS) {
                    return None;
                }
                return Some(t);
            }
        }
    }
    None
}

// ── file discovery and line reading ──────────────────────────────────────

/// Hard stop for directory entries visited, a guard against pathological trees.
const MAX_ENTRIES_VISITED: usize = 200_000;

/// Every `.jsonl` under `root` (symlinks not followed), newest modification
/// first, optionally limited to files modified at or after `modified_after`.
///
/// This walks the whole tree rather than stopping after N files in directory
/// order, so the newest files are always found; it only stats entries.
fn list_jsonl_files(root: &Path, modified_after: Option<SystemTime>) -> Vec<(SystemTime, PathBuf)> {
    let mut stack = vec![root.to_path_buf()];
    let mut found: Vec<(SystemTime, PathBuf)> = Vec::new();
    let mut visited = 0usize;
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            visited += 1;
            if visited > MAX_ENTRIES_VISITED {
                stack.clear();
                break;
            }
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if ft.is_dir() {
                stack.push(path);
                continue;
            }
            if !ft.is_file() || path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            if modified_after.is_some_and(|c| mtime < c) {
                continue;
            }
            found.push((mtime, path));
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    found
}

fn read_tail_utf8(path: &Path, max_bytes: u64) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    if len > max_bytes {
        file.seek(SeekFrom::Start(len - max_bytes)).ok()?;
    }
    let mut buf = Vec::new();
    file.read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

const BACKWARD_CHUNK: u64 = 1024 * 1024;

/// Offset just past the last `\n` at or before `len`: the end of the last
/// complete line. A line being written right now has no newline yet and lies
/// beyond it.
fn complete_lines_end(path: &Path, len: u64) -> Option<u64> {
    let mut file = File::open(path).ok()?;
    let mut pos = len;
    while pos > 0 {
        let start = pos.saturating_sub(BACKWARD_CHUNK);
        let mut chunk = vec![0u8; (pos - start) as usize];
        file.seek(SeekFrom::Start(start)).ok()?;
        file.read_exact(&mut chunk).ok()?;
        if let Some(i) = chunk.iter().rposition(|b| *b == b'\n') {
            return Some(start + i as u64 + 1);
        }
        pos = start;
    }
    Some(0)
}

/// How a backward scan ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScanEnd {
    /// The whole range was covered, or the visitor stopped on its own.
    Done,
    /// The byte budget cut the scan short.
    Budget,
    /// A read failed part-way (or the file could not be opened).
    Failed,
}

/// Visit the complete lines in `[0, end)` of a file from the end towards the
/// start, in chunks, until `visit` returns `false` or `max_bytes` has been
/// read. Returns how it ended and how many bytes were read.
fn for_each_line_backwards<F>(path: &Path, end: u64, max_bytes: u64, mut visit: F) -> (ScanEnd, u64)
where
    F: FnMut(&str) -> bool,
{
    let Ok(mut file) = File::open(path) else {
        return (ScanEnd::Failed, 0);
    };
    let mut pos = end;
    let mut read_total = 0u64;
    let mut carry: Vec<u8> = Vec::new();
    while pos > 0 {
        if read_total >= max_bytes {
            return (ScanEnd::Budget, read_total);
        }
        let start = pos.saturating_sub(BACKWARD_CHUNK);
        let mut chunk = vec![0u8; (pos - start) as usize];
        if file.seek(SeekFrom::Start(start)).is_err() || file.read_exact(&mut chunk).is_err() {
            return (ScanEnd::Failed, read_total);
        }
        read_total += pos - start;
        chunk.extend_from_slice(&carry);
        let mut segments: Vec<&[u8]> = chunk.split(|b| *b == b'\n').collect();
        // The first segment may be the tail of a line that started before `start`.
        let first = if start > 0 {
            segments.remove(0).to_vec()
        } else {
            Vec::new()
        };
        for seg in segments.iter().rev() {
            if seg.is_empty() {
                continue;
            }
            if !visit(&String::from_utf8_lossy(seg)) {
                return (ScanEnd::Done, read_total);
            }
        }
        carry = first;
        pos = start;
    }
    (ScanEnd::Done, read_total)
}

type FileKey = (u64, SystemTime);

#[cfg(test)]
thread_local! {
    /// Claude lines examined on this thread, so tests can prove a refresh reads
    /// only what was appended.
    static LINES_PARSED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

// ── Codex ────────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
struct RawWindow {
    minutes: Option<u64>,
    used: f64,
    resets_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
struct CodexReading {
    ts: DateTime<Utc>,
    windows: Vec<RawWindow>,
}

#[derive(Debug, Clone)]
struct CodexLimitEvent {
    /// When the turn actually failed: the record's own `completed_at` when it is
    /// earlier than the record's timestamp. A forked or resumed session replays
    /// old events under a new record time; this keeps them old.
    ts: DateTime<Utc>,
    message: String,
}

/// A turn that finished without an error and carried a real model reply (a
/// non-empty `last_agent_message`; in the logs inspected every clean turn had
/// one). `started_at` is when the turn began: replayed or forked history carries
/// old start times, and a turn that began before a limit cannot show the limit
/// has lifted. A record with no `started_at` proves nothing about when it began,
/// so it never counts as beginning after anything.
#[derive(Debug, Clone, Copy)]
struct CodexSuccess {
    ts: DateTime<Utc>,
    started_at: Option<DateTime<Utc>>,
}

impl CodexSuccess {
    fn began_after(&self, t: DateTime<Utc>) -> bool {
        self.started_at.is_some_and(|s| s > t) && self.ts > t
    }
}

/// How many recent clean turns are kept per file and overall. More than one, so
/// an older turn that straddled a block (began before it, ended after) cannot
/// hide a newer one that began after it.
const CODEX_SUCCESSES_KEPT: usize = 16;

fn keep_newest_successes(list: &mut Vec<CodexSuccess>) {
    list.sort_by_key(|s| std::cmp::Reverse(s.ts));
    list.truncate(CODEX_SUCCESSES_KEPT);
}

/// Whether the newest `rate_limits.credits` object says purchased credits can
/// be spent, and when it was logged.
#[derive(Debug, Clone, Copy)]
struct CodexCredits {
    ts: DateTime<Utc>,
    usable: bool,
}

#[derive(Debug, Clone, Default)]
struct CodexFileFacts {
    reading: Option<CodexReading>,
    limit: Option<CodexLimitEvent>,
    successes: Vec<CodexSuccess>,
    credits: Option<CodexCredits>,
}

const CODEX_TAIL_BYTES: u64 = 1024 * 1024;
const CODEX_MAX_FILES: usize = 60;
/// If the reset time of a usage-limit event can be read from neither the
/// windows nor the message, the out-of-usage state expires after this long.
const OUT_OF_USAGE_FALLBACK_HOURS: i64 = 12;

static CODEX_CACHE: Lazy<Mutex<HashMap<PathBuf, (FileKey, CodexFileFacts)>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));

fn parse_codex_window(v: Option<&serde_json::Value>) -> Option<RawWindow> {
    let v = v?;
    let used = v.get("used_percent").and_then(|p| p.as_f64())?;
    Some(RawWindow {
        minutes: v.get("window_minutes").and_then(|m| m.as_u64()),
        used: used.clamp(0.0, 100.0),
        resets_at: v.get("resets_at").and_then(epoch_to_utc),
    })
}

/// Can purchased credits be spent? Read defensively: the exact record after a
/// top-up has not been seen in real logs (`credits` is `{"has_credits":false,
/// "unlimited":false,"balance":null}` today). Usable means `has_credits`, and
/// either `unlimited` or a balance that is not explicitly zero or negative. A
/// balance may arrive as a number or a numeric string; one we cannot read does
/// not veto `has_credits`.
fn credits_usable(credits: &serde_json::Value) -> bool {
    if credits.get("has_credits").and_then(|v| v.as_bool()) != Some(true) {
        return false;
    }
    if credits.get("unlimited").and_then(|v| v.as_bool()) == Some(true) {
        return true;
    }
    let balance = credits.get("balance").and_then(|b| {
        b.as_f64()
            .or_else(|| b.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
    });
    balance.is_none_or(|b| b > 0.0)
}

/// `None` when the file could not be read: that is not "nothing in it", and is
/// never cached as empty.
fn scan_codex_file(path: &Path) -> Option<CodexFileFacts> {
    let mut facts = CodexFileFacts::default();
    let tail = read_tail_utf8(path, CODEX_TAIL_BYTES)?;
    for line in tail.lines() {
        let has_rl = line.contains("rate_limits");
        let has_limit = line.contains("usage_limit_exceeded");
        let has_complete = line.contains("task_complete");
        if !has_rl && !has_limit && !has_complete {
            continue;
        }
        let Ok(val) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let Some(ts) = val
            .get("timestamp")
            .and_then(|t| t.as_str())
            .and_then(parse_rfc3339_utc)
        else {
            continue;
        };
        let error = val.pointer("/payload/error").filter(|e| !e.is_null());
        if has_limit
            && error
                .and_then(|e| e.get("codex_error_info"))
                .and_then(|v| v.as_str())
                == Some("usage_limit_exceeded")
        {
            let message = error
                .and_then(|e| e.get("message"))
                .and_then(|m| m.as_str())
                .unwrap_or("")
                .to_string();
            let happened = val
                .pointer("/payload/completed_at")
                .and_then(epoch_to_utc)
                .filter(|c| *c <= ts)
                .unwrap_or(ts);
            if facts.limit.as_ref().is_none_or(|l| happened >= l.ts) {
                facts.limit = Some(CodexLimitEvent {
                    ts: happened,
                    message,
                });
            }
        }
        if has_complete
            && val.pointer("/payload/type").and_then(|t| t.as_str()) == Some("task_complete")
            && error.is_none()
            && val
                .pointer("/payload/last_agent_message")
                .and_then(|m| m.as_str())
                .is_some_and(|m| !m.trim().is_empty())
        {
            facts.successes.push(CodexSuccess {
                ts,
                started_at: val.pointer("/payload/started_at").and_then(epoch_to_utc),
            });
            keep_newest_successes(&mut facts.successes);
        }
        if has_rl {
            let rl = val
                .pointer("/payload/rate_limits")
                .or_else(|| val.get("rate_limits"));
            let Some(rl) = rl.filter(|r| r.is_object()) else {
                continue;
            };
            if let Some(credits) = rl.get("credits").filter(|c| c.is_object()) {
                if facts.credits.is_none_or(|c| ts >= c.ts) {
                    facts.credits = Some(CodexCredits {
                        ts,
                        usable: credits_usable(credits),
                    });
                }
            }
            // A record whose windows are null (`limit_id: "premium"` once credits
            // run out) is not a reading.
            let windows: Vec<RawWindow> = [rl.get("primary"), rl.get("secondary")]
                .into_iter()
                .filter_map(parse_codex_window)
                .collect();
            if windows.is_empty() {
                continue;
            }
            if facts.reading.as_ref().is_none_or(|r| ts >= r.ts) {
                facts.reading = Some(CodexReading { ts, windows });
            }
        }
    }
    Some(facts)
}

fn codex_facts_cached(path: &Path, size: u64, mtime: SystemTime) -> Option<CodexFileFacts> {
    if let Ok(cache) = CODEX_CACHE.lock() {
        if let Some((key, facts)) = cache.get(path) {
            if *key == (size, mtime) {
                return Some(facts.clone());
            }
        }
    }
    let facts = scan_codex_file(path)?;
    if let Ok(mut cache) = CODEX_CACHE.lock() {
        cache.insert(path.to_path_buf(), ((size, mtime), facts.clone()));
    }
    Some(facts)
}

/// Read Codex's own usage: the newest reading by record timestamp across the
/// most recently touched session files, and whether a newer usage-limit event
/// says it has run out.
pub fn read_codex_quota_in(sessions_dir: &Path, dispatches_24h: usize) -> WorkerQuota {
    read_codex_quota_at(sessions_dir, dispatches_24h, Utc::now(), &Local)
}

/// [`read_codex_quota_in`] with the clock and the time zone supplied.
pub fn read_codex_quota_at<Tz: TimeZone>(
    sessions_dir: &Path,
    dispatches_24h: usize,
    now: DateTime<Utc>,
    tz: &Tz,
) -> WorkerQuota
where
    Tz::Offset: Display,
{
    if let Err(e) = std::fs::read_dir(sessions_dir) {
        if e.kind() != std::io::ErrorKind::NotFound {
            return unreadable_quota("codex", "codex_sessions");
        }
    }
    let files = list_jsonl_files(sessions_dir, None);
    // Keep only the files in the current listing, so the cache cannot grow without
    // bound and never throws away the live ones.
    // Only entries under the folder being read: another folder's entries are not
    // this scan's to forget.
    if let Ok(mut cache) = CODEX_CACHE.lock() {
        let live: std::collections::HashSet<&PathBuf> = files.iter().map(|(_, p)| p).collect();
        cache.retain(|p, _| !p.starts_with(sessions_dir) || live.contains(p));
    }
    let mut best = CodexFileFacts::default();
    let (mut attempted, mut failed) = (0usize, 0usize);
    for (mtime, path) in files.into_iter().take(CODEX_MAX_FILES) {
        // Record timestamps never exceed the file's mtime, so once files are older
        // than everything found so far nothing newer can be inside them.
        let newest_seen = [
            best.reading.as_ref().map(|r| r.ts),
            best.limit.as_ref().map(|l| l.ts),
            best.successes.first().map(|s| s.ts),
            best.credits.map(|c| c.ts),
        ]
        .into_iter()
        .flatten()
        .max();
        if let Some(seen) = newest_seen {
            let mtime_utc: DateTime<Utc> = mtime.into();
            if mtime_utc + Duration::minutes(2) < seen {
                break;
            }
        }
        let Ok(meta) = std::fs::metadata(&path) else {
            attempted += 1;
            failed += 1;
            continue;
        };
        attempted += 1;
        let Some(facts) = codex_facts_cached(&path, meta.len(), mtime) else {
            failed += 1;
            continue;
        };
        if let Some(r) = facts.reading {
            if best.reading.as_ref().is_none_or(|b| r.ts > b.ts) {
                best.reading = Some(r);
            }
        }
        if let Some(l) = facts.limit {
            if best.limit.as_ref().is_none_or(|b| l.ts > b.ts) {
                best.limit = Some(l);
            }
        }
        best.successes.extend(facts.successes);
        keep_newest_successes(&mut best.successes);
        if let Some(c) = facts.credits {
            if best.credits.is_none_or(|b| c.ts > b.ts) {
                best.credits = Some(c);
            }
        }
    }
    if attempted > 0 && failed == attempted {
        return unreadable_quota("codex", "codex_sessions");
    }
    codex_quota_from(best, dispatches_24h, now, tz)
}

fn codex_quota_from<Tz: TimeZone>(
    facts: CodexFileFacts,
    dispatches_24h: usize,
    now: DateTime<Utc>,
    tz: &Tz,
) -> WorkerQuota
where
    Tz::Offset: Display,
{
    let CodexFileFacts {
        reading,
        limit,
        successes,
        credits,
    } = facts;
    let mut base = read_dispatch_only_quota("codex", 0);
    base.source = "codex_sessions".to_string();

    // What can lift a block logged at `t`: purchased credits reported after it,
    // or a turn that BEGAN after it and finished without an error. An older
    // success (a failed turn after a success), an interrupted turn (no
    // `task_complete`), or replayed history (old `started_at`) cannot.
    let credits_after = |t: DateTime<Utc>, inclusive: bool| {
        credits.is_some_and(|c| c.usable && (c.ts > t || (inclusive && c.ts == t)))
    };
    let success_after = |t: DateTime<Utc>| successes.iter().any(|s| s.began_after(t));
    let newest_success_ts = successes.iter().map(|s| s.ts).max();

    // Out of usage: a limit event newer than the newest usable reading.
    if let Some(limit) = limit
        .as_ref()
        .filter(|l| reading.as_ref().is_none_or(|r| l.ts > r.ts))
    {
        if credits_after(limit.ts, false) {
            base.status = QuotaStatus::Ok;
            base.using_credits = true;
            base.observed_at = credits.map(|c| c.ts.to_rfc3339());
            base.summary = "using credits".to_string();
            return base.with_dispatches(dispatches_24h);
        }
        if success_after(limit.ts) {
            base.observed_at = newest_success_ts.map(|t| t.to_rfc3339());
            base.summary = "usage unknown; ran successfully after the last limit".to_string();
            return base.with_dispatches(dispatches_24h);
        }
        // Codex's own "try again at" time is the truth about this block; a window
        // from an earlier reading can be stale, so it is only the fallback.
        let from_windows = || {
            reading.as_ref().and_then(|r| {
                r.windows
                    .iter()
                    .filter(|w| w.resets_at.is_some_and(|t| t > limit.ts))
                    .max_by(|a, b| a.used.total_cmp(&b.used))
                    .and_then(|w| w.resets_at)
            })
        };
        let resets = parse_try_again_at(&limit.message, tz)
            .or_else(from_windows)
            .unwrap_or(limit.ts + Duration::hours(OUT_OF_USAGE_FALLBACK_HOURS));
        base.observed_at = Some(limit.ts.to_rfc3339());
        if resets <= now {
            // The limit has lifted and nothing newer has been logged: unknown, never stale.
            base.summary =
                "usage unknown; the last limit has reset and nothing newer is logged".to_string();
            return base.with_dispatches(dispatches_24h);
        }
        base.status = QuotaStatus::OutOfUsage;
        base.resets_at = Some(resets.to_rfc3339());
        base.summary = format!("out of usage until {}", format_in(resets, tz));
        return base.with_dispatches(dispatches_24h);
    }

    let Some(reading) = reading else {
        base.summary = "no usage reading in Codex's logs yet".to_string();
        return base.with_dispatches(dispatches_24h);
    };
    // A window whose reset time has passed no longer describes anything.
    let live: Vec<&RawWindow> = reading
        .windows
        .iter()
        .filter(|w| w.resets_at.is_none_or(|t| t > now))
        .collect();
    base.observed_at = Some(reading.ts.to_rfc3339());
    if live.is_empty() {
        base.summary = "usage unknown; the last reading has reset".to_string();
        return base.with_dispatches(dispatches_24h);
    }
    let windows: Vec<QuotaWindow> = live
        .iter()
        .map(|w| QuotaWindow {
            label: window_label(w.minutes),
            window_minutes: w.minutes,
            used_percent: w.used,
            left_percent: (100.0 - w.used).clamp(0.0, 100.0),
            resets_at: w.resets_at.map(|t| t.to_rfc3339()),
        })
        .collect();
    let binding = live
        .iter()
        .max_by(|a, b| a.used.total_cmp(&b.used))
        .copied()
        .expect("non-empty");
    let max_used = binding.used;
    let mut using_credits = false;
    let status = if max_used >= 100.0 {
        if credits_after(reading.ts, true) {
            // The plan allowance is spent but credits carry the work.
            using_credits = true;
            QuotaStatus::Ok
        } else if success_after(reading.ts) {
            // The percentage says 100 yet a later turn ran: do not guess, drop it.
            base.windows = Vec::new();
            base.summary =
                "usage unknown; ran successfully after the last full reading".to_string();
            return base.with_dispatches(dispatches_24h);
        } else {
            QuotaStatus::OutOfUsage
        }
    } else if max_used >= 98.0 {
        QuotaStatus::RateLimited
    } else if max_used >= 80.0 {
        QuotaStatus::NearLimit
    } else {
        QuotaStatus::Ok
    };
    let soonest = live.iter().filter_map(|w| w.resets_at).min();
    let mut parts: Vec<String> = Vec::new();
    if using_credits {
        parts.push("using credits".to_string());
    } else if status == QuotaStatus::OutOfUsage {
        match binding.resets_at {
            Some(t) => parts.push(format!("out of usage until {}", format_in(t, tz))),
            None => parts.push("out of usage".to_string()),
        }
    } else {
        for w in &windows {
            parts.push(format!("{:.0}% left ({})", w.left_percent, w.label));
        }
        if let Some(t) = soonest {
            parts.push(format!("resets {}", format_in(t, tz)));
        }
    }
    if now - reading.ts > Duration::hours(1) {
        parts.push(format!("reading from {}", format_in(reading.ts, tz)));
    }
    base.windows = windows;
    base.status = status;
    base.using_credits = using_credits;
    base.resets_at = if status == QuotaStatus::OutOfUsage {
        binding.resets_at.map(|t| t.to_rfc3339())
    } else {
        soonest.map(|t| t.to_rfc3339())
    };
    base.summary = parts.join(" · ");
    base.with_dispatches(dispatches_24h)
}

// ── Claude Code ──────────────────────────────────────────────────────────

const CLAUDE_WINDOW_HOURS: i64 = 5;
/// How far back a usage-limit error is looked for. A limit can reset days after
/// it was hit, so it must outlive the 5-hour token window.
const CLAUDE_LIMIT_LOOKBACK_DAYS: i64 = 7;
/// Backward scan budget per file on its first read. Past this the figure is
/// reported as "at least".
const CLAUDE_MAX_BYTES_PER_FILE: u64 = 192 * 1024 * 1024;
/// Resumed and forked sessions write out-of-order lines: older history among
/// newer lines. The scan stops only after this many consecutive older lines.
const CLAUDE_OLD_RUN_STOP: usize = 400;
/// "Older" means older than the cutoff by this much, to tolerate small skews.
const CLAUDE_ORDER_SLACK_MINUTES: i64 = 15;
/// The look-back for limit errors older than the token window reads only the
/// tail of each file, cheaply (a substring test before any parsing), within
/// these budgets. A limit hit long before more than this much later output in
/// the same file is not found; that is the documented cost of staying cheap.
const CLAUDE_LIMIT_BYTES_PER_FILE: u64 = 8 * 1024 * 1024;
const CLAUDE_LIMIT_BYTES_TOTAL: u64 = 192 * 1024 * 1024;
/// A usage limit whose message names no reset time we can read is held this
/// long after it was logged, then forgotten (the next success clears it sooner).
const CLAUDE_UNPARSED_LIMIT_HOURS: i64 = 5;
/// A reset more than this long after its limit was logged is not believed (a time
/// zone mismatch could otherwise place "Dec 10" a year ahead): read as unparsed.
const CLAUDE_RESET_MAX_DAYS: i64 = 8;
/// A transient rate limit is a pause of seconds to minutes, not a plan limit.
const CLAUDE_RATE_LIMIT_MINUTES: i64 = 10;
/// At most this much appended data is parsed per refresh (the rest next time),
/// and no single line longer than `CLAUDE_MAX_LINE_BYTES` is held in memory.
const CLAUDE_APPEND_CAP_BYTES: u64 = if cfg!(test) {
    256 * 1024
} else {
    64 * 1024 * 1024
};
const CLAUDE_MAX_LINE_BYTES: u64 = if cfg!(test) {
    64 * 1024
} else {
    32 * 1024 * 1024
};
/// Bytes before the parsed offset that fingerprint a file, to notice one that
/// was rewritten in place (same inode, same or larger size, different content).
const CLAUDE_ANCHOR_BYTES: u64 = 4096;

#[derive(Debug, Clone)]
struct ClaudeEvent {
    ts: DateTime<Utc>,
    /// `message.id`: one assistant message is logged on several lines.
    id: Option<String>,
    tokens: u64,
}

#[derive(Debug, Clone)]
struct ClaudeLimitError {
    ts: DateTime<Utc>,
    /// `apiError` is a usage limit (the plan is used up), not a transient rate limit.
    usage_limit: bool,
    text: Option<String>,
}

/// What one file contributes, kept between refreshes. `offset` is the end of
/// the last complete line already parsed; a refresh reads only what follows.
#[derive(Debug, Clone, Default)]
struct ClaudeFileState {
    size: u64,
    offset: u64,
    ident: Option<u64>,
    /// Fingerprint of the `CLAUDE_ANCHOR_BYTES` before `offset`.
    anchor: Option<u64>,
    events: Vec<ClaudeEvent>,
    /// The newest usage limit (a plan limit that lasts until its reset).
    newest_error: Option<ClaudeLimitError>,
    /// The newest brief rate limit, kept apart so it can never hide a usage limit.
    newest_brief: Option<ClaudeLimitError>,
    newest_success: Option<DateTime<Utc>>,
    lower_bound: bool,
    /// The cheap look-back for older limit errors has been done for this file.
    limit_scanned: bool,
}

static CLAUDE_CACHE: Lazy<Mutex<HashMap<PathBuf, ClaudeFileState>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));

#[cfg(unix)]
fn file_ident(meta: &std::fs::Metadata) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    Some(meta.ino())
}
#[cfg(not(unix))]
fn file_ident(_meta: &std::fs::Metadata) -> Option<u64> {
    None
}

/// Hash of the bytes just before `offset`; `None` when the file cannot be read.
fn anchor_before(path: &Path, offset: u64) -> Option<u64> {
    use std::hash::{Hash, Hasher};
    let mut file = File::open(path).ok()?;
    let start = offset.saturating_sub(CLAUDE_ANCHOR_BYTES);
    let mut buf = vec![0u8; (offset - start) as usize];
    file.seek(SeekFrom::Start(start)).ok()?;
    file.read_exact(&mut buf).ok()?;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    buf.hash(&mut h);
    Some(h.finish())
}

/// A limit error in a parsed line, if it is one. Real lines:
/// `{"error":"rate_limit","apiError":"usage_limit_reached","isApiErrorMessage":true}`.
/// Match the structured fields, not message text ("Login reached its time limit"
/// is an auth error).
fn limit_error_in(val: &serde_json::Value, ts: DateTime<Utc>) -> Option<ClaudeLimitError> {
    let field = |k: &str| {
        val.get(k)
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_lowercase()
    };
    let error = field("error");
    let api_error = field("apiError");
    if !(error.contains("rate_limit")
        || api_error.contains("usage_limit")
        || api_error.contains("rate_limit"))
    {
        return None;
    }
    Some(ClaudeLimitError {
        ts,
        usage_limit: api_error.contains("usage_limit"),
        text: val
            .pointer("/message/content/0/text")
            .and_then(|t| t.as_str())
            .map(String::from),
    })
}

/// File a limit error in its own slot (the newest of each kind).
fn note_limit_error(state: &mut ClaudeFileState, err: ClaudeLimitError) {
    let slot = if err.usage_limit {
        &mut state.newest_error
    } else {
        &mut state.newest_brief
    };
    if slot.as_ref().is_none_or(|e| err.ts >= e.ts) {
        *slot = Some(err);
    }
}

/// Tokens a line's usage block reports (0 when it has none or is empty).
fn usage_tokens_in(val: &serde_json::Value) -> u64 {
    let Some(u) = val.pointer("/message/usage").or_else(|| val.get("usage")) else {
        return 0;
    };
    let n = |k: &str| u.get(k).and_then(|v| v.as_u64()).unwrap_or(0);
    n("input_tokens")
        .saturating_add(n("output_tokens"))
        .saturating_add(n("cache_creation_input_tokens"))
}

fn line_timestamp(val: &serde_json::Value) -> Option<DateTime<Utc>> {
    val.get("timestamp")
        .and_then(|t| t.as_str())
        .and_then(parse_rfc3339_utc)
}

/// What a single line is worth. Returns the line's timestamp (for the scan's
/// ordering logic) when it has one. Limit errors count back to `limit_floor`;
/// tokens and successes only inside the 5-hour window (`cutoff`).
fn absorb_claude_line(
    line: &str,
    cutoff: DateTime<Utc>,
    limit_floor: DateTime<Utc>,
    state: &mut ClaudeFileState,
) -> Option<DateTime<Utc>> {
    #[cfg(test)]
    LINES_PARSED.with(|c| c.set(c.get() + 1));
    if !line.contains("\"timestamp\"") {
        return None;
    }
    let val: serde_json::Value = serde_json::from_str(line).ok()?;
    let ts = line_timestamp(&val)?;
    if ts >= limit_floor {
        if let Some(err) = limit_error_in(&val, ts) {
            note_limit_error(state, err);
            return Some(ts);
        }
    }
    if ts < cutoff {
        return Some(ts);
    }
    let total = usage_tokens_in(&val);
    if total > 0 {
        if state.newest_success.is_none_or(|s| ts > s) {
            state.newest_success = Some(ts);
        }
        let id = val
            .pointer("/message/id")
            .and_then(|v| v.as_str())
            .map(String::from);
        state.events.push(ClaudeEvent {
            ts,
            id,
            tokens: total,
        });
    }
    Some(ts)
}

/// Read the whole 5-hour window of a file, once. `None` when it cannot be opened.
fn first_scan_claude(
    path: &Path,
    meta: &std::fs::Metadata,
    cutoff: DateTime<Utc>,
    limit_floor: DateTime<Utc>,
) -> Option<ClaudeFileState> {
    let size = meta.len();
    let end = complete_lines_end(path, size)?;
    let mut state = ClaudeFileState {
        size,
        offset: end,
        ident: file_ident(meta),
        ..Default::default()
    };
    let stop_before = cutoff - Duration::minutes(CLAUDE_ORDER_SLACK_MINUTES);
    let mut old_run = 0usize;
    let (how, _) = for_each_line_backwards(path, end, CLAUDE_MAX_BYTES_PER_FILE, |line| {
        match absorb_claude_line(line, cutoff, limit_floor, &mut state) {
            Some(ts) if ts < stop_before => {
                old_run += 1;
                old_run < CLAUDE_OLD_RUN_STOP
            }
            Some(_) => {
                old_run = 0;
                true
            }
            None => true,
        }
    });
    // A scan cut short by the byte budget or by a read error is a floor, not a total.
    state.lower_bound = matches!(how, ScanEnd::Budget | ScanEnd::Failed);
    state.anchor = anchor_before(path, state.offset);
    Some(state)
}

/// The cheap look-back for a limit error older than the token window: the tail
/// of the file, a substring test per line, parsing only candidates. Stops at the
/// newest limit error; on the way notes the newest reply after it. Returns the
/// bytes read.
fn scan_claude_limits(
    path: &Path,
    end: u64,
    budget: u64,
    limit_floor: DateTime<Utc>,
    state: &mut ClaudeFileState,
) -> u64 {
    let mut found_reply = state.newest_success.is_some();
    let (_, read) =
        for_each_line_backwards(path, end, budget.min(CLAUDE_LIMIT_BYTES_PER_FILE), |line| {
            if line.contains("\"apiError\"")
                && (line.contains("usage_limit") || line.contains("rate_limit"))
            {
                if let Ok(val) = serde_json::from_str::<serde_json::Value>(line) {
                    if let Some(ts) = line_timestamp(&val) {
                        if ts < limit_floor {
                            return false;
                        }
                        if let Some(err) = limit_error_in(&val, ts) {
                            let usage = err.usage_limit;
                            note_limit_error(state, err);
                            // A usage limit ends the look-back; a brief one does not,
                            // since a usage limit may sit behind it.
                            return !usage;
                        }
                    }
                }
            } else if !found_reply && line.contains("\"output_tokens\"") {
                if let Ok(val) = serde_json::from_str::<serde_json::Value>(line) {
                    if let (Some(ts), true) = (line_timestamp(&val), usage_tokens_in(&val) > 0) {
                        if ts >= limit_floor {
                            state.newest_success = state.newest_success.max(Some(ts));
                            found_reply = true;
                        }
                    }
                }
            }
            true
        });
    read
}

/// Parse only what was appended since the last refresh. `Err` when the file
/// could not be read; the state is then left as it was (never cached as empty).
fn append_scan_claude(
    path: &Path,
    size: u64,
    cutoff: DateTime<Utc>,
    limit_floor: DateTime<Utc>,
    state: &mut ClaudeFileState,
) -> Result<(), ()> {
    use std::io::{BufRead, BufReader};
    if size > state.offset {
        let file = File::open(path).map_err(|_| ())?;
        let mut reader = BufReader::with_capacity(1024 * 1024, file);
        reader.seek(SeekFrom::Start(state.offset)).map_err(|_| ())?;
        let allowed = (size - state.offset).min(CLAUDE_APPEND_CAP_BYTES);
        let mut consumed = 0u64;
        let mut buf: Vec<u8> = Vec::new();
        while consumed < allowed {
            buf.clear();
            let n = (&mut reader)
                .take(CLAUDE_MAX_LINE_BYTES)
                .read_until(b'\n', &mut buf)
                .map_err(|_| ())? as u64;
            if n == 0 {
                break;
            }
            if buf.last() == Some(&b'\n') {
                absorb_claude_line(
                    &String::from_utf8_lossy(&buf[..buf.len() - 1]),
                    cutoff,
                    limit_floor,
                    state,
                );
                consumed += n;
                state.offset += n;
            } else if n >= CLAUDE_MAX_LINE_BYTES {
                // A line longer than we will hold: skip it to its end.
                let mut skipped = n;
                let mut ended = false;
                loop {
                    buf.clear();
                    let m = (&mut reader)
                        .take(CLAUDE_MAX_LINE_BYTES)
                        .read_until(b'\n', &mut buf)
                        .map_err(|_| ())? as u64;
                    skipped += m;
                    if m == 0 {
                        break;
                    }
                    if buf.last() == Some(&b'\n') {
                        ended = true;
                        break;
                    }
                }
                if !ended {
                    break; // still being written
                }
                consumed += skipped;
                state.offset += skipped;
            } else {
                break; // a line still being written: wait for its newline
            }
        }
    }
    state.size = size;
    state.anchor = anchor_before(path, state.offset);
    Ok(())
}

/// This file's current contribution: cached, extended by appended lines, or
/// rebuilt when it shrank, was replaced (new inode) or was rewritten in place
/// (the bytes before the parsed offset no longer match). `None` when the file
/// could not be read; its previous cache entry is kept untouched.
fn claude_file_state(
    path: &Path,
    meta: &std::fs::Metadata,
    cutoff: DateTime<Utc>,
    limit_floor: DateTime<Utc>,
    in_window: bool,
    limit_budget: &mut u64,
) -> Option<ClaudeFileState> {
    let cached = CLAUDE_CACHE.lock().ok().and_then(|mut c| c.remove(path));
    let size = meta.len();
    let ident = file_ident(meta);
    let reuse = cached.as_ref().is_some_and(|s| {
        size >= s.offset && s.ident == ident && anchor_before(path, s.offset) == s.anchor
    });
    let mut state = if reuse {
        let mut s = cached.clone().expect("checked");
        if append_scan_claude(path, size, cutoff, limit_floor, &mut s).is_err() {
            put_back(path, cached);
            return None;
        }
        s
    } else if in_window {
        match first_scan_claude(path, meta, cutoff, limit_floor) {
            Some(s) => s,
            None => {
                put_back(path, cached);
                return None;
            }
        }
    } else {
        // Outside the token window only a limit error matters.
        let end = complete_lines_end(path, size);
        let Some(end) = end else {
            put_back(path, cached);
            return None;
        };
        ClaudeFileState {
            size,
            offset: end,
            ident,
            anchor: anchor_before(path, end),
            ..Default::default()
        }
    };
    if !state.limit_scanned && state.newest_error.is_none() && *limit_budget > 0 {
        let read = scan_claude_limits(path, state.offset, *limit_budget, limit_floor, &mut state);
        *limit_budget = limit_budget.saturating_sub(read);
        state.limit_scanned = true;
    }
    // Drop what has aged out of the window; a limit error is judged at use time.
    state.events.retain(|e| e.ts >= cutoff);
    if state
        .newest_error
        .as_ref()
        .is_some_and(|e| e.ts < limit_floor)
    {
        state.newest_error = None;
    }
    if state
        .newest_brief
        .as_ref()
        .is_some_and(|e| e.ts < limit_floor)
    {
        state.newest_brief = None;
    }
    if let Ok(mut cache) = CLAUDE_CACHE.lock() {
        cache.insert(path.to_path_buf(), state.clone());
    }
    Some(state)
}

fn put_back(path: &Path, cached: Option<ClaudeFileState>) {
    if let (Some(s), Ok(mut cache)) = (cached, CLAUDE_CACHE.lock()) {
        cache.insert(path.to_path_buf(), s);
    }
}

/// Is a limit error still in force at `now`? It is cleared by a later reply, by
/// its reset (read from its own message), and, when no reset can be read, after a
/// short documented time.
fn claude_limit_in_force<Tz: TimeZone>(
    e: &ClaudeLimitError,
    newest_success: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
    tz: &Tz,
) -> (bool, Option<DateTime<Utc>>) {
    if newest_success.is_some_and(|s| s > e.ts) {
        return (false, None);
    }
    if !e.usage_limit {
        return (
            e.ts + Duration::minutes(CLAUDE_RATE_LIMIT_MINUTES) > now,
            None,
        );
    }
    let reset = e
        .text
        .as_deref()
        .and_then(|t| parse_claude_reset(t, e.ts, tz));
    match reset {
        Some(r) => (r > now, Some(r)),
        None => (
            e.ts + Duration::hours(CLAUDE_UNPARSED_LIMIT_HOURS) > now,
            None,
        ),
    }
}

/// Count Claude Code's tokens over the whole rolling 5 hours (each assistant
/// message once, however many lines it was logged on) and note a usage limit
/// that is still in force. Claude Code does not log its limit, so there is no
/// percentage.
pub fn read_claude_quota_in(projects_dir: &Path, dispatches_24h: usize) -> WorkerQuota {
    read_claude_quota_at(projects_dir, dispatches_24h, Utc::now(), &Local)
}

/// [`read_claude_quota_in`] with the clock and the time zone supplied.
pub fn read_claude_quota_at<Tz: TimeZone>(
    projects_dir: &Path,
    dispatches_24h: usize,
    now: DateTime<Utc>,
    tz: &Tz,
) -> WorkerQuota
where
    Tz::Offset: Display,
{
    if let Err(e) = std::fs::read_dir(projects_dir) {
        if e.kind() != std::io::ErrorKind::NotFound {
            return unreadable_quota("claude_code", "claude_sessions");
        }
    }
    let cutoff = now - Duration::hours(CLAUDE_WINDOW_HOURS);
    let limit_floor = now - Duration::days(CLAUDE_LIMIT_LOOKBACK_DAYS);
    let cutoff_sys: SystemTime = cutoff.into();
    let files = list_jsonl_files(projects_dir, Some(limit_floor.into()));
    // Keep only the files in the current listing: bounded, and never throws away
    // a live file's state.
    if let Ok(mut cache) = CLAUDE_CACHE.lock() {
        let live: std::collections::HashSet<&PathBuf> = files.iter().map(|(_, p)| p).collect();
        cache.retain(|p, _| !p.starts_with(projects_dir) || live.contains(p));
    }

    let mut by_id: HashMap<String, u64> = HashMap::new();
    let mut anonymous_tokens: u64 = 0;
    let mut newest_error: Option<ClaudeLimitError> = None;
    let mut newest_brief: Option<ClaudeLimitError> = None;
    let mut newest_success: Option<DateTime<Utc>> = None;
    let mut lower_bound = false;
    let mut newest_event: Option<DateTime<Utc>> = None;
    let mut limit_budget = CLAUDE_LIMIT_BYTES_TOTAL;
    let (mut attempted, mut failed) = (0usize, 0usize);
    for (mtime, path) in files {
        attempted += 1;
        let Ok(meta) = std::fs::metadata(&path) else {
            failed += 1;
            continue;
        };
        let Some(state) = claude_file_state(
            &path,
            &meta,
            cutoff,
            limit_floor,
            mtime >= cutoff_sys,
            &mut limit_budget,
        ) else {
            failed += 1;
            continue;
        };
        lower_bound |= state.lower_bound;
        if let Some(e) = state.newest_error {
            if newest_error.as_ref().is_none_or(|n| e.ts > n.ts) {
                newest_error = Some(e);
            }
        }
        if let Some(e) = state.newest_brief {
            if newest_brief.as_ref().is_none_or(|n| e.ts > n.ts) {
                newest_brief = Some(e);
            }
        }
        newest_success = newest_success.max(state.newest_success);
        for ev in state.events {
            if ev.ts > now + Duration::minutes(5) {
                continue;
            }
            newest_event = newest_event.max(Some(ev.ts));
            match ev.id {
                // Streaming lines repeat the id with growing output; the largest is the final.
                Some(id) => {
                    let slot = by_id.entry(id).or_insert(0);
                    *slot = (*slot).max(ev.tokens);
                }
                None => anonymous_tokens = anonymous_tokens.saturating_add(ev.tokens),
            }
        }
    }
    if attempted > 0 && failed == attempted {
        return unreadable_quota("claude_code", "claude_sessions");
    }
    let tokens: u64 = by_id
        .values()
        .fold(anonymous_tokens, |a, t| a.saturating_add(*t));

    // The usage limit is judged first; a brief rate limit counts only when no
    // usage limit is in force.
    let judge = |e: &Option<ClaudeLimitError>| {
        e.as_ref()
            .map(|e| (e.clone(), claude_limit_in_force(e, newest_success, now, tz)))
            .filter(|(_, (active, _))| *active)
    };
    let in_force = judge(&newest_error).or_else(|| judge(&newest_brief));
    let (limit, reset) = match in_force {
        Some((e, (_, reset))) => (Some(e), reset),
        None => (None, None),
    };

    let status = match &limit {
        Some(e) if e.usage_limit => QuotaStatus::OutOfUsage,
        Some(_) => QuotaStatus::RateLimited,
        None => QuotaStatus::Ok,
    };
    let mut parts = Vec::new();
    if let Some(e) = &limit {
        match (e.usage_limit, reset) {
            (true, Some(r)) => parts.push(format!("out of usage until {}", format_in(r, tz))),
            (true, None) => parts.push(format!("hit its usage limit at {}", format_in(e.ts, tz))),
            (false, _) => parts.push(format!("hit a rate limit at {}", format_in(e.ts, tz))),
        }
    }
    if tokens > 0 {
        parts.push(format!(
            "{}{} tokens in the last 5 hours",
            if lower_bound { "at least " } else { "" },
            format_compact_tokens(tokens)
        ));
    } else {
        parts.push("no use in the last 5 hours".to_string());
    }
    parts.push("limit not reported by Claude Code".to_string());
    WorkerQuota {
        worker_key: "claude_code".to_string(),
        windows: Vec::new(),
        resets_at: if status == QuotaStatus::OutOfUsage {
            reset.map(|r| r.to_rfc3339())
        } else {
            None
        },
        observed_at: newest_event
            .into_iter()
            .chain(limit.as_ref().map(|e| e.ts))
            .max()
            .map(|t| t.to_rfc3339()),
        // Always a figure once read: zero means "no use", not "unknown".
        tokens_5h: Some(tokens),
        tokens_5h_at_least: tokens > 0 && lower_bound,
        using_credits: false,
        dispatches_24h: 0,
        status,
        read_state: ReadState::Read,
        source: "claude_sessions".to_string(),
        summary: parts.join(" · "),
    }
    .with_dispatches(dispatches_24h)
}

fn format_compact_tokens(tokens: u64) -> String {
    if tokens >= 1_000_000 {
        format!("{:.1}M", tokens as f64 / 1_000_000.0)
    } else if tokens >= 1_000 {
        format!("{:.0}k", tokens as f64 / 1_000.0)
    } else {
        tokens.to_string()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use chrono::FixedOffset;
    use std::io::Write;

    const HALIFAX: i32 = -4 * 3600;

    fn halifax() -> FixedOffset {
        FixedOffset::east_opt(HALIFAX).unwrap()
    }

    fn at(s: &str) -> DateTime<Utc> {
        parse_rfc3339_utc(s).unwrap()
    }

    fn write_file(path: &Path, lines: &[String], mtime: DateTime<Utc>) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut f = File::create(path).unwrap();
        for l in lines {
            writeln!(f, "{l}").unwrap();
        }
        f.set_modified(mtime.into()).unwrap();
    }

    /// Real Codex `token_count` record shape (weekly-only plan: primary is 10080 minutes).
    fn codex_reading(ts: &str, used: f64, resets_epoch: i64) -> String {
        format!(
            "{{\"timestamp\":\"{ts}\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"rate_limits\":{{\"limit_id\":\"codex\",\"primary\":{{\"used_percent\":{used},\"window_minutes\":10080,\"resets_at\":{resets_epoch}}},\"secondary\":null,\"credits\":{{\"has_credits\":false,\"unlimited\":false,\"balance\":null}}}}}}}}"
        )
    }

    fn codex_premium_null(ts: &str) -> String {
        format!(
            "{{\"timestamp\":\"{ts}\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"rate_limits\":{{\"limit_id\":\"premium\",\"primary\":null,\"secondary\":null,\"credits\":{{\"has_credits\":false,\"unlimited\":false,\"balance\":null}}}}}}}}"
        )
    }

    fn codex_limit_hit(ts: &str) -> String {
        format!(
            "{{\"timestamp\":\"{ts}\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"task_complete\",\"last_agent_message\":null,\"error\":{{\"message\":\"You\u{2019}ve hit your usage limit. Visit https://example.invalid/usage to purchase more credits or try again at Dec 21st, 2026 7:00 PM.\",\"codex_error_info\":\"usage_limit_exceeded\"}}}}}}"
        )
    }

    const RESET_EPOCH: i64 = 1_797_894_031; // 2026-12-21T23:00:31Z, 7:00 PM in Halifax

    #[test]
    fn codex_picks_newest_record_timestamp_not_newest_file_mtime() {
        let tmp = tempfile::tempdir().unwrap();
        let now = at("2026-12-16T13:00:00Z");
        // Stale file: touched most recently, but its reading is hours old (83%).
        write_file(
            &tmp.path().join("2026/12/16/rollout-stale.jsonl"),
            &[codex_reading("2026-12-16T06:00:00.000Z", 83.0, RESET_EPOCH)],
            at("2026-12-16T12:55:00Z"),
        );
        // Older mtime, but it holds the later reading (94%).
        write_file(
            &tmp.path().join("2026/12/16/rollout-fresh.jsonl"),
            &[codex_reading("2026-12-16T09:44:42.099Z", 94.0, RESET_EPOCH)],
            at("2026-12-16T09:45:00Z"),
        );
        let q = read_codex_quota_at(tmp.path(), 0, now, &halifax());
        assert_eq!(q.windows.len(), 1);
        assert_eq!(q.windows[0].used_percent, 94.0);
        assert_eq!(q.windows[0].left_percent, 6.0);
        assert_eq!(q.status, QuotaStatus::NearLimit);
        assert_eq!(
            q.observed_at.as_deref(),
            Some("2026-12-16T09:44:42.099+00:00")
        );
        assert!(q.summary.contains("6% left (weekly)"), "{}", q.summary);
    }

    #[test]
    fn codex_weekly_only_window_is_labelled_weekly_not_5h() {
        let tmp = tempfile::tempdir().unwrap();
        write_file(
            &tmp.path().join("2026/12/16/a.jsonl"),
            &[codex_reading("2026-12-16T09:44:42.099Z", 40.0, RESET_EPOCH)],
            at("2026-12-16T09:45:00Z"),
        );
        let q = read_codex_quota_at(tmp.path(), 2, at("2026-12-16T10:00:00Z"), &halifax());
        assert_eq!(q.windows.len(), 1);
        assert_eq!(q.windows[0].label, "weekly");
        assert_eq!(q.windows[0].window_minutes, Some(10080));
        assert_eq!(q.status, QuotaStatus::Ok);
        assert_eq!(q.dispatches_24h, 2);
        assert_eq!(q.headroom_bucket(), Some(4));
        let json = serde_json::to_string(&q).unwrap();
        assert!(!json.contains("5h") && !json.contains("7d"), "{json}");
    }

    #[test]
    fn codex_limit_hit_means_out_of_usage_until_the_window_reset() {
        let tmp = tempfile::tempdir().unwrap();
        write_file(
            &tmp.path().join("2026/12/16/a.jsonl"),
            &[
                codex_reading("2026-12-16T09:44:42.099Z", 94.0, RESET_EPOCH),
                codex_limit_hit("2026-12-16T12:12:07.004Z"),
                codex_premium_null("2026-12-16T12:12:08.000Z"),
            ],
            at("2026-12-16T12:12:09Z"),
        );
        let q = read_codex_quota_at(tmp.path(), 0, at("2026-12-16T13:00:00Z"), &halifax());
        assert_eq!(q.status, QuotaStatus::OutOfUsage);
        assert!(q.is_out_of_usage());
        assert!(q.windows.is_empty());
        // Codex's own "try again at" time (7:00 PM Halifax), not the window's.
        assert_eq!(q.resets_at_utc(), Some(at("2026-12-21T23:00:00Z")));
        assert!(
            q.summary
                .contains("out of usage until Mon, Dec 21, 7:00 PM"),
            "{}",
            q.summary
        );
    }

    #[test]
    fn codex_limit_without_a_window_falls_back_to_the_message_time() {
        let tmp = tempfile::tempdir().unwrap();
        write_file(
            &tmp.path().join("2026/12/16/a.jsonl"),
            &[codex_limit_hit("2026-12-16T12:12:07.004Z")],
            at("2026-12-16T12:12:09Z"),
        );
        let q = read_codex_quota_at(tmp.path(), 0, at("2026-12-16T13:00:00Z"), &halifax());
        assert_eq!(q.status, QuotaStatus::OutOfUsage);
        assert_eq!(q.resets_at_utc(), Some(at("2026-12-21T23:00:00Z")));
    }

    #[test]
    fn codex_limit_then_reset_passed_reports_unknown_never_the_stale_figure() {
        let tmp = tempfile::tempdir().unwrap();
        write_file(
            &tmp.path().join("2026/12/16/a.jsonl"),
            &[
                codex_reading("2026-12-16T09:44:42.099Z", 94.0, RESET_EPOCH),
                codex_limit_hit("2026-12-16T12:12:07.004Z"),
            ],
            at("2026-12-16T12:12:09Z"),
        );
        let q = read_codex_quota_at(tmp.path(), 0, at("2026-12-22T01:00:00Z"), &halifax());
        assert_eq!(q.status, QuotaStatus::Unknown);
        assert!(q.windows.is_empty());
        assert!(q.resets_at.is_none());
        assert!(
            !q.summary.contains("94") && !q.summary.contains("6% left"),
            "{}",
            q.summary
        );
    }

    #[test]
    fn codex_reading_whose_window_has_reset_is_not_shown() {
        let tmp = tempfile::tempdir().unwrap();
        write_file(
            &tmp.path().join("2026/12/16/a.jsonl"),
            &[codex_reading("2026-12-16T09:44:42.099Z", 94.0, RESET_EPOCH)],
            at("2026-12-16T09:45:00Z"),
        );
        let q = read_codex_quota_at(tmp.path(), 0, at("2026-12-25T00:00:00Z"), &halifax());
        assert_eq!(q.status, QuotaStatus::Unknown);
        assert!(q.windows.is_empty());
    }

    #[test]
    fn codex_later_reading_clears_the_out_of_usage_state() {
        let tmp = tempfile::tempdir().unwrap();
        write_file(
            &tmp.path().join("2026/12/16/a.jsonl"),
            &[
                codex_reading("2026-12-16T09:44:42.099Z", 94.0, RESET_EPOCH),
                codex_limit_hit("2026-12-16T12:12:07.004Z"),
                codex_premium_null("2026-12-16T12:12:08.000Z"),
                // The owner bought credits: a fresh reading with percentages.
                codex_reading("2026-12-16T15:00:00.000Z", 12.0, RESET_EPOCH),
            ],
            at("2026-12-16T15:00:01Z"),
        );
        let q = read_codex_quota_at(tmp.path(), 0, at("2026-12-16T15:30:00Z"), &halifax());
        assert_eq!(q.status, QuotaStatus::Ok);
        assert_eq!(q.windows[0].left_percent, 88.0);
    }

    #[test]
    fn codex_null_window_record_neither_clears_nor_displaces_a_reading() {
        let tmp = tempfile::tempdir().unwrap();
        write_file(
            &tmp.path().join("2026/12/16/a.jsonl"),
            &[
                codex_reading("2026-12-16T09:44:42.099Z", 50.0, RESET_EPOCH),
                codex_premium_null("2026-12-16T10:00:00.000Z"),
            ],
            at("2026-12-16T10:00:01Z"),
        );
        let q = read_codex_quota_at(tmp.path(), 0, at("2026-12-16T10:30:00Z"), &halifax());
        assert_eq!(q.windows[0].used_percent, 50.0);
    }

    #[test]
    fn try_again_message_parses_ordinals_in_local_time() {
        let m = |s: &str| parse_try_again_at(&format!("x or try again at {s}."), &halifax());
        assert_eq!(
            m("Dec 21st, 2026 7:00 PM"),
            Some(at("2026-12-21T23:00:00Z"))
        );
        assert_eq!(m("Jan 2nd, 2027 9:30 AM"), Some(at("2027-01-02T13:30:00Z")));
        assert_eq!(
            m("Jan 3rd, 2027 12:05 PM"),
            Some(at("2027-01-03T16:05:00Z"))
        );
        assert_eq!(
            m("Jan 14th, 2027 1:00 AM"),
            Some(at("2027-01-14T05:00:00Z"))
        );
        assert_eq!(m("someday"), None);
    }

    #[test]
    fn window_labels_are_plain() {
        assert_eq!(window_label(Some(300)), "5-hour");
        assert_eq!(window_label(Some(10080)), "weekly");
        assert_eq!(window_label(Some(1440)), "24-hour");
        assert_eq!(window_label(Some(4320)), "3-day");
        assert_eq!(window_label(Some(90)), "90-minute");
        assert_eq!(window_label(None), "usage");
    }

    #[test]
    fn listing_finds_the_newest_files_even_with_more_than_the_old_scan_cap() {
        let tmp = tempfile::tempdir().unwrap();
        let base = at("2026-12-16T12:00:00Z");
        // 400 files (the old cap was 200) spread over many directories.
        for i in 0..400i64 {
            let p = tmp
                .path()
                .join(format!("p{}", i % 37))
                .join(format!("s{i}.jsonl"));
            write_file(&p, &["{}".to_string()], base - Duration::minutes(400 - i));
        }
        let files = list_jsonl_files(tmp.path(), None);
        assert_eq!(files.len(), 400);
        assert!(files[0].1.ends_with("s399.jsonl"));
        assert!(files[1].1.ends_with("s398.jsonl"));
    }

    #[test]
    fn backward_reader_visits_every_line_across_chunk_boundaries() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("big.jsonl");
        let mut lines = Vec::new();
        for i in 0..40usize {
            // Lines of very different sizes, some larger than a chunk.
            let pad = "x".repeat(if i % 7 == 0 {
                1_200_000
            } else {
                30_000 + i * 977
            });
            lines.push(format!("{{\"i\":{i},\"pad\":\"{pad}\"}}"));
        }
        write_file(&path, &lines, at("2026-12-16T12:00:00Z"));
        let mut seen = Vec::new();
        let (how, _) = for_each_line_backwards(
            &path,
            std::fs::metadata(&path).unwrap().len(),
            u64::MAX,
            |l| {
                let v: serde_json::Value = serde_json::from_str(l).expect("whole line");
                seen.push(v["i"].as_u64().unwrap());
                true
            },
        );
        assert_eq!(how, ScanEnd::Done);
        let want: Vec<u64> = (0..40).rev().collect();
        assert_eq!(seen, want);
    }

    // ── Claude Code ──

    fn claude_assistant(ts: DateTime<Utc>, id: &str, input: u64, output: u64) -> String {
        format!(
            "{{\"type\":\"assistant\",\"timestamp\":\"{}\",\"message\":{{\"id\":\"{id}\",\"usage\":{{\"input_tokens\":{input},\"output_tokens\":{output},\"cache_creation_input_tokens\":0,\"cache_read_input_tokens\":9000000}}}}}}",
            ts.to_rfc3339()
        )
    }

    fn claude_limit_error(ts: DateTime<Utc>) -> String {
        format!(
            "{{\"type\":\"assistant\",\"timestamp\":\"{}\",\"error\":\"rate_limit\",\"apiError\":\"usage_limit_reached\",\"isApiErrorMessage\":true,\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"You've hit your limit\"}}]}}}}",
            ts.to_rfc3339()
        )
    }

    #[test]
    fn claude_counts_each_message_once_when_logged_on_several_lines() {
        let tmp = tempfile::tempdir().unwrap();
        let now = at("2026-12-16T13:00:00Z");
        let t = now - Duration::hours(1);
        // One message streamed over three lines with growing output, plus a resumed
        // copy of it in a second file, plus another message.
        write_file(
            &tmp.path().join("proj/a.jsonl"),
            &[
                // Logs are append-only, so the 8-hour-old message comes first.
                claude_assistant(now - Duration::hours(8), "msg_old", 999_999, 1),
                claude_assistant(t, "msg_1", 1000, 10),
                claude_assistant(t, "msg_1", 1000, 40),
                claude_assistant(t, "msg_1", 1000, 500),
                claude_assistant(t + Duration::minutes(1), "msg_2", 200, 300),
            ],
            now - Duration::minutes(10),
        );
        write_file(
            &tmp.path().join("proj/b.jsonl"),
            &[claude_assistant(t, "msg_1", 1000, 500)],
            now - Duration::minutes(20),
        );
        let q = read_claude_quota_at(tmp.path(), 0, now, &halifax());
        assert_eq!(q.tokens_5h, Some(1500 + 500));
        assert!(!q.tokens_5h_at_least);
        assert!(q.windows.is_empty());
        assert_eq!(q.status, QuotaStatus::Ok);
        assert!(
            q.summary.contains("2k tokens in the last 5 hours"),
            "{}",
            q.summary
        );
        assert!(q.summary.contains("limit not reported"), "{}", q.summary);
    }

    #[test]
    fn claude_reads_the_whole_five_hours_of_a_long_session() {
        let tmp = tempfile::tempdir().unwrap();
        let now = at("2026-12-16T13:00:00Z");
        let mut lines = Vec::new();
        // Early in the window, then ~2 MB of later lines (beyond the old 256 KB tail).
        lines.push(claude_assistant(now - Duration::hours(4), "early", 7000, 0));
        for i in 0..4000 {
            let pad = "y".repeat(500);
            lines.push(format!(
                "{{\"type\":\"user\",\"timestamp\":\"{}\",\"pad\":\"{pad}\"}}",
                (now - Duration::hours(3) + Duration::seconds(i)).to_rfc3339()
            ));
        }
        lines.push(claude_assistant(
            now - Duration::minutes(5),
            "late",
            3000,
            0,
        ));
        write_file(
            &tmp.path().join("proj/long.jsonl"),
            &lines,
            now - Duration::minutes(5),
        );
        let q = read_claude_quota_at(tmp.path(), 0, now, &halifax());
        assert_eq!(q.tokens_5h, Some(10_000));
    }

    #[test]
    fn claude_limit_error_counts_until_a_later_reply_or_five_hours() {
        let tmp = tempfile::tempdir().unwrap();
        let now = at("2026-12-16T13:00:00Z");
        write_file(
            &tmp.path().join("proj/a.jsonl"),
            &[
                claude_assistant(now - Duration::hours(2), "m1", 100, 100),
                claude_limit_error(now - Duration::hours(1)),
            ],
            now - Duration::hours(1),
        );
        let q = read_claude_quota_at(tmp.path(), 0, now, &halifax());
        // A plan usage limit ranks like Codex's out of usage.
        assert_eq!(q.status, QuotaStatus::OutOfUsage);
        assert!(q.summary.contains("usage limit"), "{}", q.summary);

        // A later successful reply clears it.
        write_file(
            &tmp.path().join("proj/a.jsonl"),
            &[
                claude_assistant(now - Duration::hours(2), "m1", 100, 100),
                claude_limit_error(now - Duration::hours(1)),
                claude_assistant(now - Duration::minutes(10), "m2", 100, 100),
            ],
            now - Duration::minutes(10),
        );
        let q = read_claude_quota_at(tmp.path(), 0, now, &halifax());
        assert_eq!(q.status, QuotaStatus::Ok);

        // A limit whose message names no reset is held only for a short, documented
        // time: six hours later it is forgotten.
        let tmp2 = tempfile::tempdir().unwrap();
        write_file(
            &tmp2.path().join("proj/a.jsonl"),
            &[claude_limit_error(now - Duration::hours(6))],
            now - Duration::hours(6),
        );
        let q = read_claude_quota_at(tmp2.path(), 0, now, &halifax());
        assert_eq!(q.status, QuotaStatus::Ok);
    }

    #[test]
    fn claude_auth_time_limit_text_is_not_a_usage_limit() {
        let tmp = tempfile::tempdir().unwrap();
        let now = at("2026-12-16T13:00:00Z");
        let line = format!(
            "{{\"type\":\"assistant\",\"timestamp\":\"{}\",\"error\":\"authentication_failed\",\"isApiErrorMessage\":true,\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"Login reached its time limit\"}}]}}}}",
            (now - Duration::minutes(5)).to_rfc3339()
        );
        write_file(
            &tmp.path().join("p/a.jsonl"),
            &[line],
            now - Duration::minutes(5),
        );
        let q = read_claude_quota_at(tmp.path(), 3, now, &halifax());
        assert!(!q.is_out_of_usage());
        assert_eq!(q.status, QuotaStatus::Ok);
        assert_eq!(q.tokens_5h, Some(0));
    }

    #[test]
    fn dispatch_only_quota_is_unknown_not_healthy() {
        let q = read_dispatch_only_quota("cursor", 0);
        assert_eq!(q.status, QuotaStatus::Unknown);
        assert!(q.windows.is_empty() && q.tokens_5h.is_none());
    }

    #[test]
    fn format_capacity_summary_lists_only_available_workers() {
        let mut quotas = HashMap::new();
        let mut codex = read_dispatch_only_quota("codex", 1);
        codex.status = QuotaStatus::OutOfUsage;
        codex.summary = "out of usage until Mon, Dec 21, 7:00 PM".to_string();
        quotas.insert("codex".to_string(), codex);
        quotas.insert("cursor".to_string(), read_dispatch_only_quota("cursor", 0));

        let mut avail = HashMap::new();
        avail.insert("codex".to_string(), true);
        avail.insert("cursor".to_string(), false);

        let summary = format_capacity_summary(&quotas, &avail).unwrap();
        assert!(summary.contains("codex [OUT OF USAGE]"));
        assert!(!summary.contains("cursor"));
    }

    // ── Codex: lifting an out-of-usage state (B1) ──

    /// Real `task_complete` shape without an error; `started_at` is epoch seconds.
    fn codex_turn_ok(ts: &str, started_epoch: i64) -> String {
        format!(
            "{{\"timestamp\":\"{ts}\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"task_complete\",\"turn_id\":\"t\",\"last_agent_message\":\"done\",\"error\":null,\"started_at\":{started_epoch},\"completed_at\":{started_epoch}}}}}"
        )
    }

    fn codex_credits_reading(ts: &str, used: f64, credits: &str) -> String {
        format!(
            "{{\"timestamp\":\"{ts}\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"rate_limits\":{{\"limit_id\":\"codex\",\"primary\":{{\"used_percent\":{used},\"window_minutes\":10080,\"resets_at\":{RESET_EPOCH}}},\"secondary\":null,\"credits\":{credits}}}}}}}"
        )
    }

    fn epoch(s: &str) -> i64 {
        at(s).timestamp()
    }

    #[test]
    fn codex_success_after_the_limit_lifts_out_of_usage() {
        let tmp = tempfile::tempdir().unwrap();
        write_file(
            &tmp.path().join("2026/12/16/a.jsonl"),
            &[
                codex_reading("2026-12-16T09:44:42.099Z", 94.0, RESET_EPOCH),
                codex_limit_hit("2026-12-16T12:12:07.004Z"),
                codex_turn_ok("2026-12-16T15:30:00.000Z", epoch("2026-12-16T15:20:00Z")),
            ],
            at("2026-12-16T15:30:01Z"),
        );
        let q = read_codex_quota_at(tmp.path(), 0, at("2026-12-16T16:00:00Z"), &halifax());
        assert_eq!(q.status, QuotaStatus::Unknown);
        assert!(!q.is_out_of_usage());
        assert!(q.windows.is_empty());
        assert!(q.summary.contains("ran successfully"), "{}", q.summary);
    }

    #[test]
    fn codex_failed_turn_after_a_success_is_still_out_of_usage() {
        let tmp = tempfile::tempdir().unwrap();
        write_file(
            &tmp.path().join("2026/12/16/a.jsonl"),
            &[
                codex_reading("2026-12-16T09:44:42.099Z", 94.0, RESET_EPOCH),
                codex_turn_ok("2026-12-16T11:00:00.000Z", epoch("2026-12-16T10:50:00Z")),
                codex_limit_hit("2026-12-16T12:12:07.004Z"),
            ],
            at("2026-12-16T12:12:09Z"),
        );
        let q = read_codex_quota_at(tmp.path(), 0, at("2026-12-16T13:00:00Z"), &halifax());
        assert_eq!(q.status, QuotaStatus::OutOfUsage);
    }

    #[test]
    fn codex_replayed_or_interrupted_turns_do_not_lift_the_limit() {
        // What a replay or an interrupted turn can leave in the log after the block:
        // a clean turn from before it (replayed under a new record time), token
        // usage from the aborted turn, the null-window premium record, and the
        // abort marker itself. None of them is proof the limit has lifted.
        let token_usage = "{\"timestamp\":\"2026-12-16T14:03:00.000Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\"last_token_usage\":{\"total_tokens\":5400}}}}".to_string();
        let aborted = "{\"timestamp\":\"2026-12-16T14:05:00.000Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"turn_aborted\",\"reason\":\"interrupted\"}}".to_string();
        let base = |extra: Vec<String>| {
            let mut lines = vec![
                codex_reading("2026-12-16T09:44:42.099Z", 94.0, RESET_EPOCH),
                codex_limit_hit("2026-12-16T12:12:07.004Z"),
                codex_premium_null("2026-12-16T12:12:08.000Z"),
                // A forked session replays an old successful turn: new record time,
                // but the turn began before the limit.
                codex_turn_ok("2026-12-16T14:00:00.000Z", epoch("2026-12-16T10:50:00Z")),
                token_usage.clone(),
                aborted.clone(),
            ];
            lines.extend(extra);
            codex_state_with(lines, "2026-12-16T15:00:00Z")
        };
        assert_eq!(base(vec![]).status, QuotaStatus::OutOfUsage);
        // The same file with one real turn that began after the block does lift it,
        // so the assertion above is about those records and not about the fixture.
        let lifted = base(vec![codex_turn_ok(
            "2026-12-16T14:30:00.000Z",
            epoch("2026-12-16T14:10:00Z"),
        )]);
        assert!(!lifted.is_out_of_usage(), "{lifted:?}");
    }

    #[test]
    fn codex_window_at_100_percent_is_out_until_a_later_success_or_credits() {
        let none = r#"{"has_credits":false,"unlimited":false,"balance":null}"#;
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("2026/12/16/a.jsonl");
        write_file(
            &p,
            &[codex_credits_reading(
                "2026-12-16T09:44:42.099Z",
                100.0,
                none,
            )],
            at("2026-12-16T09:45:00Z"),
        );
        let now = at("2026-12-16T10:00:00Z");
        let q = read_codex_quota_at(tmp.path(), 0, now, &halifax());
        assert_eq!(q.status, QuotaStatus::OutOfUsage);
        assert_eq!(q.resets_at_utc(), Some(at("2026-12-21T23:00:31Z")));

        // A turn that began after the reading and finished cleanly: it works.
        write_file(
            &tmp.path().join("2026/12/16/b.jsonl"),
            &[codex_turn_ok(
                "2026-12-16T09:58:00.000Z",
                epoch("2026-12-16T09:50:00Z"),
            )],
            at("2026-12-16T09:58:01Z"),
        );
        let q = read_codex_quota_at(tmp.path(), 0, now, &halifax());
        assert!(!q.is_out_of_usage(), "{q:?}");
    }

    #[test]
    fn codex_usable_credits_mean_using_credits_not_out_of_usage() {
        let has = r#"{"has_credits":true,"unlimited":false,"balance":"12.50"}"#;
        let tmp = tempfile::tempdir().unwrap();
        write_file(
            &tmp.path().join("2026/12/16/a.jsonl"),
            &[
                codex_reading("2026-12-16T09:44:42.099Z", 94.0, RESET_EPOCH),
                codex_limit_hit("2026-12-16T12:12:07.004Z"),
                // The record after a top-up: windows null, credits usable.
                format!(
                    "{{\"timestamp\":\"2026-12-16T15:00:00.000Z\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"rate_limits\":{{\"limit_id\":\"premium\",\"primary\":null,\"secondary\":null,\"credits\":{has}}}}}}}"
                ),
            ],
            at("2026-12-16T15:00:01Z"),
        );
        let q = read_codex_quota_at(tmp.path(), 0, at("2026-12-16T15:10:00Z"), &halifax());
        assert_eq!(q.status, QuotaStatus::Ok);
        assert!(q.using_credits);
        assert!(q.summary.contains("using credits"), "{}", q.summary);

        // 100% on the plan with credits in the same record.
        let tmp2 = tempfile::tempdir().unwrap();
        write_file(
            &tmp2.path().join("2026/12/16/a.jsonl"),
            &[codex_credits_reading(
                "2026-12-16T09:44:42.099Z",
                100.0,
                has,
            )],
            at("2026-12-16T09:45:00Z"),
        );
        let q = read_codex_quota_at(tmp2.path(), 0, at("2026-12-16T10:00:00Z"), &halifax());
        assert!(q.using_credits && !q.is_out_of_usage());
    }

    #[test]
    fn credits_are_read_defensively() {
        let j = |s: &str| serde_json::from_str::<serde_json::Value>(s).unwrap();
        assert!(!credits_usable(&j(r#"{"has_credits":false}"#)));
        assert!(credits_usable(&j(
            r#"{"has_credits":true,"unlimited":true}"#
        )));
        assert!(credits_usable(&j(r#"{"has_credits":true,"balance":3}"#)));
        assert!(credits_usable(&j(
            r#"{"has_credits":true,"balance":"0.5"}"#
        )));
        assert!(!credits_usable(&j(r#"{"has_credits":true,"balance":"0"}"#)));
        assert!(credits_usable(&j(r#"{"has_credits":true,"balance":null}"#)));
        assert!(!credits_usable(&j(r#"{}"#)));
    }

    // ── Claude: incremental cache, ordering, limits (B2) ──

    fn append_lines(path: &Path, lines: &[String], mtime: DateTime<Utc>) {
        let mut f = std::fs::OpenOptions::new().append(true).open(path).unwrap();
        for l in lines {
            writeln!(f, "{l}").unwrap();
        }
        f.set_modified(mtime.into()).unwrap();
    }

    fn parsed() -> usize {
        LINES_PARSED.with(|c| c.get())
    }

    #[test]
    fn claude_refresh_reads_only_appended_lines() {
        let tmp = tempfile::tempdir().unwrap();
        let now = at("2026-12-16T13:00:00Z");
        let p = tmp.path().join("proj/a.jsonl");
        let first: Vec<String> = (0..200)
            .map(|i| claude_assistant(now - Duration::minutes(200 - i), &format!("m{i}"), 10, 0))
            .collect();
        write_file(&p, &first, now - Duration::minutes(1));
        let q = read_claude_quota_at(tmp.path(), 0, now, &halifax());
        assert_eq!(q.tokens_5h, Some(2000));

        // Three new lines and one still being written (no newline yet).
        let before = parsed();
        append_lines(
            &p,
            &(0..3)
                .map(|i| claude_assistant(now, &format!("n{i}"), 5, 0))
                .collect::<Vec<_>>(),
            now,
        );
        {
            let mut f = std::fs::OpenOptions::new().append(true).open(&p).unwrap();
            write!(f, "{}", claude_assistant(now, "partial", 1000, 0)).unwrap();
        }
        let q = read_claude_quota_at(tmp.path(), 0, now + Duration::seconds(30), &halifax());
        assert_eq!(q.tokens_5h, Some(2015), "partial line must not count yet");
        assert_eq!(
            parsed() - before,
            3,
            "only the appended complete lines were examined"
        );

        // Finishing the partial line counts it, and still only that line is read.
        let before = parsed();
        {
            let mut f = std::fs::OpenOptions::new().append(true).open(&p).unwrap();
            writeln!(f).unwrap();
        }
        let q = read_claude_quota_at(tmp.path(), 0, now + Duration::seconds(60), &halifax());
        assert_eq!(q.tokens_5h, Some(3015));
        assert_eq!(parsed() - before, 1);

        // Nothing appended: nothing read.
        let before = parsed();
        read_claude_quota_at(tmp.path(), 0, now + Duration::seconds(90), &halifax());
        assert_eq!(parsed() - before, 0);
    }

    #[test]
    fn claude_cache_rescans_when_a_file_shrinks_and_ages_out_old_events() {
        let tmp = tempfile::tempdir().unwrap();
        let now = at("2026-12-16T13:00:00Z");
        let p = tmp.path().join("proj/a.jsonl");
        write_file(
            &p,
            &[
                claude_assistant(
                    now - Duration::hours(4) - Duration::minutes(50),
                    "old",
                    1000,
                    0,
                ),
                claude_assistant(now - Duration::minutes(10), "new", 100, 0),
                claude_assistant(now - Duration::minutes(9), "newer", 100, 0),
            ],
            now - Duration::minutes(9),
        );
        let q = read_claude_quota_at(tmp.path(), 0, now, &halifax());
        assert_eq!(q.tokens_5h, Some(1200));
        // Ten minutes later the oldest message has left the 5-hour window.
        let later = now + Duration::minutes(15);
        let q = read_claude_quota_at(tmp.path(), 0, later, &halifax());
        assert_eq!(q.tokens_5h, Some(200));
        // The file is replaced by a shorter one: rebuilt from scratch.
        write_file(
            &p,
            &[claude_assistant(later - Duration::minutes(1), "only", 7, 0)],
            later - Duration::minutes(1),
        );
        let q = read_claude_quota_at(tmp.path(), 0, later, &halifax());
        assert_eq!(q.tokens_5h, Some(7));
    }

    #[test]
    fn claude_scan_survives_out_of_order_lines_from_resumed_sessions() {
        let tmp = tempfile::tempdir().unwrap();
        let now = at("2026-12-16T13:00:00Z");
        write_file(
            &tmp.path().join("proj/a.jsonl"),
            &[
                claude_assistant(now - Duration::hours(1), "a", 100, 0),
                // History copied in from the session this one was resumed from.
                claude_assistant(now - Duration::hours(30), "old1", 9999, 0),
                claude_assistant(now - Duration::hours(29), "old2", 9999, 0),
                claude_assistant(now - Duration::minutes(5), "b", 200, 0),
            ],
            now - Duration::minutes(5),
        );
        let q = read_claude_quota_at(tmp.path(), 0, now, &halifax());
        assert_eq!(q.tokens_5h, Some(300));
    }

    fn claude_error_text(ts: DateTime<Utc>, api_error: &str, text: &str) -> String {
        format!(
            "{{\"type\":\"assistant\",\"timestamp\":\"{}\",\"error\":\"rate_limit\",\"apiError\":\"{api_error}\",\"isApiErrorMessage\":true,\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"{text}\"}}]}}}}",
            ts.to_rfc3339()
        )
    }

    #[test]
    fn claude_usage_limit_reads_its_reset_and_clears_when_it_passes() {
        let tmp = tempfile::tempdir().unwrap();
        // Logged Dec 16 10:00 Halifax; resets Dec 16 at 7pm Halifax (23:00Z).
        let logged = at("2026-12-16T14:00:00Z");
        write_file(
            &tmp.path().join("proj/a.jsonl"),
            &[
                claude_assistant(logged - Duration::minutes(5), "m1", 100, 0),
                claude_error_text(
                    logged,
                    "usage_limit_reached",
                    "You've hit your limit · resets Dec 16 at 7pm (America/Halifax)",
                ),
            ],
            logged,
        );
        let q = read_claude_quota_at(tmp.path(), 0, logged + Duration::minutes(5), &halifax());
        assert_eq!(q.status, QuotaStatus::OutOfUsage);
        assert_eq!(q.resets_at_utc(), Some(at("2026-12-16T23:00:00Z")));
        assert!(q.summary.contains("out of usage until"), "{}", q.summary);
        // Past the stated reset it no longer applies.
        let q = read_claude_quota_at(tmp.path(), 0, at("2026-12-16T23:30:00Z"), &halifax());
        assert!(!q.is_out_of_usage());
    }

    #[test]
    fn claude_transient_rate_limit_is_rate_limited_not_out_of_usage() {
        let tmp = tempfile::tempdir().unwrap();
        let now = at("2026-12-16T13:00:00Z");
        write_file(
            &tmp.path().join("proj/a.jsonl"),
            &[claude_error_text(
                now - Duration::minutes(2),
                "rate_limit_error",
                "Slow down",
            )],
            now,
        );
        let q = read_claude_quota_at(tmp.path(), 0, now, &halifax());
        assert_eq!(q.status, QuotaStatus::RateLimited);
    }

    #[test]
    fn claude_reset_text_parses_without_a_year() {
        let logged = at("2026-12-30T12:00:00Z");
        let r = parse_claude_reset(
            "x · resets Jan 2 at 7:30am (America/Halifax)",
            logged,
            &halifax(),
        );
        assert_eq!(r, Some(at("2027-01-02T11:30:00Z")));
        assert_eq!(
            parse_claude_reset("no reset here", logged, &halifax()),
            None
        );
    }

    #[test]
    fn second_codex_worker_is_recognised_by_its_program() {
        assert_eq!(
            adapter_for("codex_work", Some("/usr/local/bin/codex")),
            Some(Adapter::Codex)
        );
        assert_eq!(adapter_for("alt", Some("claude")), Some(Adapter::Claude));
        assert_eq!(adapter_for("codex", None), Some(Adapter::Codex));
        assert_eq!(adapter_for("cursor", Some("cursor-agent")), None);
    }

    #[test]
    fn dispatch_count_is_applied_per_caller_to_a_shared_reading() {
        let q = read_dispatch_only_quota("cursor", 0).with_dispatches(3);
        assert_eq!(q.dispatches_24h, 3);
        assert!(q.summary.contains("3 dispatches"), "{}", q.summary);
        let mut c = read_dispatch_only_quota("codex", 0);
        c.source = "codex_sessions".into();
        c.summary = "6% left (weekly)".into();
        let c = c.with_dispatches(2);
        assert_eq!(c.summary, "6% left (weekly) · 2 dispatches (24h)");
    }

    // The review's minor 10 (the benchmark-only partner) is deliberately skipped:
    // this benchmark is opt-in and ignored, and nothing else depends on it.
    /// Opt-in timing on a real log directory: set PERMAGENT_QUOTA_BENCH_CLAUDE to a
    /// projects dir and run with --ignored --nocapture. Prints numbers only.
    #[test]
    #[ignore]
    fn bench_claude_scan_on_a_real_directory() {
        let Some(dir) = std::env::var_os("PERMAGENT_QUOTA_BENCH_CLAUDE") else {
            return;
        };
        let dir = PathBuf::from(dir);
        let now = Utc::now();
        let t = std::time::Instant::now();
        let q = read_claude_quota_at(&dir, 0, now, &Local);
        let first = t.elapsed();
        let t = std::time::Instant::now();
        let _ = read_claude_quota_at(&dir, 0, Utc::now(), &Local);
        let refresh = t.elapsed();
        let files = list_jsonl_files(&dir, Some((now - Duration::hours(5)).into()));
        let bytes: u64 = files
            .iter()
            .filter_map(|(_, p)| std::fs::metadata(p).ok())
            .map(|m| m.len())
            .sum();
        println!(
            "BENCH first_scan_ms={} refresh_ms={} files={} bytes={} tokens_present={}",
            first.as_millis(),
            refresh.as_millis(),
            files.len(),
            bytes,
            q.tokens_5h.is_some()
        );
    }

    // ── Round two: stricter Codex rules ──

    /// A clean-or-not turn record with explicit start time and reply text.
    fn codex_turn(ts: &str, started_epoch: Option<i64>, reply: Option<&str>) -> String {
        let started = started_epoch.map_or(String::new(), |e| format!("\"started_at\":{e},"));
        let msg = reply.map_or("null".to_string(), |m| format!("\"{m}\""));
        format!(
            "{{\"timestamp\":\"{ts}\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"task_complete\",\"turn_id\":\"t\",{started}\"last_agent_message\":{msg},\"error\":null}}}}"
        )
    }

    fn codex_state_with(lines: Vec<String>, now: &str) -> WorkerQuota {
        let tmp = tempfile::tempdir().unwrap();
        write_file(
            &tmp.path().join("2026/12/16/a.jsonl"),
            &lines,
            at("2026-12-16T20:00:00Z"),
        );
        read_codex_quota_at(tmp.path(), 0, at(now), &halifax())
    }

    #[test]
    fn an_older_straddling_turn_does_not_hide_a_newer_one_that_began_after_the_block() {
        let q = codex_state_with(
            vec![
                codex_limit_hit("2026-12-16T12:00:00.000Z"),
                // Began before the block, finished after it, and finished LAST.
                codex_turn(
                    "2026-12-16T12:30:00.000Z",
                    Some(epoch("2026-12-16T11:50:00Z")),
                    Some("done"),
                ),
                // Began after the block and finished earlier than the straddler.
                codex_turn(
                    "2026-12-16T12:20:00.000Z",
                    Some(epoch("2026-12-16T12:10:00Z")),
                    Some("done"),
                ),
            ],
            "2026-12-16T13:00:00Z",
        );
        assert!(!q.is_out_of_usage(), "{q:?}");
    }

    #[test]
    fn a_turn_with_no_start_time_or_no_reply_does_not_lift_the_block() {
        let no_start = codex_state_with(
            vec![
                codex_limit_hit("2026-12-16T12:00:00.000Z"),
                codex_turn("2026-12-16T12:30:00.000Z", None, Some("done")),
            ],
            "2026-12-16T13:00:00Z",
        );
        assert!(no_start.is_out_of_usage());
        let no_reply = codex_state_with(
            vec![
                codex_limit_hit("2026-12-16T12:00:00.000Z"),
                codex_turn(
                    "2026-12-16T12:30:00.000Z",
                    Some(epoch("2026-12-16T12:20:00Z")),
                    None,
                ),
            ],
            "2026-12-16T13:00:00Z",
        );
        assert!(no_reply.is_out_of_usage());
        let empty_reply = codex_state_with(
            vec![
                codex_limit_hit("2026-12-16T12:00:00.000Z"),
                codex_turn(
                    "2026-12-16T12:30:00.000Z",
                    Some(epoch("2026-12-16T12:20:00Z")),
                    Some("  "),
                ),
            ],
            "2026-12-16T13:00:00Z",
        );
        assert!(empty_reply.is_out_of_usage());
    }

    #[test]
    fn a_limit_event_replayed_by_a_forked_session_does_not_block_again() {
        // The record is stamped today, but the failed turn itself finished on Dec 10
        // and its own message said to try again on Dec 11.
        let replayed = format!(
            "{{\"timestamp\":\"2026-12-16T12:00:00.000Z\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"task_complete\",\"completed_at\":{},\"last_agent_message\":null,\"error\":{{\"message\":\"try again at Dec 11th, 2026 7:00 PM.\",\"codex_error_info\":\"usage_limit_exceeded\"}}}}}}",
            epoch("2026-12-10T15:00:00Z")
        );
        let q = codex_state_with(vec![replayed], "2026-12-16T13:00:00Z");
        assert!(!q.is_out_of_usage(), "{q:?}");
    }

    #[test]
    fn codex_try_again_time_beats_a_stale_window() {
        let q = codex_state_with(
            vec![
                // A window from before, resetting on Dec 25.
                codex_reading(
                    "2026-12-16T09:44:42.099Z",
                    94.0,
                    epoch("2026-12-25T23:00:00Z"),
                ),
                codex_limit_hit("2026-12-16T12:12:07.004Z"),
            ],
            "2026-12-16T13:00:00Z",
        );
        assert_eq!(q.resets_at_utc(), Some(at("2026-12-21T23:00:00Z")));
    }

    // ── Round two: reader robustness ──

    #[test]
    fn a_file_replaced_or_rewritten_in_place_is_read_again() {
        let tmp = tempfile::tempdir().unwrap();
        let now = at("2026-12-16T13:00:00Z");
        let p = tmp.path().join("proj/a.jsonl");
        let lines = |tag: &str, n: u64| -> Vec<String> {
            (0..20)
                .map(|i| {
                    claude_assistant(now - Duration::minutes(60 - i), &format!("{tag}{i}"), n, 0)
                })
                .collect()
        };
        write_file(&p, &lines("a", 10), now - Duration::minutes(30));
        assert_eq!(
            read_claude_quota_at(tmp.path(), 0, now, &halifax()).tokens_5h,
            Some(200)
        );

        // Rewritten in place: same inode, same length, different content.
        {
            let mut f = std::fs::OpenOptions::new().write(true).open(&p).unwrap();
            for l in lines("b", 20) {
                writeln!(f, "{l}").unwrap();
            }
            f.set_modified((now - Duration::minutes(20)).into())
                .unwrap();
        }
        assert_eq!(
            read_claude_quota_at(tmp.path(), 0, now, &halifax()).tokens_5h,
            Some(400)
        );

        // Replaced by a new file (new inode) that is longer.
        std::fs::remove_file(&p).unwrap();
        let mut more = lines("c", 5);
        more.extend(lines("d", 5));
        write_file(&p, &more, now - Duration::minutes(10));
        assert_eq!(
            read_claude_quota_at(tmp.path(), 0, now, &halifax()).tokens_5h,
            Some(200)
        );
    }

    #[test]
    fn the_append_buffer_is_capped_and_an_overlong_line_is_skipped() {
        let tmp = tempfile::tempdir().unwrap();
        let now = at("2026-12-16T13:00:00Z");
        let p = tmp.path().join("proj/a.jsonl");
        write_file(
            &p,
            &[claude_assistant(now - Duration::minutes(50), "first", 1, 0)],
            now - Duration::minutes(50),
        );
        assert_eq!(
            read_claude_quota_at(tmp.path(), 0, now, &halifax()).tokens_5h,
            Some(1)
        );
        // 2000 more lines (each ~300 bytes, far beyond the test cap of 256 KiB per refresh),
        // with a line longer than the test line cap in the middle.
        let mut more: Vec<String> = (0..1000)
            .map(|i| claude_assistant(now - Duration::minutes(40), &format!("x{i}"), 1, 0))
            .collect();
        more.push(format!(
            "{{\"timestamp\":\"{}\",\"pad\":\"{}\"}}",
            now.to_rfc3339(),
            "z".repeat(200 * 1024)
        ));
        more.extend(
            (0..1000)
                .map(|i| claude_assistant(now - Duration::minutes(30), &format!("y{i}"), 1, 0)),
        );
        append_lines(&p, &more, now - Duration::minutes(5));
        let before = parsed();
        let q = read_claude_quota_at(tmp.path(), 0, now, &halifax());
        let first_pass = parsed() - before;
        assert!(
            first_pass < 2000,
            "one refresh must not read everything: {first_pass}"
        );
        assert!(q.tokens_5h.unwrap() < 2001);
        // Further refreshes finish the job; nothing is counted twice or lost.
        let mut last = q;
        for _ in 0..10 {
            last = read_claude_quota_at(tmp.path(), 0, now, &halifax());
        }
        assert_eq!(last.tokens_5h, Some(2001));
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_file_is_not_cached_as_empty_and_an_unreadable_dir_says_so() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let now = at("2026-12-16T13:00:00Z");
        let good = tmp.path().join("proj/good.jsonl");
        let bad = tmp.path().join("proj/bad.jsonl");
        write_file(
            &good,
            &[claude_assistant(now - Duration::minutes(10), "g", 7, 0)],
            now - Duration::minutes(10),
        );
        write_file(
            &bad,
            &[claude_assistant(now - Duration::minutes(10), "b", 50, 0)],
            now - Duration::minutes(10),
        );
        std::fs::set_permissions(&bad, std::fs::Permissions::from_mode(0o000)).unwrap();
        // Skip where permissions are not enforced (running as root).
        if File::open(&bad).is_ok() {
            return;
        }
        let q = read_claude_quota_at(tmp.path(), 0, now, &halifax());
        assert_eq!(q.tokens_5h, Some(7));
        assert!(!CLAUDE_CACHE.lock().unwrap().contains_key(&bad));
        // Once readable it is counted, not remembered as empty.
        std::fs::set_permissions(&bad, std::fs::Permissions::from_mode(0o644)).unwrap();
        let q = read_claude_quota_at(tmp.path(), 0, now, &halifax());
        assert_eq!(q.tokens_5h, Some(57));

        // A directory that cannot be listed is "could not read", not "no use".
        let locked = tempfile::tempdir().unwrap();
        std::fs::set_permissions(locked.path(), std::fs::Permissions::from_mode(0o000)).unwrap();
        let q = read_claude_quota_at(locked.path(), 0, now, &halifax());
        let c = read_codex_quota_at(locked.path(), 0, now, &halifax());
        std::fs::set_permissions(locked.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(q.read_state, ReadState::Unreadable);
        assert_eq!(c.read_state, ReadState::Unreadable);
    }

    #[test]
    fn the_cache_keeps_the_live_files_and_forgets_the_rest() {
        let tmp = tempfile::tempdir().unwrap();
        let now = at("2026-12-16T13:00:00Z");
        let a = tmp.path().join("proj/a.jsonl");
        let b = tmp.path().join("proj/b.jsonl");
        write_file(
            &a,
            &[claude_assistant(now - Duration::minutes(10), "a", 1, 0)],
            now - Duration::minutes(10),
        );
        write_file(
            &b,
            &[claude_assistant(now - Duration::minutes(10), "b", 1, 0)],
            now - Duration::minutes(10),
        );
        read_claude_quota_at(tmp.path(), 0, now, &halifax());
        assert!(CLAUDE_CACHE.lock().unwrap().contains_key(&a));
        std::fs::remove_file(&b).unwrap();
        read_claude_quota_at(tmp.path(), 0, now, &halifax());
        let cache = CLAUDE_CACHE.lock().unwrap();
        assert!(cache.contains_key(&a) && !cache.contains_key(&b));
    }

    #[test]
    fn the_refresh_flag_is_cleared_even_when_a_scan_panics() {
        let flag: &'static AtomicBool = Box::leak(Box::new(AtomicBool::new(true)));
        let result = std::panic::catch_unwind(|| {
            let _guard = RefreshGuard(flag);
            panic!("scan blew up");
        });
        assert!(result.is_err());
        assert!(!flag.load(Ordering::Acquire));
    }

    #[test]
    fn before_the_first_reading_the_answer_is_checking_never_idle() {
        let q = checking_quota("codex", 0);
        assert_eq!(q.read_state, ReadState::Checking);
        assert_eq!(q.status, QuotaStatus::Unknown);
        let fresh = Tool::new(Adapter::Codex);
        assert!(fresh.current_without_waiting().is_none());
        // And a reading that finds nothing says so in its own words.
        let tmp = tempfile::tempdir().unwrap();
        let none = read_claude_quota_at(tmp.path(), 0, at("2026-12-16T13:00:00Z"), &halifax());
        assert_eq!(none.read_state, ReadState::Read);
        assert_eq!(none.tokens_5h, Some(0));
        assert!(
            none.summary.contains("no use in the last 5 hours"),
            "{}",
            none.summary
        );
    }

    // ── Round two: Claude limits outlive the 5-hour window ──

    #[test]
    fn a_claude_usage_limit_stays_in_force_until_its_reset_even_days_later() {
        let tmp = tempfile::tempdir().unwrap();
        // Hit on Dec 13 10:00 Halifax; the message says it resets on Dec 19 at 7pm.
        let hit = at("2026-12-13T14:00:00Z");
        let file = tmp.path().join("proj/old.jsonl");
        write_file(
            &file,
            &[
                claude_assistant(hit - Duration::minutes(5), "m1", 100, 0),
                claude_error_text(
                    hit,
                    "usage_limit_reached",
                    "You've hit your limit \u{b7} resets Dec 19 at 7pm (America/Halifax)",
                ),
            ],
            hit,
        );
        // Three days on, the file is far outside the 5-hour window.
        let now = at("2026-12-16T13:00:00Z");
        let q = read_claude_quota_at(tmp.path(), 0, now, &halifax());
        assert_eq!(q.status, QuotaStatus::OutOfUsage, "{q:?}");
        assert_eq!(q.resets_at_utc(), Some(at("2026-12-19T23:00:00Z")));
        // After the reset it is gone.
        let q = read_claude_quota_at(tmp.path(), 0, at("2026-12-19T23:30:00Z"), &halifax());
        assert!(!q.is_out_of_usage());
    }

    #[test]
    fn a_later_reply_clears_an_old_claude_limit_even_outside_the_window() {
        let tmp = tempfile::tempdir().unwrap();
        let hit = at("2026-12-13T14:00:00Z");
        write_file(
            &tmp.path().join("proj/old.jsonl"),
            &[
                claude_error_text(
                    hit,
                    "usage_limit_reached",
                    "resets Dec 19 at 7pm (America/Halifax)",
                ),
                // Claude Code answered again two days before now: the limit was lifted.
                claude_assistant(at("2026-12-14T15:00:00Z"), "later", 100, 100),
            ],
            at("2026-12-14T15:00:00Z"),
        );
        let q = read_claude_quota_at(tmp.path(), 0, at("2026-12-16T13:00:00Z"), &halifax());
        assert!(!q.is_out_of_usage(), "{q:?}");
    }

    #[test]
    fn a_later_brief_rate_limit_cannot_hide_a_standing_usage_limit() {
        let tmp = tempfile::tempdir().unwrap();
        let now = at("2026-12-16T13:00:00Z");
        let hit = now - Duration::days(1);
        write_file(
            &tmp.path().join("proj/a.jsonl"),
            &[
                claude_error_text(
                    hit,
                    "usage_limit_reached",
                    "resets Dec 19 at 7pm (America/Halifax)",
                ),
                claude_error_text(now - Duration::minutes(2), "rate_limit_error", "Slow down"),
            ],
            now - Duration::minutes(2),
        );
        let q = read_claude_quota_at(tmp.path(), 0, now, &halifax());
        assert_eq!(q.status, QuotaStatus::OutOfUsage, "{q:?}");
        assert!(q.resets_at.is_some());
    }

    #[test]
    fn a_reset_far_from_its_limit_is_read_as_unparsed() {
        let logged = at("2026-12-16T14:00:00Z");
        let p = |t: &str| parse_claude_reset(t, logged, &halifax());
        assert!(p("resets Dec 19 at 7pm (America/Halifax)").is_some());
        // Two weeks on, and "Dec 10" a year on: neither is believed.
        assert!(p("resets Dec 30 at 7pm (America/Halifax)").is_none());
        assert!(p("resets Dec 10 at 7pm (America/Halifax)").is_none());
        // So a mismatched zone cannot hold "out of usage" for a year: it falls back
        // to the short unparsed hold and clears.
        let tmp = tempfile::tempdir().unwrap();
        write_file(
            &tmp.path().join("proj/a.jsonl"),
            &[claude_error_text(
                logged,
                "usage_limit_reached",
                "resets Dec 10 at 7pm (Pacific/Fiji)",
            )],
            logged,
        );
        let later = read_claude_quota_at(tmp.path(), 0, logged + Duration::hours(6), &halifax());
        assert!(!later.is_out_of_usage(), "{later:?}");
    }

    #[test]
    fn a_scan_of_one_folder_leaves_another_folders_cache_entries_alone() {
        let a_dir = tempfile::tempdir().unwrap();
        let b_dir = tempfile::tempdir().unwrap();
        let now = at("2026-12-16T13:00:00Z");
        let a = a_dir.path().join("proj/a.jsonl");
        let b = b_dir.path().join("proj/b.jsonl");
        write_file(
            &a,
            &[claude_assistant(now - Duration::minutes(10), "a", 1, 0)],
            now - Duration::minutes(10),
        );
        write_file(
            &b,
            &[claude_assistant(now - Duration::minutes(10), "b", 1, 0)],
            now - Duration::minutes(10),
        );
        read_claude_quota_at(a_dir.path(), 0, now, &halifax());
        read_claude_quota_at(b_dir.path(), 0, now, &halifax());
        let cache = CLAUDE_CACHE.lock().unwrap();
        assert!(cache.contains_key(&a) && cache.contains_key(&b));
    }

    #[test]
    fn a_brief_claude_rate_limit_is_short_lived_and_never_a_usage_limit() {
        let tmp = tempfile::tempdir().unwrap();
        let t = at("2026-12-16T12:55:00Z");
        write_file(
            &tmp.path().join("proj/a.jsonl"),
            &[claude_error_text(t, "rate_limit_error", "Slow down")],
            t,
        );
        let soon = read_claude_quota_at(tmp.path(), 0, t + Duration::minutes(2), &halifax());
        assert_eq!(soon.status, QuotaStatus::RateLimited);
        let later = read_claude_quota_at(tmp.path(), 0, t + Duration::minutes(30), &halifax());
        assert_eq!(later.status, QuotaStatus::Ok);
    }
}
