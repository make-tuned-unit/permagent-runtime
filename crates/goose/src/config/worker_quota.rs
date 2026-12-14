//! Local-first usage/quota probing for external coding-harness CLIs
//! (`codex`, `claude_code`, `cursor`, `antigravity`, etc.).
//!
//! Reads documented local session logs (e.g. `~/.codex/sessions/**/*.jsonl`,
//! `~/.claude/projects/**/*.jsonl`) combined with Permagent's own 24-hour
//! dispatch counts. Never makes extra network requests or blocks startup.

use chrono::{DateTime, Duration, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Health status of a worker's rolling usage window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaStatus {
    Ok,
    NearLimit,
    RateLimited,
    Unknown,
}

impl QuotaStatus {
    /// Penalty rank for routing: `Ok`/`Unknown` (0) < `NearLimit` (1) < `RateLimited` (2).
    pub fn routing_penalty(self) -> u8 {
        match self {
            Self::Ok | Self::Unknown => 0,
            Self::NearLimit => 1,
            Self::RateLimited => 2,
        }
    }
}

/// Normalized usage/quota snapshot for a single worker.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkerQuota {
    pub worker_key: String,
    /// Percentage of the primary (typically 5-hour) rolling window used (`0.0..=100.0`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_5h_pct: Option<f64>,
    /// Percentage of the primary (typically 5-hour) rolling window remaining (`0.0..=100.0`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remaining_5h_pct: Option<f64>,
    /// Percentage of the secondary (typically 7-day) rolling window used (`0.0..=100.0`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_7d_pct: Option<f64>,
    /// Percentage of the secondary (typically 7-day) rolling window remaining (`0.0..=100.0`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remaining_7d_pct: Option<f64>,
    /// ISO-8601 UTC timestamp when the primary window resets, if known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<String>,
    /// Rolling 5-hour token volume from local session logs, when exact % limit isn't exposed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens_5h: Option<u64>,
    /// Number of Permagent goal dispatches to this worker in the last 24 hours.
    pub dispatches_24h: usize,
    pub status: QuotaStatus,
    /// Provenance of the reading (e.g. `codex_sessions`, `claude_sessions`, `permagent_dispatches`).
    pub source: String,
    /// Concise human- and agent-readable summary of current headroom.
    pub summary: String,
}

impl WorkerQuota {
    /// Effective 5-hour utilization bucket (0..=100) for tie-breaking between
    /// equal-tier workers when `window_5h_pct` is known.
    pub fn headroom_bucket(&self) -> Option<u8> {
        self.window_5h_pct.map(|pct| {
            let clamped = pct.clamp(0.0, 100.0);
            // Bucket in 10% steps so tiny 1–2% differences still balance on 24h dispatches.
            ((clamped / 10.0).floor() as u8).min(10)
        })
    }
}

