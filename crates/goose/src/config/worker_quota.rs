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
//!   event whose error is `usage_limit_exceeded`.
//! * Claude Code does not log its limit at all, only token usage and the odd
//!   `rate_limit` error line. We report tokens and never invent a percentage.

use chrono::{DateTime, Duration, FixedOffset, Local, NaiveDateTime, TimeZone, Utc};
use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

/// Health status of a worker's usage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaStatus {
    Ok,
    NearLimit,
    RateLimited,
    /// The tool has told us it is out of usage until a reset time.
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
    /// Number of Permagent goal dispatches to this worker in the last 24 hours.
    pub dispatches_24h: usize,
    pub status: QuotaStatus,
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
        self.resets_at
            .as_deref()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|d| d.with_timezone(&Utc))
    }

    /// Human sentence for refusals: "out of usage until Mon, Dec 21, 7:00 PM".
    pub fn out_of_usage_sentence(&self) -> String {
        match self.resets_at_utc() {
            Some(t) => format!("out of usage until {}", format_local(t, local_offset())),
            None => "out of usage (reset time unknown)".to_string(),
        }
    }
}

/// How long a probe result is reused. The agent brief rebuilds every model turn
/// and the Home card polls, so a reading a few seconds old is as good as a new one.
const PROBE_MEMO_SECS: u64 = 15;
type ProbeMemo = Mutex<HashMap<(String, usize), (std::time::Instant, WorkerQuota)>>;
static PROBE_MEMO: Lazy<ProbeMemo> = Lazy::new(|| Mutex::new(HashMap::new()));

/// Probe live local quota/usage telemetry for a single worker key.
pub fn probe_worker_quota(worker_key: &str, dispatches_24h: usize) -> WorkerQuota {
    let memo_key = (worker_key.to_string(), dispatches_24h);
    if let Ok(memo) = PROBE_MEMO.lock() {
        if let Some((at, q)) = memo.get(&memo_key) {
            if at.elapsed().as_secs() < PROBE_MEMO_SECS {
                return q.clone();
            }
        }
    }
    let q = probe_worker_quota_uncached(worker_key, dispatches_24h);
    if let Ok(mut memo) = PROBE_MEMO.lock() {
        memo.insert(memo_key, (std::time::Instant::now(), q.clone()));
    }
    q
}

