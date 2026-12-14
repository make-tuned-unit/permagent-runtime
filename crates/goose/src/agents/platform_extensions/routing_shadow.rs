//! X7b: the shadow router log.
//!
//! Before any model routes a goal's steps, this records per goal the FEATURES
//! a router would see at dispatch and the OUTCOME the run learned, one JSON
//! line per goal in `<state root>/routing-shadow.jsonl`. A later head
//! (Laya/Julia, never zero-shot) is trained offline from those lines; the
//! benchmark's hidden-test label is joined later by `permagent-eval` from the
//! run's `data/` directory. Nothing here changes routing, and a failed write
//! is a warning, never an error for the caller.

use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::baseline_tests::{BaselineStatus, BaselineTests};
use super::developer::issue_observable::{IssueReproducerRecord, IssueReproducerStatus};
use super::reproduce_step::GENERATED_REPRODUCER_CARD_KEY;

/// File name under the state root (the run's `data/` in an eval run).
pub const SHADOW_LOG_FILE: &str = "routing-shadow.jsonl";

/// What a router would see for one goal at dispatch.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ShadowFeatures {
    pub ecosystem: Option<String>,
    pub task_text_chars: usize,
    pub issue_has_runnable_snippet: bool,
    pub likely_files: usize,
    pub hint_files: usize,
    /// `ok` / `unverified`, or `None` when no baseline was recorded.
    pub baseline_status: Option<String>,
    pub baseline_failing: usize,
    /// `validated_pass` | `validated_fail` | `not_validated` | `absent`.
    pub reproducer: Option<String>,
    pub worker_provider_model: Option<String>,
    pub planner_skipped: bool,
}

/// What the run learned about the goal.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ShadowOutcome {
    pub attempts: u32,
    pub escalated: bool,
    pub escalation_reason: Option<String>,
    pub acceptance_basis: Option<String>,
    pub landed: bool,
    pub attempt_ends: Vec<String>,
    pub cost_usd: Option<f64>,
    pub wall_secs: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ShadowRecord {
    pub goal_id: String,
    pub recorded_at: String,
    pub features: ShadowFeatures,
    pub outcome: ShadowOutcome,
}

/// G1: the reproducer's label (`validated_pass` | `validated_fail` |
/// `not_validated`). A validated reproducer fails on the seed; whether it
/// differs at the tip is the verdict the run learned. Shared with the step
/// journal so both logs speak one vocabulary.
pub(crate) fn reproducer_label(record: &IssueReproducerRecord) -> &'static str {
    if record.seed_validated && record.status == IssueReproducerStatus::Differs {
        "validated_pass"
    } else if record.seed_validated {
        "validated_fail"
    } else {
        "not_validated"
    }
}