/// Probe live local quota/usage telemetry for a single worker key.
pub fn probe_worker_quota(worker_key: &str, dispatches_24h: usize) -> WorkerQuota {
    match worker_key {
        "codex" => {
            let base = std::env::var_os("CODEX_HOME")
                .map(PathBuf::from)
                .or_else(|| dirs::home_dir().map(|h| h.join(".codex")))
                .map(|p| p.join("sessions"));
            match base {
                Some(dir) => read_codex_quota_in(&dir, dispatches_24h),
                None => read_dispatch_only_quota(worker_key, dispatches_24h),
            }
        }
        "claude_code" => {
            let base = std::env::var_os("CLAUDE_CONFIG_DIR")
                .map(PathBuf::from)
                .or_else(|| dirs::home_dir().map(|h| h.join(".claude")))
                .map(|p| p.join("projects"));
            match base {
                Some(dir) => read_claude_quota_in(&dir, dispatches_24h),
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
        "idle (0 dispatches in 24h)".to_string()
    } else if dispatches_24h == 1 {
        "1 dispatch in 24h".to_string()
    } else {
        format!("{dispatches_24h} dispatches in 24h")
    };
    WorkerQuota {
        worker_key: worker_key.to_string(),
        window_5h_pct: None,
        remaining_5h_pct: None,
        window_7d_pct: None,
        remaining_7d_pct: None,
        resets_at: None,
        tokens_5h: None,
        dispatches_24h,
        status: QuotaStatus::Unknown,
        source: "permagent_dispatches".to_string(),
        summary,
    }
}

/// Parse the newest Codex JSONL session logs under `sessions_dir` for the
/// latest `rate_limits` snapshot (`primary.used_percent`, `secondary.used_percent`,
/// `primary.resets_at`).
pub fn read_codex_quota_in(sessions_dir: &Path, dispatches_24h: usize) -> WorkerQuota {
    let files = collect_recent_jsonl_files(sessions_dir, 200, 5, None);
    for path in files {
        let Some(tail) = read_tail_utf8(&path, 96 * 1024) else {
            continue;
        };
        for line in tail.lines().rev() {
            if !line.contains("rate_limits") {
                continue;
            }
            let Ok(val) = serde_json::from_str::<serde_json::Value>(line) else {
                continue;
            };
            let rl = val
                .pointer("/payload/rate_limits")
                .or_else(|| val.get("rate_limits"));
            let Some(rl) = rl else {
                continue;
            };
            let primary_pct = rl.pointer("/primary/used_percent").and_then(|v| v.as_f64());
            let secondary_pct = rl
                .pointer("/secondary/used_percent")
                .and_then(|v| v.as_f64());
            if primary_pct.is_none() && secondary_pct.is_none() {
                continue;
            }
            let resets_at = rl
                .pointer("/primary/resets_at")
                .and_then(parse_reset_timestamp);
            let status = classify_pct_status(primary_pct, secondary_pct);
            let used_5h = primary_pct.map(|p| p.clamp(0.0, 100.0));
            let left_5h = used_5h.map(|p| (100.0 - p).clamp(0.0, 100.0));
            let used_7d = secondary_pct.map(|p| p.clamp(0.0, 100.0));
            let left_7d = used_7d.map(|p| (100.0 - p).clamp(0.0, 100.0));
            let mut parts = Vec::new();
            if let Some(left) = left_5h {
                parts.push(format!("{:.0}% left (5h)", left));
            }
            if let Some(left) = left_7d {
                parts.push(format!("{:.0}% left (7d)", left));
            }
            if let Some(ref r) = resets_at {
                parts.push(format!("resets {r}"));
            }
            if dispatches_24h > 0 {
                parts.push(format!("{dispatches_24h} dispatches (24h)"));
            }
            return WorkerQuota {
                worker_key: "codex".to_string(),
                window_5h_pct: used_5h,
                remaining_5h_pct: left_5h,
                window_7d_pct: used_7d,
                remaining_7d_pct: left_7d,
                resets_at,
                tokens_5h: None,
                dispatches_24h,
                status,
                source: "codex_sessions".to_string(),
                summary: parts.join(" · "),
            };
        }
    }
    read_dispatch_only_quota("codex", dispatches_24h)
}

/// Scan Claude Code local JSONL logs under `projects_dir` modified within the
/// last 5 hours to compute rolling 5-hour token volume and detect rate-limit
/// messages.
pub fn read_claude_quota_in(projects_dir: &Path, dispatches_24h: usize) -> WorkerQuota {
    let cutoff_sys = SystemTime::now()
        .checked_sub(std::time::Duration::from_secs(5 * 3600))
        .unwrap_or(SystemTime::UNIX_EPOCH);
    let cutoff_dt = Utc::now() - Duration::hours(5);
    let files = collect_recent_jsonl_files(projects_dir, 200, 25, Some(cutoff_sys));
    if files.is_empty() {
        return read_dispatch_only_quota("claude_code", dispatches_24h);
    }

    let mut tokens_5h: u64 = 0;
    let mut saw_usage = false;
    let mut rate_limited = false;

    for path in files {
        let Some(tail) = read_tail_utf8(&path, 256 * 1024) else {
            continue;
        };
        for line in tail.lines() {
            if !line.contains("usage") && !line.contains("rate_limit") {
                continue;
            }
            let Ok(val) = serde_json::from_str::<serde_json::Value>(line) else {
                continue;
            };
            if let Some(ts) = val.get("timestamp").and_then(|v| v.as_str()) {
                if let Ok(parsed) = DateTime::parse_from_rfc3339(ts) {
                    if parsed.with_timezone(&Utc) < cutoff_dt {
                        continue;
                    }
                }
            }
            if let Some(err) = val.get("error").and_then(|v| v.as_str()) {
                if err.to_ascii_lowercase().contains("rate_limit") {
                    rate_limited = true;
                }
            }
            let usage = val.pointer("/message/usage").or_else(|| val.get("usage"));
            if let Some(u) = usage {
                let input = u.get("input_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
                let output = u.get("output_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
                let cache_create = u
                    .get("cache_creation_input_tokens")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                let total = input.saturating_add(output).saturating_add(cache_create);
                if total > 0 {
                    tokens_5h = tokens_5h.saturating_add(total);
                    saw_usage = true;
                }
            }
        }
    }

    if !saw_usage && !rate_limited {
        return read_dispatch_only_quota("claude_code", dispatches_24h);
    }

    let status = if rate_limited {
        QuotaStatus::RateLimited
    } else {
        QuotaStatus::Ok
    };
    let mut parts = Vec::new();
    if saw_usage {
        parts.push(format!(
            "{} tokens in 5h window",
            format_compact_tokens(tokens_5h)
        ));
    }
    if rate_limited {
        parts.push("rate limit hit recently".to_string());
    }
    if dispatches_24h > 0 {
        parts.push(format!("{dispatches_24h} dispatches (24h)"));
    }

    WorkerQuota {
        worker_key: "claude_code".to_string(),
        window_5h_pct: None,
        remaining_5h_pct: None,
        window_7d_pct: None,
        remaining_7d_pct: None,
        resets_at: None,
        tokens_5h: if saw_usage { Some(tokens_5h) } else { None },
        dispatches_24h,
        status,
        source: "claude_sessions".to_string(),
        summary: parts.join(" · "),
    }
}

fn classify_pct_status(primary_pct: Option<f64>, secondary_pct: Option<f64>) -> QuotaStatus {
    let max_pct = primary_pct
        .into_iter()
        .chain(secondary_pct)
        .fold(f64::NEG_INFINITY, f64::max);
    if !max_pct.is_finite() {
        QuotaStatus::Unknown
    } else if max_pct >= 98.0 {
        QuotaStatus::RateLimited
    } else if max_pct >= 80.0 {
        QuotaStatus::NearLimit
    } else {
        QuotaStatus::Ok
    }
}

fn parse_reset_timestamp(val: &serde_json::Value) -> Option<String> {
    if let Some(secs) = val.as_i64() {
        Utc.timestamp_opt(secs, 0)
            .single()
            .map(|dt| dt.to_rfc3339())
    } else {
        val.as_str().map(String::from)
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

fn collect_recent_jsonl_files(
    root: &Path,
    max_scan: usize,
    max_keep: usize,
    modified_after: Option<SystemTime>,
) -> Vec<PathBuf> {
    if !root.exists() {
        return Vec::new();
    }
    let mut stack = vec![root.to_path_buf()];
    let mut found: Vec<(SystemTime, PathBuf)> = Vec::new();
    let mut scanned = 0usize;

    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if scanned >= max_scan {
                break;
            }
            let path = entry.path();
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_dir() {
                stack.push(path);
                continue;
            }
            if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                continue;
            }
            scanned += 1;
            let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            if let Some(cutoff) = modified_after {
                if mtime < cutoff {
                    continue;
                }
            }
            found.push((mtime, path));
        }
    }

    found.sort_by_key(|(mtime, _)| std::cmp::Reverse(*mtime));
    found.into_iter().take(max_keep).map(|(_, p)| p).collect()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_quota_parses_latest_rate_limits_from_session_jsonl() {
        let tmp = tempfile::tempdir().unwrap();
        let day_dir = tmp.path().join("2026").join("12").join("08");
        std::fs::create_dir_all(&day_dir).unwrap();
        let log = day_dir.join("rollout-test.jsonl");
        std::fs::write(
            &log,
            concat!(
                "{\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"rate_limits\":{\"primary\":{\"used_percent\":22.0,\"resets_at\":1796800000},\"secondary\":{\"used_percent\":10.0}}}}\n",
                "{\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"rate_limits\":{\"primary\":{\"used_percent\":84.5,\"resets_at\":1796803600},\"secondary\":{\"used_percent\":31.0}}}}\n"
            ),
        )
        .unwrap();

        let q = read_codex_quota_in(tmp.path(), 3);
        assert_eq!(q.worker_key, "codex");
        assert_eq!(q.source, "codex_sessions");
        assert_eq!(q.window_5h_pct, Some(84.5));
        assert_eq!(q.remaining_5h_pct, Some(15.5));
        assert_eq!(q.window_7d_pct, Some(31.0));
        assert_eq!(q.remaining_7d_pct, Some(69.0));
        assert_eq!(q.status, QuotaStatus::NearLimit);
        assert_eq!(q.dispatches_24h, 3);
        assert!(q.resets_at.is_some());
        assert!(q.summary.contains("16% left") || q.summary.contains("15% left"));
        assert_eq!(q.headroom_bucket(), Some(8));
    }

    #[test]
    fn claude_quota_aggregates_5h_tokens_and_detects_rate_limit() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("my-project");
        std::fs::create_dir_all(&proj).unwrap();
        let now = Utc::now().to_rfc3339();
        let old = (Utc::now() - Duration::hours(8)).to_rfc3339();
        let log = proj.join("session.jsonl");
        std::fs::write(
            &log,
            format!(
                concat!(
                    "{{\"timestamp\":\"{old}\",\"message\":{{\"usage\":{{\"input_tokens\":999999,\"output_tokens\":1}}}}}}\n",
                    "{{\"timestamp\":\"{now}\",\"message\":{{\"usage\":{{\"input_tokens\":50000,\"output_tokens\":25000,\"cache_creation_input_tokens\":5000}}}}}}\n",
                    "{{\"timestamp\":\"{now}\",\"error\":\"rate_limit_error\"}}\n"
                ),
                old = old,
                now = now
            ),
        )
        .unwrap();

        let q = read_claude_quota_in(tmp.path(), 2);
        assert_eq!(q.worker_key, "claude_code");
        assert_eq!(q.source, "claude_sessions");
        assert_eq!(q.tokens_5h, Some(80_000));
        assert_eq!(q.status, QuotaStatus::RateLimited);
        assert!(q.summary.contains("80k tokens in 5h window"));
    }

    #[test]
    fn format_capacity_summary_lists_only_available_workers() {
        let mut quotas = HashMap::new();
        quotas.insert(
            "codex".to_string(),
            WorkerQuota {
                worker_key: "codex".to_string(),
                window_5h_pct: Some(25.0),
                remaining_5h_pct: Some(75.0),
                window_7d_pct: Some(12.0),
                remaining_7d_pct: Some(88.0),
                resets_at: None,
                tokens_5h: None,
                dispatches_24h: 1,
                status: QuotaStatus::Ok,
                source: "codex_sessions".to_string(),
                summary: "75% left (5h) · 88% left (7d)".to_string(),
            },
        );
        quotas.insert("cursor".to_string(), read_dispatch_only_quota("cursor", 0));

        let mut avail = HashMap::new();
        avail.insert("codex".to_string(), true);
        avail.insert("cursor".to_string(), false);

        let summary = format_capacity_summary(&quotas, &avail).unwrap();
        assert!(summary.contains("codex [ok]"));
        assert!(!summary.contains("cursor"));
    }
}