fn probe_worker_quota_uncached(worker_key: &str, dispatches_24h: usize) -> WorkerQuota {
    let now = Utc::now();
    let local = local_offset();
    match worker_key {
        "codex" => {
            let base = std::env::var_os("CODEX_HOME")
                .map(PathBuf::from)
                .or_else(|| dirs::home_dir().map(|h| h.join(".codex")))
                .map(|p| p.join("sessions"));
            match base {
                Some(dir) => read_codex_quota_at(&dir, dispatches_24h, now, local),
                None => read_dispatch_only_quota(worker_key, dispatches_24h),
            }
        }
        "claude_code" => {
            let base = std::env::var_os("CLAUDE_CONFIG_DIR")
                .map(PathBuf::from)
                .or_else(|| dirs::home_dir().map(|h| h.join(".claude")))
                .map(|p| p.join("projects"));
            match base {
                Some(dir) => read_claude_quota_at(&dir, dispatches_24h, now, local),
                None => read_dispatch_only_quota(worker_key, dispatches_24h),
            }
        }
        _ => read_dispatch_only_quota(worker_key, dispatches_24h),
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

pub fn read_dispatch_only_quota(worker_key: &str, dispatches_24h: usize) -> WorkerQuota {
    let summary = if dispatches_24h == 0 {
        "no usage data; idle (0 dispatches in 24h)".to_string()
    } else if dispatches_24h == 1 {
        "no usage data; 1 dispatch in 24h".to_string()
    } else {
        format!("no usage data; {dispatches_24h} dispatches in 24h")
    };
    WorkerQuota {
        worker_key: worker_key.to_string(),
        windows: Vec::new(),
        resets_at: None,
        observed_at: None,
        tokens_5h: None,
        tokens_5h_at_least: false,
        dispatches_24h,
        status: QuotaStatus::Unknown,
        source: "permagent_dispatches".to_string(),
        summary,
    }
}

// ── time helpers ─────────────────────────────────────────────────────────

fn local_offset() -> FixedOffset {
    *Local::now().offset()
}

/// "Mon, Dec 21, 7:00 PM" in the given offset.
fn format_local(t: DateTime<Utc>, off: FixedOffset) -> String {
    t.with_timezone(&off)
        .format("%a, %b %-d, %-I:%M %p")
        .to_string()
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

/// Parse "… or try again at Dec 21st, 2026 7:00 PM." (local time) from a Codex
/// usage-limit message.
fn parse_try_again_at(message: &str, local: FixedOffset) -> Option<DateTime<Utc>> {
    let idx = message.find("try again at ")?;
    let rest = message[idx + "try again at ".len()..].trim();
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
    local
        .from_local_datetime(&naive)
        .single()
        .map(|d| d.with_timezone(&Utc))
}

// ── file discovery and tail reading ──────────────────────────────────────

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

/// Visit the lines of a file from the end towards the start, in chunks, until
/// `visit` returns `false` or `max_bytes` has been read. Returns `true` when the
/// whole file was covered or the visitor stopped on its own (nothing older was
/// needed), `false` when the byte cap cut the scan short.
fn for_each_line_backwards<F>(path: &Path, max_bytes: u64, mut visit: F) -> bool
where
    F: FnMut(&str) -> bool,
{
    let Ok(mut file) = File::open(path) else {
        return true;
    };
    let Ok(len) = file.metadata().map(|m| m.len()) else {
        return true;
    };
    let mut pos = len;
    let mut read_total = 0u64;
    let mut carry: Vec<u8> = Vec::new();
    while pos > 0 {
        if read_total >= max_bytes {
            return false;
        }
        let start = pos.saturating_sub(BACKWARD_CHUNK);
        let mut chunk = vec![0u8; (pos - start) as usize];
        if file.seek(SeekFrom::Start(start)).is_err() || file.read_exact(&mut chunk).is_err() {
            return true;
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
                return true;
            }
        }
        carry = first;
        pos = start;
    }
    true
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
    ts: DateTime<Utc>,
    message: String,
}

#[derive(Debug, Clone, Default)]
struct CodexFileFacts {
    reading: Option<CodexReading>,
    limit: Option<CodexLimitEvent>,
}

const CODEX_TAIL_BYTES: u64 = 1024 * 1024;
const CODEX_MAX_FILES: usize = 60;
/// If the reset time of a usage-limit event can be read from neither the
/// windows nor the message, the out-of-usage state expires after this long.
const OUT_OF_USAGE_FALLBACK_HOURS: i64 = 12;

type FileKey = (u64, SystemTime);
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

fn scan_codex_file(path: &Path) -> CodexFileFacts {
    let mut facts = CodexFileFacts::default();
    let Some(tail) = read_tail_utf8(path, CODEX_TAIL_BYTES) else {
        return facts;
    };
    for line in tail.lines() {
        let has_rl = line.contains("rate_limits");
        let has_limit = line.contains("usage_limit_exceeded");
        if !has_rl && !has_limit {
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
        if has_limit
            && val
                .pointer("/payload/error/codex_error_info")
                .and_then(|v| v.as_str())
                == Some("usage_limit_exceeded")
            && facts.limit.as_ref().is_none_or(|l| ts >= l.ts)
        {
            let message = val
                .pointer("/payload/error/message")
                .and_then(|m| m.as_str())
                .unwrap_or("")
                .to_string();
            facts.limit = Some(CodexLimitEvent { ts, message });
        }
        if has_rl {
            let rl = val
                .pointer("/payload/rate_limits")
                .or_else(|| val.get("rate_limits"));
            let Some(rl) = rl else { continue };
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
    facts
}

fn codex_facts_cached(path: &Path, size: u64, mtime: SystemTime) -> CodexFileFacts {
    if let Ok(cache) = CODEX_CACHE.lock() {
        if let Some((key, facts)) = cache.get(path) {
            if *key == (size, mtime) {
                return facts.clone();
            }
        }
    }
    let facts = scan_codex_file(path);
    if let Ok(mut cache) = CODEX_CACHE.lock() {
        if cache.len() > 512 {
            cache.clear();
        }
        cache.insert(path.to_path_buf(), ((size, mtime), facts.clone()));
    }
    facts
}

/// Read Codex's own usage: the newest reading by record timestamp across the
/// most recently touched session files, and whether a newer usage-limit event
/// says it has run out.
pub fn read_codex_quota_in(sessions_dir: &Path, dispatches_24h: usize) -> WorkerQuota {
    read_codex_quota_at(sessions_dir, dispatches_24h, Utc::now(), local_offset())
}

/// [`read_codex_quota_in`] with the clock and the local UTC offset supplied.
pub fn read_codex_quota_at(
    sessions_dir: &Path,
    dispatches_24h: usize,
    now: DateTime<Utc>,
    local: FixedOffset,
) -> WorkerQuota {
    let files = list_jsonl_files(sessions_dir, None);
    let mut best_reading: Option<CodexReading> = None;
    let mut best_limit: Option<CodexLimitEvent> = None;
    for (mtime, path) in files.into_iter().take(CODEX_MAX_FILES) {
        // Record timestamps never exceed the file's mtime, so once files are older
        // than everything found so far nothing newer can be inside them.
        let newest_seen = best_reading
            .as_ref()
            .map(|r| r.ts)
            .into_iter()
            .chain(best_limit.as_ref().map(|l| l.ts))
            .max();
        if let Some(seen) = newest_seen {
            let mtime_utc: DateTime<Utc> = mtime.into();
            if mtime_utc + Duration::minutes(2) < seen {
                break;
            }
        }
        let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let facts = codex_facts_cached(&path, size, mtime);
        if let Some(r) = facts.reading {
            if best_reading.as_ref().is_none_or(|b| r.ts > b.ts) {
                best_reading = Some(r);
            }
        }
        if let Some(l) = facts.limit {
            if best_limit.as_ref().is_none_or(|b| l.ts > b.ts) {
                best_limit = Some(l);
            }
        }
    }
    codex_quota_from(best_reading, best_limit, dispatches_24h, now, local)
}

fn codex_quota_from(
    reading: Option<CodexReading>,
    limit: Option<CodexLimitEvent>,
    dispatches_24h: usize,
    now: DateTime<Utc>,
    local: FixedOffset,
) -> WorkerQuota {
    let dispatch_part = |parts: &mut Vec<String>| {
        if dispatches_24h > 0 {
            parts.push(format!("{dispatches_24h} dispatches (24h)"));
        }
    };
    let mut base = read_dispatch_only_quota("codex", dispatches_24h);
    base.source = "codex_sessions".to_string();

    // Out of usage: a limit event newer than the newest usable reading. A later
    // reading with percentages (the owner bought credits) clears it.
    if let Some(limit) = limit
        .as_ref()
        .filter(|l| reading.as_ref().is_none_or(|r| l.ts > r.ts))
    {
        let from_windows = reading.as_ref().and_then(|r| {
            r.windows
                .iter()
                .filter(|w| w.resets_at.is_some_and(|t| t > limit.ts))
                .max_by(|a, b| a.used.total_cmp(&b.used))
                .and_then(|w| w.resets_at)
        });
        let resets = from_windows
            .or_else(|| parse_try_again_at(&limit.message, local))
            .unwrap_or(limit.ts + Duration::hours(OUT_OF_USAGE_FALLBACK_HOURS));
        let observed = Some(limit.ts.to_rfc3339());
        if resets <= now {
            // The limit has lifted and nothing newer has been logged: unknown, never stale.
            base.observed_at = observed;
            base.summary =
                "usage unknown; the last limit has reset and nothing newer is logged".to_string();
            return base;
        }
        let mut parts = vec![format!(
            "out of usage until {}",
            format_local(resets, local)
        )];
        dispatch_part(&mut parts);
        base.status = QuotaStatus::OutOfUsage;
        base.resets_at = Some(resets.to_rfc3339());
        base.observed_at = observed;
        base.summary = parts.join(" · ");
        return base;
    }

    let Some(reading) = reading else {
        return base;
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
        return base;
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
    let status = if max_used >= 100.0 {
        QuotaStatus::OutOfUsage
    } else if max_used >= 98.0 {
        QuotaStatus::RateLimited
    } else if max_used >= 80.0 {
        QuotaStatus::NearLimit
    } else {
        QuotaStatus::Ok
    };
    let soonest = live.iter().filter_map(|w| w.resets_at).min();
    let mut parts: Vec<String> = Vec::new();
    if status == QuotaStatus::OutOfUsage {
        match binding.resets_at {
            Some(t) => parts.push(format!("out of usage until {}", format_local(t, local))),
            None => parts.push("out of usage".to_string()),
        }
    } else {
        for w in &windows {
            parts.push(format!("{:.0}% left ({})", w.left_percent, w.label));
        }
        if let Some(t) = soonest {
            parts.push(format!("resets {}", format_local(t, local)));
        }
    }
    if now - reading.ts > Duration::hours(1) {
        parts.push(format!("reading from {}", format_local(reading.ts, local)));
    }
    dispatch_part(&mut parts);
    base.windows = windows;
    base.status = status;
    base.resets_at = if status == QuotaStatus::OutOfUsage {
        binding.resets_at.map(|t| t.to_rfc3339())
    } else {
        soonest.map(|t| t.to_rfc3339())
    };
    base.summary = parts.join(" · ");
    base
}

// ── Claude Code ──────────────────────────────────────────────────────────

const CLAUDE_WINDOW_HOURS: i64 = 5;
/// Backward scan budget per file. Past this the figure is reported as "at least".
const CLAUDE_MAX_BYTES_PER_FILE: u64 = 192 * 1024 * 1024;
/// Lines can arrive slightly out of order (sidechains); keep reading this far past the cutoff.
const CLAUDE_ORDER_SLACK_MINUTES: i64 = 15;

#[derive(Debug, Clone)]
struct ClaudeEvent {
    ts: DateTime<Utc>,
    /// `message.id`: one assistant message is logged on several lines.
    id: Option<String>,
    tokens: u64,
}

#[derive(Debug, Clone, Default)]
struct ClaudeFileFacts {
    events: Vec<ClaudeEvent>,
    newest_error: Option<DateTime<Utc>>,
    newest_success: Option<DateTime<Utc>>,
    lower_bound: bool,
}

static CLAUDE_CACHE: Lazy<Mutex<HashMap<PathBuf, (FileKey, ClaudeFileFacts)>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));

fn claude_line_is_limit_error(val: &serde_json::Value) -> bool {
    let field = |k: &str| val.get(k).and_then(|v| v.as_str()).unwrap_or("");
    // Real lines: {"error":"rate_limit","apiError":"usage_limit_reached","isApiErrorMessage":true}.
    // Match the structured fields, not message text ("Login reached its time limit" is an auth error).
    let error = field("error").to_ascii_lowercase();
    let api_error = field("apiError").to_ascii_lowercase();
    error.contains("rate_limit")
        || api_error.contains("usage_limit")
        || api_error.contains("rate_limit")
}

fn scan_claude_file(path: &Path, cutoff: DateTime<Utc>) -> ClaudeFileFacts {
    let mut facts = ClaudeFileFacts::default();
    let stop_before = cutoff - Duration::minutes(CLAUDE_ORDER_SLACK_MINUTES);
    let complete = for_each_line_backwards(path, CLAUDE_MAX_BYTES_PER_FILE, |line| {
        if !line.contains("\"timestamp\"") {
            return true;
        }
        let Ok(val) = serde_json::from_str::<serde_json::Value>(line) else {
            return true;
        };
        let Some(ts) = val
            .get("timestamp")
            .and_then(|t| t.as_str())
            .and_then(parse_rfc3339_utc)
        else {
            return true;
        };
        if ts < stop_before {
            return false;
        }
        if ts < cutoff {
            return true;
        }
        if claude_line_is_limit_error(&val) {
            if facts.newest_error.is_none_or(|e| ts > e) {
                facts.newest_error = Some(ts);
            }
            return true;
        }
        let usage = val.pointer("/message/usage").or_else(|| val.get("usage"));
        if let Some(u) = usage {
            let n = |k: &str| u.get(k).and_then(|v| v.as_u64()).unwrap_or(0);
            let total = n("input_tokens")
                .saturating_add(n("output_tokens"))
                .saturating_add(n("cache_creation_input_tokens"));
            if total > 0 {
                if facts.newest_success.is_none_or(|s| ts > s) {
                    facts.newest_success = Some(ts);
                }
                let id = val
                    .pointer("/message/id")
                    .and_then(|v| v.as_str())
                    .map(String::from);
                facts.events.push(ClaudeEvent {
                    ts,
                    id,
                    tokens: total,
                });
            }
        }
        true
    });
    facts.lower_bound = !complete;
    facts
}

fn claude_facts_cached(
    path: &Path,
    size: u64,
    mtime: SystemTime,
    cutoff: DateTime<Utc>,
) -> ClaudeFileFacts {
    if let Ok(cache) = CLAUDE_CACHE.lock() {
        if let Some((key, facts)) = cache.get(path) {
            if *key == (size, mtime) {
                return facts.clone();
            }
        }
    }
    let facts = scan_claude_file(path, cutoff);
    if let Ok(mut cache) = CLAUDE_CACHE.lock() {
        if cache.len() > 512 {
            cache.clear();
        }
        cache.insert(path.to_path_buf(), ((size, mtime), facts.clone()));
    }
    facts
}

/// Count Claude Code's tokens over the whole rolling 5 hours (each assistant
/// message once, however many lines it was logged on) and note a recent usage
/// limit. Claude Code does not log its limit, so there is no percentage.
pub fn read_claude_quota_in(projects_dir: &Path, dispatches_24h: usize) -> WorkerQuota {
    read_claude_quota_at(projects_dir, dispatches_24h, Utc::now(), local_offset())
}

/// [`read_claude_quota_in`] with the clock and the local UTC offset supplied.
pub fn read_claude_quota_at(
    projects_dir: &Path,
    dispatches_24h: usize,
    now: DateTime<Utc>,
    local: FixedOffset,
) -> WorkerQuota {
    let cutoff = now - Duration::hours(CLAUDE_WINDOW_HOURS);
    let cutoff_sys: SystemTime = cutoff.into();
    let files = list_jsonl_files(projects_dir, Some(cutoff_sys));
    if files.is_empty() {
        return read_dispatch_only_quota("claude_code", dispatches_24h);
    }

    let mut by_id: HashMap<String, u64> = HashMap::new();
    let mut anonymous_tokens: u64 = 0;
    let mut newest_error: Option<DateTime<Utc>> = None;
    let mut newest_success: Option<DateTime<Utc>> = None;
    let mut lower_bound = false;
    let mut newest_event: Option<DateTime<Utc>> = None;
    for (mtime, path) in files {
        let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let facts = claude_facts_cached(&path, size, mtime, cutoff);
        lower_bound |= facts.lower_bound;
        newest_error = newest_error.max(facts.newest_error);
        newest_success = newest_success.max(facts.newest_success);
        for ev in facts.events {
            if ev.ts < cutoff || ev.ts > now + Duration::minutes(5) {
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
    let tokens: u64 = by_id
        .values()
        .fold(anonymous_tokens, |a, t| a.saturating_add(*t));
    let saw_usage = tokens > 0;
    // A limit error only counts until Claude Code logs a later successful reply.
    let rate_limited = newest_error.is_some_and(|e| newest_success.is_none_or(|s| s < e));

    if !saw_usage && !rate_limited {
        return read_dispatch_only_quota("claude_code", dispatches_24h);
    }

    let mut parts = Vec::new();
    if saw_usage {
        parts.push(format!(
            "{}{} tokens in the last 5 hours",
            if lower_bound { "at least " } else { "" },
            format_compact_tokens(tokens)
        ));
    }
    if let (true, Some(e)) = (rate_limited, newest_error) {
        parts.push(format!("hit a usage limit at {}", format_local(e, local)));
    }
    parts.push("limit not reported by Claude Code".to_string());
    if dispatches_24h > 0 {
        parts.push(format!("{dispatches_24h} dispatches (24h)"));
    }
    WorkerQuota {
        worker_key: "claude_code".to_string(),
        windows: Vec::new(),
        resets_at: None,
        observed_at: newest_event
            .into_iter()
            .chain(newest_error)
            .max()
            .map(|t| t.to_rfc3339()),
        tokens_5h: saw_usage.then_some(tokens),
        tokens_5h_at_least: saw_usage && lower_bound,
        dispatches_24h,
        status: if rate_limited {
            QuotaStatus::RateLimited
        } else {
            QuotaStatus::Ok
        },
        source: "claude_sessions".to_string(),
        summary: parts.join(" · "),
    }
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
        let q = read_codex_quota_at(tmp.path(), 0, now, halifax());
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
        let q = read_codex_quota_at(tmp.path(), 2, at("2026-12-16T10:00:00Z"), halifax());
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
        let q = read_codex_quota_at(tmp.path(), 0, at("2026-12-16T13:00:00Z"), halifax());
        assert_eq!(q.status, QuotaStatus::OutOfUsage);
        assert!(q.is_out_of_usage());
        assert!(q.windows.is_empty());
        // Taken from the window's resets_at, not the message text.
        assert_eq!(q.resets_at_utc(), Some(at("2026-12-21T23:00:31Z")));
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
        let q = read_codex_quota_at(tmp.path(), 0, at("2026-12-16T13:00:00Z"), halifax());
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
        let q = read_codex_quota_at(tmp.path(), 0, at("2026-12-22T01:00:00Z"), halifax());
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
        let q = read_codex_quota_at(tmp.path(), 0, at("2026-12-25T00:00:00Z"), halifax());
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
        let q = read_codex_quota_at(tmp.path(), 0, at("2026-12-16T15:30:00Z"), halifax());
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
        let q = read_codex_quota_at(tmp.path(), 0, at("2026-12-16T10:30:00Z"), halifax());
        assert_eq!(q.windows[0].used_percent, 50.0);
    }

    #[test]
    fn try_again_message_parses_ordinals_in_local_time() {
        let m = |s: &str| parse_try_again_at(&format!("x or try again at {s}."), halifax());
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
        let complete = for_each_line_backwards(&path, u64::MAX, |l| {
            let v: serde_json::Value = serde_json::from_str(l).expect("whole line");
            seen.push(v["i"].as_u64().unwrap());
            true
        });
        assert!(complete);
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
        let q = read_claude_quota_at(tmp.path(), 0, now, halifax());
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
        let q = read_claude_quota_at(tmp.path(), 0, now, halifax());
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
        let q = read_claude_quota_at(tmp.path(), 0, now, halifax());
        assert_eq!(q.status, QuotaStatus::RateLimited);
        assert!(q.summary.contains("hit a usage limit"), "{}", q.summary);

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
        let q = read_claude_quota_at(tmp.path(), 0, now, halifax());
        assert_eq!(q.status, QuotaStatus::Ok);

        // And an error older than five hours is not even considered.
        let tmp2 = tempfile::tempdir().unwrap();
        write_file(
            &tmp2.path().join("proj/a.jsonl"),
            &[
                claude_limit_error(now - Duration::hours(6)),
                claude_assistant(now - Duration::minutes(30), "m3", 5, 5),
            ],
            now - Duration::minutes(30),
        );
        let q = read_claude_quota_at(tmp2.path(), 0, now, halifax());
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
        let q = read_claude_quota_at(tmp.path(), 3, now, halifax());
        assert_eq!(q.status, QuotaStatus::Unknown);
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
}