/// Pure: one record from a goal card's metadata. `landed` is the caller's
/// fact (a landed commit exists); `acceptance_basis` is
/// `acceptance_landing::summary_basis_text`. Cost and wall time are not on the
/// card, so they stay `None` here and the caller fills them from the ledger
/// (`orchestrator::run_end_goal_facts_for_card`); `hint_files` is not on the
/// card either (0).
pub(crate) fn record_from_meta(
    goal_id: &str,
    meta: &Value,
    landed: bool,
    acceptance_basis: Option<String>,
    recorded_at: String,
) -> ShadowRecord {
    let text = super::orchestrator::goal_task_contract_text(meta).unwrap_or_default();
    let baseline = BaselineTests::from_card_metadata(meta);
    let reproducer = match meta.get(GENERATED_REPRODUCER_CARD_KEY) {
        None | Some(Value::Null) => "absent",
        Some(v) => match serde_json::from_value::<IssueReproducerRecord>(v.clone()) {
            Ok(r) => reproducer_label(&r),
            _ => "not_validated",
        },
    };
    let escalation = meta.get("worker_escalated").filter(|v| !v.is_null());
    let attempt_ends: Vec<String> = meta
        .get("attempt_ends")
        .and_then(Value::as_array)
        .map(|ends| {
            ends.iter()
                .filter_map(|e| e.get("reason").and_then(Value::as_str).map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    // Prefer the model the engine actually served (first attempt), which is
    // set even when packs pin the route; fall back to the routing record.
    let served_first = meta
        .get("served_models")
        .and_then(Value::as_array)
        .and_then(|list| list.first())
        .and_then(|e| {
            let model = e.get("model").and_then(Value::as_str)?;
            let provider = e.get("provider").and_then(Value::as_str)?;
            Some(format!("{provider}/{model}"))
        });
    let worker_provider_model = served_first.or_else(|| {
        escalation.or(meta.get("model_routing")).and_then(|r| {
            let model = r.get("model").and_then(Value::as_str)?;
            Some(match r.get("provider").and_then(Value::as_str) {
                Some(p) => format!("{p}/{model}"),
                None => model.to_string(),
            })
        })
    });
    let attempts = meta
        .get("attempt_count")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .max(attempt_ends.len() as u64) as u32;
    let runnable = !super::developer::issue_observable::extract_issue_observable(&text)
        .reproducers
        .is_empty();
    ShadowRecord {
        goal_id: goal_id.to_string(),
        recorded_at,
        features: ShadowFeatures {
            ecosystem: baseline
                .as_ref()
                .and_then(|b| super::ecosystem_pick::check_command_ecosystem(&b.command))
                .map(|e| e.slug().to_string()),
            task_text_chars: text.chars().count(),
            issue_has_runnable_snippet: runnable,
            likely_files: super::goal_engine::likely_files_from(&[], &text).len(),
            hint_files: 0,
            baseline_status: baseline.as_ref().map(|b| {
                match b.status {
                    BaselineStatus::Verified => "ok",
                    BaselineStatus::Unverified => "unverified",
                }
                .to_string()
            }),
            baseline_failing: baseline.as_ref().map_or(0, |b| b.failing_ids.len()),
            reproducer: Some(reproducer.to_string()),
            worker_provider_model,
            planner_skipped: meta
                .get("roadmap_planning")
                .and_then(|r| r.get("planner_skipped"))
                .is_some_and(|s| !s.is_null()),
        },
        outcome: ShadowOutcome {
            attempts,
            escalated: escalation.is_some(),
            escalation_reason: escalation
                .and_then(|e| e.get("reason"))
                .and_then(Value::as_str)
                .map(str::to_string),
            acceptance_basis,
            landed,
            attempt_ends,
            cost_usd: None,
            wall_secs: None,
        },
    }
}

/// Pure: the record as one line of JSON (no trailing newline).
pub fn render_line(record: &ShadowRecord) -> String {
    serde_json::to_string(record).unwrap_or_default()
}

static WRITE_LOCK: Mutex<()> = Mutex::new(());
/// Records already written by this process, so a summary built twice does not
/// log a goal twice. Keyed by the outcome-bearing fields.
static SEEN: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

/// Append one line to `path`; a failure is logged and swallowed.
pub fn append_line_at(path: &Path, record: &ShadowRecord) {
    let _guard = WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let result = (|| -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?;
        writeln!(file, "{}", render_line(record))
    })();
    if let Err(e) = result {
        tracing::warn!(
            target: "permagentd::brain",
            "X7b: could not append the routing shadow log: {e}"
        );
    }
}

/// Record a goal's shadow line under the state root, once per distinct
/// outcome. Never fails the caller.
pub(crate) fn record_goal(record: ShadowRecord) {
    let key = format!(
        "{}|{}|{}|{:?}|{}",
        record.goal_id,
        record.outcome.attempts,
        record.outcome.landed,
        record.outcome.acceptance_basis,
        record.outcome.escalated
    );
    if !SEEN.lock().unwrap_or_else(|e| e.into_inner()).insert(key) {
        return;
    }
    let path: PathBuf = crate::config::paths::Paths::in_state_dir(SHADOW_LOG_FILE);
    append_line_at(&path, &record);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn served_model_wins_over_routing_records_and_fills_pinned_runs() {
        let pinned = json!({
            "original_task_contract": {"text": "Fix it."},
            "served_models": [
                {"session_id": "s", "attempt": "primary", "provider": "custom_deepseek", "model": "deepseek-reasoner"},
                {"session_id": "s2", "attempt": "partner", "provider": "minimax", "model": "MiniMax-M2.5"}
            ],
        });
        let rec = record_from_meta("g", &pinned, false, None, "t".into());
        assert_eq!(
            rec.features.worker_provider_model.as_deref(),
            Some("custom_deepseek/deepseek-reasoner")
        );
        let routed = json!({
            "original_task_contract": {"text": "Fix it."},
            "model_routing": {"provider": "p", "model": "m"},
        });
        let rec = record_from_meta("g", &routed, false, None, "t".into());
        assert_eq!(rec.features.worker_provider_model.as_deref(), Some("p/m"));
    }

    #[test]
    fn x7b_record_round_trips_and_renders_one_line() {
        let meta = json!({
            "original_task_contract": {"text": "Fix `foo()`.\n```python\nprint(1)\n```"},
            "attempt_ends": [{"session_id": "s", "reason": "turn_cap"}],
            "worker_escalated": {"session": "s2", "provider": "p", "model": "m", "reason": "r"},
            "attempt_count": 2,
        });
        let rec = record_from_meta("g1", &meta, true, Some("filter_pass".into()), "t".into());
        assert_eq!(rec.outcome.attempts, 2);
        assert!(rec.outcome.escalated && rec.outcome.landed);
        assert_eq!(rec.outcome.attempt_ends, vec!["turn_cap"]);
        assert_eq!(rec.features.worker_provider_model.as_deref(), Some("p/m"));
        assert_eq!(rec.features.reproducer.as_deref(), Some("absent"));
        let line = render_line(&rec);
        assert!(!line.contains('\n'));
        let back: ShadowRecord = serde_json::from_str(&line).unwrap();
        assert_eq!(back, rec);
    }

    #[test]
    fn x7b_append_writes_one_line_per_call() {
        let dir = std::env::temp_dir().join(format!("x7b-{}", std::process::id()));
        let path = dir.join(SHADOW_LOG_FILE);
        let rec = record_from_meta("g", &json!({}), false, None, "t".into());
        append_line_at(&path, &rec);
        append_line_at(&path, &rec);
        assert_eq!(std::fs::read_to_string(&path).unwrap().lines().count(), 2);
        let _ = std::fs::remove_dir_all(dir);
    }
}
