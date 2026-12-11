//! Deterministic rendering of eval results as text, Markdown, or JSON.
//!
//! Rendering is pure (no clocks, no environment) so the output is stable and
//! testable. Costs render to four decimal places; `n/a` marks an unknown cost or
//! an undefined ratio (e.g. $/solved with nothing solved).

use crate::metrics::{aggregate, Aggregate, TaskResult};
use crate::oracle::OracleOutcome;
use serde_json::json;

/// One tier's slice of a report: its identity plus the per-task results.
#[derive(Debug, Clone)]
pub struct TierReport {
    pub tier: String,
    pub provider: String,
    pub model: String,
    pub pinned_packs: bool,
    pub results: Vec<TaskResult>,
}

impl TierReport {
    pub fn aggregate(&self) -> Aggregate {
        aggregate(&self.results)
    }
}

/// Format an optional dollar amount to 4dp, or `n/a` when unknown.
pub fn fmt_usd(v: Option<f64>) -> String {
    match v {
        Some(x) => format!("${x:.4}"),
        None => "n/a".to_string(),
    }
}

/// Format a `[0,1]` fraction as a percentage to 1dp.
pub fn fmt_pct(fraction: f64) -> String {
    format!("{:.1}%", fraction * 100.0)
}

/// Per-task outcome label. [`OracleOutcome::NotRun`] renders as `SKIP` — a
/// distinct state from `FAIL`, so a budget-stopped task never reads as a
/// graded failure.
fn solved_mark(r: &TaskResult) -> &'static str {
    match r.oracle {
        OracleOutcome::NotRun => "SKIP",
        OracleOutcome::InfraError => "INFRA",
        OracleOutcome::ProviderRefused => "REFUSED",
        _ if r.solved => "PASS",
        _ => "FAIL",
    }
}

/// Oracle label for JSON reports (legacy `not_run` + `infra_reason` upgrades on read).
pub fn oracle_label_for_report(r: &TaskResult) -> &'static str {
    r.oracle.label()
}

/// Footnote marker appended to a tier's dollar figures when they carry caveats:
/// `†` when some task costs are unknown (all dollar figures are a lower bound),
/// `‡` when some are estimated (a further under-count). Empty when every cost
/// is known exactly — the markers must never silently vanish from a report
/// whose numbers are not what they look like.
fn cost_caveat_marker(agg: &Aggregate) -> String {
    let mut mark = String::new();
    if agg.any_cost_unknown {
        mark.push('†');
    }
    if agg.any_estimated {
        mark.push('‡');
    }
    mark
}

/// The Markdown footnote explaining `†`.
const MD_UNKNOWN_NOTE: &str = "† some task costs are unknown — dollar figures are a lower bound";

/// The Markdown footnote explaining `‡`.
const MD_ESTIMATED_NOTE: &str = "‡ some task costs are estimated — dollar figures may under-count";

/// L1: the one plain sentence every report states next to the two numbers.
pub const CANDIDATE_SENTENCE: &str = "Resolved (landed) counts only changes the harness landed \
     into the workspace; resolved including candidates also counts an unlanded goal-branch \
     candidate that passes the hidden tests, so the difference is work the model solved but \
     the harness did not land.";

/// L1: a tier's landed vs including-candidates resolution.
#[derive(Debug, Clone, PartialEq)]
pub struct CandidateTotals {
    /// Tasks attempted (not-run excluded).
    pub attempted: usize,
    /// Landed and resolved (`solved`).
    pub resolved_landed: usize,
    /// Landed-resolved, or an unlanded candidate resolved.
    pub resolved_including_candidates: usize,
    /// Tasks the model solved on a goal branch the harness did not land.
    pub lost_candidates: Vec<String>,
    /// Total known cost / `resolved_landed` (the headline $/solved).
    pub dollars_per_solved_landed: Option<f64>,
    /// Total known cost / `resolved_including_candidates`.
    pub dollars_per_solved_including_candidates: Option<f64>,
}

/// L1: [`CandidateTotals`] for one tier's results.
pub fn candidate_totals(results: &[TaskResult]) -> CandidateTotals {
    let agg = aggregate(results);
    let attempted: Vec<&TaskResult> = results.iter().filter(|r| r.oracle.attempted()).collect();
    let landed = attempted.iter().filter(|r| r.solved).count();
    let including = attempted
        .iter()
        .filter(|r| r.resolved_including_candidate())
        .count();
    let lost = attempted
        .iter()
        .filter(|r| !r.solved && r.candidate_resolved == Some(true))
        .map(|r| r.task_id.clone())
        .collect();
    let per = |n: usize| agg.total_cost_usd.filter(|_| n > 0).map(|c| c / n as f64);
    CandidateTotals {
        attempted: attempted.len(),
        resolved_landed: landed,
        resolved_including_candidates: including,
        lost_candidates: lost,
        dollars_per_solved_landed: per(landed),
        dollars_per_solved_including_candidates: per(including),
    }
}

/// Whether a tier's report should show the landed/candidate split: it has
/// SWE-bench rows, or any row carries a candidate.
fn shows_candidates(results: &[TaskResult]) -> bool {
    results.iter().any(|r| {
        r.category == crate::swebench::SWE_CATEGORY
            || r.candidate_source.is_some()
            || r.candidate_resolved.is_some()
    })
}

/// L2: the models that actually ran across a tier (union of every row's
/// `role_models` receipt) and the ledger models no receipt attributes.
/// `None` for the union when no row carried a receipt.
pub fn tier_models(
    results: &[TaskResult],
) -> (Option<crate::harness_log::RoleModelsReceipt>, Vec<String>) {
    let mut union: Option<crate::harness_log::RoleModelsReceipt> = None;
    let mut unattributed: Vec<String> = Vec::new();
    for r in results {
        if let Some(rm) = &r.signals.role_models {
            union.get_or_insert_with(Default::default).merge(rm);
        }
        for m in r.unattributed_models() {
            if !unattributed.contains(&m) {
                unattributed.push(m);
            }
        }
    }
    unattributed.sort();
    (union, unattributed)
}

/// The "models that ran" line, or `None` when nothing is known.
fn models_line(results: &[TaskResult]) -> Option<String> {
    let (union, unattributed) = tier_models(results);
    if union.is_none() && unattributed.is_empty() {
        return None;
    }
    let mut line = match &union {
        Some(rm) => format!("models that ran: {}", rm.summary_line()),
        None => "models that ran: no role_models receipt".to_string(),
    };
    if !unattributed.is_empty() {
        line.push_str(&format!(
            "; unattributed (in the ledger, no role): {}",
            unattributed.join(",")
        ));
    }
    Some(line)
}

/// The landed vs including-candidates line.
fn candidate_line(t: &CandidateTotals) -> String {
    format!(
        "resolved_landed={}/{} · resolved_including_candidates={}/{} · lost_candidates={}{} · \
         $/solved landed={} incl. candidates={}",
        t.resolved_landed,
        t.attempted,
        t.resolved_including_candidates,
        t.attempted,
        t.lost_candidates.len(),
        if t.lost_candidates.is_empty() {
            String::new()
        } else {
            format!(" ({})", t.lost_candidates.join(", "))
        },
        fmt_usd(t.dollars_per_solved_landed),
        fmt_usd(t.dollars_per_solved_including_candidates),
    )
}

/// A compact one-line-per-tier plaintext summary.
pub fn render_text(reports: &[TierReport]) -> String {
    let mut out = String::new();
    out.push_str("Permagent coding-harness eval\n");
    out.push_str("=============================\n");
    for tr in reports {
        let agg = tr.aggregate();
        out.push_str(&format!(
            "\n[{}]  provider={} model={} packs={}\n",
            tr.tier,
            tr.provider,
            tr.model,
            if tr.pinned_packs { "pinned" } else { "native" }
        ));
        for r in &tr.results {
            out.push_str(&format!(
                "  {:<6} {:<24} cost={:<10} {:.1}s{}\n",
                solved_mark(r),
                r.task_id,
                fmt_usd(r.cost.usd),
                r.duration_secs,
                if r.harness_timed_out {
                    " (timed out)"
                } else if r.oracle_timed_out {
                    // Lane K7: distinct from the harness timing out — the
                    // harness finished; the oracle's own grading run hit
                    // its wall-clock ceiling and could not produce a
                    // trustworthy verdict (reported `errored`, not `fail`).
                    " (oracle timed out)"
                } else {
                    ""
                },
            ));
        }
        out.push_str(&format!(
            "  --> {}/{} solved ({}), $/solved={}, median $/task={}, total={}{}{}\n",
            agg.solved,
            agg.attempted,
            fmt_pct(agg.pass_rate),
            fmt_usd(agg.dollars_per_solved),
            fmt_usd(agg.median_cost_per_task),
            fmt_usd(agg.total_cost_usd),
            if agg.any_cost_unknown {
                " [some costs unknown]"
            } else {
                ""
            },
            if agg.any_estimated {
                " [some costs estimated]"
            } else {
                ""
            },
        ));
        out.push_str(&format!(
            "  --> median wall-clock={}, tool calls={}, cache-hit={}, rate-limit events={}\n",
            match agg.median_duration_secs {
                Some(s) => format!("{s:.1}s"),
                None => "n/a".to_string(),
            },
            agg.total_tool_calls,
            match agg.cache_hit_rate {
                Some(r) => fmt_pct(r),
                None => "n/a".to_string(),
            },
            agg.total_rate_limit_events,
        ));
        if let Some(line) = models_line(&tr.results) {
            out.push_str(&format!("  --> {line}\n"));
        }
        if shows_candidates(&tr.results) {
            out.push_str(&format!(
                "  --> {}\n      {CANDIDATE_SENTENCE}\n",
                candidate_line(&candidate_totals(&tr.results))
            ));
        }
        if agg.not_run > 0 {
            out.push_str(&format!(
                "  --> {} task(s) skipped (budget stop) — pass-rate excludes them\n",
                agg.not_run
            ));
        }
        if agg.provider_refused > 0 {
            out.push_str(&format!(
                "  --> {} task(s) refused by the provider (billing/auth) — pass-rate excludes them\n",
                agg.provider_refused
            ));
        }
    }
    out
}

/// A Markdown report: a per-task table and an at-a-glance tier comparison.
pub fn render_markdown(reports: &[TierReport]) -> String {
    let mut out = String::new();
    out.push_str("# Permagent coding-harness eval\n\n");

    for tr in reports {
        let agg = tr.aggregate();
        out.push_str(&format!("## Tier `{}`\n\n", tr.tier));
        out.push_str(&format!(
            "- provider: `{}`  model: `{}`  packs: {}\n",
            tr.provider,
            tr.model,
            if tr.pinned_packs {
                "pinned"
            } else {
                "native routing"
            }
        ));
        let mark = cost_caveat_marker(&agg);
        out.push_str(&format!(
            "- **{}/{} solved** ({}) · **$/solved {}{mark}** · median $/task {}{mark} · total {}{mark}\n",
            agg.solved,
            agg.attempted,
            fmt_pct(agg.pass_rate),
            fmt_usd(agg.dollars_per_solved),
            fmt_usd(agg.median_cost_per_task),
            fmt_usd(agg.total_cost_usd),
        ));
        out.push_str(&format!(
            "- median wall-clock {} · tool calls {} · cache-hit {} · rate-limit events {}\n",
            match agg.median_duration_secs {
                Some(s) => format!("{s:.1}s"),
                None => "n/a".to_string(),
            },
            agg.total_tool_calls,
            match agg.cache_hit_rate {
                Some(r) => fmt_pct(r),
                None => "n/a".to_string(),
            },
            agg.total_rate_limit_events,
        ));
        if let Some(line) = models_line(&tr.results) {
            out.push_str(&format!("- {line}\n"));
        }
        if shows_candidates(&tr.results) {
            out.push_str(&format!(
                "- {}\n- {CANDIDATE_SENTENCE}\n",
                candidate_line(&candidate_totals(&tr.results))
            ));
        }
        if agg.any_cost_unknown {
            out.push_str(&format!("- {MD_UNKNOWN_NOTE}\n"));
        }
        if agg.any_estimated {
            out.push_str(&format!("- {MD_ESTIMATED_NOTE}\n"));
        }
        if agg.not_run > 0 {
            out.push_str(&format!(
                "- {} task(s) **skipped** (budget stop) — excluded from pass-rate\n",
                agg.not_run
            ));
        }
        if agg.provider_refused > 0 {
            out.push_str(&format!(
                "- {} task(s) **refused by the provider** (billing/auth) — excluded from pass-rate\n",
                agg.provider_refused
            ));
        }
        out.push('\n');
        out.push_str("| task | category | result | cost | seconds | tool calls |\n");
        out.push_str("|------|----------|--------|------|---------|------------|\n");
        for r in &tr.results {
            out.push_str(&format!(
                "| {} | {} | {} | {} | {:.1} | {} |\n",
                r.task_id,
                r.category,
                solved_mark(r),
                fmt_usd(r.cost.usd),
                r.duration_secs,
                r.signals.tool_calls,
            ));
        }
        out.push('\n');
    }

    if reports.len() > 1 {
        out.push_str("## Tier comparison\n\n");
        out.push_str(
            "| tier | pass-rate | solved | $/solved | median $/task | total $ | \
             median wall-clock | tool calls | cache-hit | rate-limits |\n",
        );
        out.push_str(
            "|------|-----------|--------|----------|---------------|---------|\
             --------------------|------------|-----------|-------------|\n",
        );
        let mut any_unknown = false;
        let mut any_estimated = false;
        for tr in reports {
            let agg = tr.aggregate();
            let mark = cost_caveat_marker(&agg);
            any_unknown |= agg.any_cost_unknown;
            any_estimated |= agg.any_estimated;
            out.push_str(&format!(
                "| {} | {} | {}/{} | {}{mark} | {}{mark} | {}{mark} | {} | {} | {} | {} |\n",
                tr.tier,
                fmt_pct(agg.pass_rate),
                agg.solved,
                agg.attempted,
                fmt_usd(agg.dollars_per_solved),
                fmt_usd(agg.median_cost_per_task),
                fmt_usd(agg.total_cost_usd),
                match agg.median_duration_secs {
                    Some(s) => format!("{s:.1}s"),
                    None => "n/a".to_string(),
                },
                agg.total_tool_calls,
                match agg.cache_hit_rate {
                    Some(r) => fmt_pct(r),
                    None => "n/a".to_string(),
                },
                agg.total_rate_limit_events,
            ));
        }
        out.push('\n');
        // Footnotes for any marker that appears in the comparison table, so a
        // reader who pastes just this table still sees the caveats.
        if any_unknown {
            out.push_str(&format!("{MD_UNKNOWN_NOTE}\n\n"));
        }
        if any_estimated {
            out.push_str(&format!("{MD_ESTIMATED_NOTE}\n\n"));
        }
    }
    out
}

/// A machine-readable JSON report.
pub fn render_json(reports: &[TierReport]) -> serde_json::Value {
    let tiers: Vec<serde_json::Value> = reports
        .iter()
        .map(|tr| {
            let agg = tr.aggregate();
            let cand = candidate_totals(&tr.results);
            let (union_models, unattributed) = tier_models(&tr.results);
            let tasks: Vec<serde_json::Value> = tr
                .results
                .iter()
                .map(|r| {
                    json!({
                        "task_id": r.task_id,
                        "category": r.category,
                        "solved": r.solved,
                        "oracle": oracle_label_for_report(r),
                        "cost_usd": r.cost.usd,
                        "cost_estimated": r.cost.estimated,
                        "ledger_rows": r.cost.ledger_rows,
                        "input_tokens": r.cost.input_tokens,
                        "output_tokens": r.cost.output_tokens,
                        "cache_read_tokens": r.cost.cache_read_tokens,
                        "cache_write_tokens": r.cost.cache_write_tokens,
                        "cache_hit_rate": r.cost.cache_hit_rate(),
                        // K18 (`## A45 design` Q3): per-role cost/offset
                        // accounting for this one task's isolated ledger —
                        // `null` on a ledger schema/run with no role data,
                        // never fabricated as zero.
                        "coordinator_usd": r.cost.coordinator_usd,
                        "worker_usd": r.cost.worker_usd,
                        "worker_local_tokens": r.cost.worker_local_tokens,
                        "worker_offset_usd": r.cost.worker_offset_usd,
                        "duration_secs": r.duration_secs,
                        "first_tool_ms": r.first_tool_ms,
                        "native_wall_ms": r.native_wall_ms,
                        "native_timing_phase": r.native_timing_phase,
                        "native_timing_root_session_id": r.native_timing_root_session_id,
                        "native_other_session_first_tool_ms": r.native_other_session_first_tool_ms,
                        "harness_exit": r.harness_exit,
                        "harness_timed_out": r.harness_timed_out,
                        // Lane K7: distinguishes an oracle that could not
                        // grade (wall-clock ceiling hit, forced `errored`)
                        // from a real fail/pass — see
                        // `crate::oracle::outcome_from_run`.
                        "oracle_exit": r.oracle_exit,
                        "oracle_timed_out": r.oracle_timed_out,
                        "oracle_secs": r.oracle_secs,
                        // Lane K6 / K6-b: the resolved wall-clock ceiling
                        // THIS task actually ran under (a `--harness-
                        // timeout-secs` CLI override if given, else
                        // `max(task cap or driver default, tier floor)`) —
                        // so `duration_secs`/`harness_timed_out` above can
                        // be read against the ceiling that produced them,
                        // not assumed from the task's static default.
                        "harness_timeout_secs": r.harness_timeout_secs,
                        "note": r.note,
                        "infra_reason": r.infra_reason,
                        "seed_commit": r.seed_commit,
                        // Lane R18c (A17 Q6): the G3 tool/DAG-selection
                        // verdict was computed per task (runner.rs) but
                        // never reached the report — `null` for every
                        // non-selection fixture, never fabricated.
                        "selection_correct": r.selection_correct,
                        "selection_check_failures": r.selection_check_failures,
                        "signals": {
                            "tool_calls": r.signals.tool_calls,
                            "tool_names": r.signals.tool_names,
                            // Lane K9: executed vs refused (a denial is the
                            // protocol working) — see `crate::harness_log`'s
                            // module docs. `executed_tool_names` is what
                            // `must_not_call`/`before` now grade against by
                            // default; `refused_tool_calls` is retained as
                            // evidence.
                            "executed_tool_names": r.signals.executed_tool_names,
                            "refused_tool_calls": r.signals.refused_tool_calls,
                            "rate_limit_events": r.signals.rate_limit_events,
                            "rate_limit_examples": r.signals.rate_limit_examples,
                            "max_turns_hit": r.signals.max_turns_hit,
                            // Lane K15: a provider-unavailable marker whose
                            // own line named a provider OTHER than this
                            // tier (so it was NOT grounds to override the
                            // oracle's verdict) — see
                            // `crate::provider_unavailable`'s module docs.
                            "provider_unavailable_ignored": r.signals.provider_unavailable_ignored,
                        },
                        // L1: `solved` keeps meaning landed and resolved;
                        // the unlanded candidate is reported beside it.
                        "landed_resolved": r.solved,
                        "candidate_resolved": r.candidate_resolved,
                        "candidate_source": r.candidate_source,
                        "candidate_patch_bytes": r.candidate_patch_bytes,
                        "candidate_note": r.candidate_note,
                        // Lane N: best-of-N labelling (null for a build
                        // that does not print the receipt suffix).
                        "best_of": r.best_of,
                        "attempts_dispatched": r.attempts_dispatched,
                        "selector": r.selector,
                        // L2: the models each role actually called (null
                        // for a build without the receipt), the ledger's
                        // models, and any the receipt does not attribute.
                        "role_models": r.signals.role_models,
                        "planner_fallbacks": r.signals.role_models.as_ref().map(|m| m.planner_fallbacks),
                        "ledger_models": r.ledger_models,
                        "provenance": r.provenance,
                        "unattributed_models": r.unattributed_models(),
                        // AR4: whether the goal's final attempt went to the
                        // escalation worker, which attempts did, and whether
                        // an escalated attempt produced the landed or
                        // candidate change (null when none was escalated).
                        "worker_escalated": r.worker_escalated(),
                        "escalated_attempts": r.signals.escalated_attempts,
                        "escalated_attempt_produced_change": r.escalated_attempt_produced_change(),
                    })
                })
                .collect();
            json!({
                "tier": tr.tier,
                "provider": tr.provider,
                "model": tr.model,
                "pinned_packs": tr.pinned_packs,
                "summary": {
                    "total": agg.total,
                    "attempted": agg.attempted,
                    "not_run": agg.not_run,
                    "provider_refused": agg.provider_refused,
                    "solved": agg.solved,
                    "pass_rate": agg.pass_rate,
                    "dollars_per_solved": agg.dollars_per_solved,
                    "median_cost_per_task": agg.median_cost_per_task,
                    "total_cost_usd": agg.total_cost_usd,
                    "any_cost_unknown": agg.any_cost_unknown,
                    "any_estimated": agg.any_estimated,
                    "median_duration_secs": agg.median_duration_secs,
                    "total_tool_calls": agg.total_tool_calls,
                    "total_rate_limit_events": agg.total_rate_limit_events,
                    "cache_hit_rate": agg.cache_hit_rate,
                    "dag_selection_pct": agg.dag_selection_pct,
                    // K18: run-wide per-role cost totals and the local-
                    // worker "offset" they represent — see `metrics::
                    // Aggregate`'s field docs.
                    "coordinator_usd": agg.coordinator_usd,
                    "worker_usd": agg.worker_usd,
                    "worker_offset_usd": agg.worker_offset_usd,
                    // L1: both truths — see CANDIDATE_SENTENCE.
                    "resolved_landed": cand.resolved_landed,
                    "resolved_including_candidates": cand.resolved_including_candidates,
                    "lost_candidates": cand.lost_candidates,
                    "dollars_per_solved_including_candidates": cand.dollars_per_solved_including_candidates,
                    // L2: union across tasks.
                    "role_models": union_models,
                    "planner_fallbacks": union_models.as_ref().map(|m| m.planner_fallbacks),
                    // AR4: tasks whose final attempt went to the escalation
                    // worker, and those where an escalated attempt produced
                    // the reported change.
                    "worker_escalated_tasks": tr.results.iter().filter(|r| r.worker_escalated()).count(),
                    "worker_escalation_produced_change": tr
                        .results
                        .iter()
                        .filter(|r| r.escalated_attempt_produced_change() == Some(true))
                        .count(),
                    "unattributed_models": unattributed,
                },
                "tasks": tasks,
            })
        })
        .collect();
    json!({ "tiers": tiers })
}

/// G3: the run-wide `dag_selection_pct` — correct tool/DAG selections over
/// every `category: "selection"` fixture attempted across ALL tiers in this
/// invocation (not just one). This is what `main.rs`'s `cmd_run` stamps onto
/// the JSON report's TOP level (alongside `run_id`/`generated_at`), which is
/// the exact field `permagent-eval graduate` (`graduate.rs::RunFile::
/// dag_selection_pct`) already reads — see that module's doc for why the
/// field lives at the top rather than per-tier: a retained grading run
/// conventionally exercises ONE model/tier, so a single run-wide scalar is
/// what `graduate` was built to consume. `None` when no tier in this
/// invocation attempted any selection fixture — never fabricated.
pub fn overall_dag_selection_pct(reports: &[TierReport]) -> Option<f64> {
    let all: Vec<TaskResult> = reports
        .iter()
        .flat_map(|tr| tr.results.iter().cloned())
        .collect();
    crate::metrics::dag_selection_pct(&all)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cost::CostReading;
    use crate::oracle::OracleOutcome;

    fn sample() -> TierReport {
        let mk = |id: &str, solved: bool, cost: f64| {
            let o = if solved {
                OracleOutcome::Pass
            } else {
                OracleOutcome::Fail
            };
            let mut r = TaskResult::new(id, "classic", o, CostReading::known(cost, false, 3));
            r.duration_secs = 12.3;
            r
        };
        TierReport {
            tier: "local".to_string(),
            provider: "ollama".to_string(),
            model: "qwen3".to_string(),
            pinned_packs: true,
            results: vec![mk("fizzbuzz", true, 0.0), mk("roman", false, 0.0)],
        }
    }

    #[test]
    fn m2_json_report_keeps_per_task_wire_provenance() {
        let mut tier = sample();
        let mut provenance = crate::provenance::RunModelProvenance::default();
        provenance.returned_models.insert("served-revision".into());
        provenance.requests.push(json!({
            "requested_model":"alias", "returned_model":"served-revision",
            "temperature":null, "temperature_sent":false,
            "endpoint_host":"api.example.test"
        }));
        tier.results[0].provenance = Some(provenance);
        let report = render_json(&[tier]);
        let p = &report["tiers"][0]["tasks"][0]["provenance"];
        assert_eq!(p["returned_models"], json!(["served-revision"]));
        assert_eq!(p["requests"][0]["temperature_sent"], false);
        assert!(p["requests"][0]["temperature"].is_null());
    }

    #[test]
    fn usd_and_pct_formatting() {
        assert_eq!(fmt_usd(Some(0.04213)), "$0.0421");
        assert_eq!(fmt_usd(None), "n/a");
        assert_eq!(fmt_pct(2.0 / 3.0), "66.7%");
    }

    #[test]
    fn text_report_contains_headline_numbers() {
        let text = render_text(&[sample()]);
        assert!(text.contains("[local]"));
        assert!(text.contains("1/2 solved"));
        assert!(text.contains("50.0%"));
        assert!(text.contains("PASS"));
        assert!(text.contains("FAIL"));
    }

    #[test]
    fn markdown_has_table_and_no_comparison_for_single_tier() {
        let md = render_markdown(&[sample()]);
        assert!(md.contains("## Tier `local`"));
        assert!(md.contains("| task | category | result | cost | seconds |"));
        assert!(!md.contains("## Tier comparison"));
    }

    #[test]
    fn markdown_adds_comparison_for_multiple_tiers() {
        let mut a = sample();
        a.tier = "local".to_string();
        let mut b = sample();
        b.tier = "frontier".to_string();
        let md = render_markdown(&[a, b]);
        assert!(md.contains("## Tier comparison"));
        assert!(md.contains("| frontier |"));
    }

    /// A tier with one known-but-estimated cost and one unknown cost, so both
    /// caveat flags are set.
    fn caveated_sample() -> TierReport {
        let mut solved_est = TaskResult::new(
            "alpha",
            "classic",
            OracleOutcome::Pass,
            CostReading::known(0.5, true, 2),
        );
        solved_est.duration_secs = 3.0;
        let mut solved_unknown = TaskResult::new(
            "bravo",
            "classic",
            OracleOutcome::Pass,
            CostReading::unknown(),
        );
        solved_unknown.duration_secs = 4.0;
        TierReport {
            tier: "kimi".to_string(),
            provider: "moonshot".to_string(),
            model: "kimi-k2.5".to_string(),
            pinned_packs: true,
            results: vec![solved_est, solved_unknown],
        }
    }

    #[test]
    fn text_report_renders_both_cost_caveats() {
        let text = render_text(&[caveated_sample()]);
        assert!(
            text.contains("[some costs unknown]"),
            "text must flag unknown costs: {text}"
        );
        assert!(
            text.contains("[some costs estimated]"),
            "text must flag estimated costs: {text}"
        );
    }

    #[test]
    fn text_report_omits_caveats_when_all_costs_known_exactly() {
        // sample() has two exactly-known ($0.00) costs — no caveats.
        let text = render_text(&[sample()]);
        assert!(!text.contains("some costs unknown"));
        assert!(!text.contains("some costs estimated"));
    }

    #[test]
    fn markdown_renders_cost_caveats_in_summary() {
        let md = render_markdown(&[caveated_sample()]);
        // The affected headline numbers carry BOTH footnote markers directly
        // (one known+estimated cost of $0.50 over 2 solves => $/solved $0.2500).
        assert!(
            md.contains("$/solved $0.2500†‡"),
            "markdown $/solved must carry the caveat markers: {md}"
        );
        assert!(
            md.contains("median $/task $0.5000†‡"),
            "markdown median must carry the caveat markers: {md}"
        );
        // …and both footnote note-lines are present so a pasted report is honest.
        assert!(
            md.contains(MD_UNKNOWN_NOTE),
            "markdown must render the unknown-cost note: {md}"
        );
        assert!(
            md.contains(MD_ESTIMATED_NOTE),
            "markdown must render the estimated-cost note: {md}"
        );
    }

    #[test]
    fn markdown_marks_caveats_in_the_tier_comparison_table() {
        let mut a = caveated_sample();
        a.tier = "kimi".to_string();
        let mut b = sample();
        b.tier = "frontier".to_string();
        let md = render_markdown(&[a, b]);
        assert!(md.contains("## Tier comparison"));
        // The comparison section must carry the marker + the footnote, so a
        // reader pasting only the table still sees the lower-bound caveat.
        let comparison = md.split("## Tier comparison").nth(1).unwrap();
        assert!(
            comparison.contains('†'),
            "comparison table must mark the caveated tier: {comparison}"
        );
        assert!(
            comparison.contains(MD_UNKNOWN_NOTE),
            "comparison must footnote the unknown-cost caveat: {comparison}"
        );
        assert!(
            comparison.contains(MD_ESTIMATED_NOTE),
            "comparison must footnote the estimated-cost caveat: {comparison}"
        );
    }

    #[test]
    fn markdown_omits_caveats_when_all_costs_known_exactly() {
        let md = render_markdown(&[sample()]);
        assert!(!md.contains(MD_UNKNOWN_NOTE));
        assert!(!md.contains(MD_ESTIMATED_NOTE));
        assert!(!md.contains('†'));
        assert!(!md.contains('‡'));
    }

    #[test]
    fn json_report_shape() {
        let v = render_json(&[sample()]);
        let tier = &v["tiers"][0];
        assert_eq!(tier["tier"], "local");
        assert_eq!(tier["summary"]["solved"], 1);
        assert_eq!(tier["summary"]["total"], 2);
        assert_eq!(tier["tasks"][0]["task_id"], "fizzbuzz");
        assert_eq!(tier["tasks"][0]["solved"], true);
        // $/solved with 1 solved and total cost 0.0 => 0.0
        assert_eq!(tier["summary"]["dollars_per_solved"], 0.0);
    }

    /// A tier report including a budget-stopped (`NotRun`) task, plus tool-call
    /// and rate-limit signals on the ones that did run — the shape the report
    /// must represent honestly.
    fn sample_with_skip_and_signals() -> TierReport {
        let mut solved = TaskResult::new(
            "alpha",
            "classic",
            OracleOutcome::Pass,
            CostReading::known_with_tokens(1.0, false, 1, Some(1000), Some(100), Some(400), None),
        );
        solved.duration_secs = 10.0;
        solved.signals.tool_calls = 4;
        solved.signals.tool_names = vec!["shell".to_string()];
        solved.signals.rate_limit_events = 1;
        solved.signals.rate_limit_examples =
            vec!["Z.AI rate limit — waited and retried, and it is still limited.".to_string()];

        let mut failed = TaskResult::new(
            "bravo",
            "classic",
            OracleOutcome::Fail,
            CostReading::known(0.5, false, 1),
        );
        failed.duration_secs = 20.0;
        failed.signals.tool_calls = 2;

        let mut skipped = TaskResult::new(
            "charlie",
            "classic",
            OracleOutcome::NotRun,
            CostReading::unknown(),
        );
        skipped.note = Some("skipped: --budget-usd cap reached".to_string());

        TierReport {
            tier: "sonnet5".to_string(),
            provider: "anthropic".to_string(),
            model: "claude-sonnet-5".to_string(),
            pinned_packs: true,
            results: vec![solved, failed, skipped],
        }
    }

    #[test]
    fn text_report_marks_not_run_as_skip_not_fail_and_shows_the_skip_count() {
        let text = render_text(&[sample_with_skip_and_signals()]);
        assert!(text.contains("SKIP"), "{text}");
        // pass-rate is over the 2 attempted tasks (1 solved of 2), not 3.
        assert!(text.contains("1/2 solved"), "{text}");
        assert!(text.contains("1 task(s) skipped"), "{text}");
    }

    /// Lane K7: an oracle-side timeout gets its own marker, distinct from
    /// `(timed out)` (the harness's own wall-clock ceiling) — a reader
    /// scanning the per-task lines must be able to tell "the agent's run
    /// hung" from "the grading run hung" without opening the JSON report.
    #[test]
    fn text_report_marks_an_oracle_timeout_distinctly_from_a_harness_timeout() {
        let mut oracle_timed_out = TaskResult::new(
            "delta",
            "classic",
            OracleOutcome::Errored,
            CostReading::unknown(),
        );
        oracle_timed_out.duration_secs = 5.0;
        oracle_timed_out.oracle_timed_out = true;

        let tr = TierReport {
            tier: "sonnet5".to_string(),
            provider: "anthropic".to_string(),
            model: "claude-sonnet-5".to_string(),
            pinned_packs: true,
            results: vec![oracle_timed_out],
        };
        let text = render_text(&[tr]);
        assert!(text.contains("(oracle timed out)"), "{text}");
        assert!(!text.contains("  (timed out)"), "{text}");
    }

    #[test]
    fn text_report_shows_median_wall_clock_tool_calls_cache_hit_and_rate_limits() {
        let text = render_text(&[sample_with_skip_and_signals()]);
        // median of [10.0, 20.0] (the not-run task is excluded) = 15.0s
        assert!(text.contains("median wall-clock=15.0s"), "{text}");
        assert!(text.contains("tool calls=6"), "{text}");
        // cache-hit: only "alpha" has known tokens => 400/1000 = 40.0%
        assert!(text.contains("cache-hit=40.0%"), "{text}");
        assert!(text.contains("rate-limit events=1"), "{text}");
    }

    #[test]
    fn markdown_shows_skip_count_and_new_columns() {
        let md = render_markdown(&[sample_with_skip_and_signals()]);
        assert!(md.contains("**skipped**"), "{md}");
        assert!(md.contains("median wall-clock 15.0s"), "{md}");
        assert!(md.contains("tool calls 6"), "{md}");
        assert!(md.contains("cache-hit 40.0%"), "{md}");
        assert!(md.contains("rate-limit events 1"), "{md}");
        // Per-task table carries the SKIP row and its tool-call column.
        assert!(md.contains("| charlie | classic | SKIP |"), "{md}");
        assert!(
            md.contains("| alpha | classic | PASS | $1.0000 | 10.0 | 4 |"),
            "{md}"
        );
    }

    #[test]
    fn json_report_carries_not_run_state_tokens_and_signals() {
        let v = render_json(&[sample_with_skip_and_signals()]);
        let tier = &v["tiers"][0];
        assert_eq!(tier["summary"]["total"], 3);
        assert_eq!(tier["summary"]["attempted"], 2);
        assert_eq!(tier["summary"]["not_run"], 1);
        // pass-rate 1/2, not 1/3.
        assert!((tier["summary"]["pass_rate"].as_f64().unwrap() - 0.5).abs() < 1e-9);

        let alpha = &tier["tasks"][0];
        assert_eq!(alpha["task_id"], "alpha");
        assert_eq!(alpha["input_tokens"], 1000);
        assert_eq!(alpha["cache_read_tokens"], 400);
        assert!((alpha["cache_hit_rate"].as_f64().unwrap() - 0.4).abs() < 1e-9);
        assert_eq!(alpha["signals"]["tool_calls"], 4);
        assert_eq!(alpha["signals"]["tool_names"][0], "shell");
        assert_eq!(alpha["signals"]["rate_limit_events"], 1);
        assert_eq!(
            alpha["signals"]["rate_limit_examples"][0],
            "Z.AI rate limit — waited and retried, and it is still limited."
        );

        let charlie = &tier["tasks"][2];
        assert_eq!(charlie["oracle"], "not_run");
        assert_eq!(charlie["solved"], false);
        assert_eq!(charlie["cost_usd"], serde_json::Value::Null);
    }

    // ── G3: dag_selection_pct in the JSON report ────────────────────────

    fn selection_report(tier: &str, verdicts: &[Option<bool>]) -> TierReport {
        let results = verdicts
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let mut r = TaskResult::new(
                    format!("select-{i}"),
                    "selection",
                    OracleOutcome::Pass,
                    CostReading::known(0.0, false, 1),
                );
                r.selection_correct = *v;
                r
            })
            .collect();
        TierReport {
            tier: tier.to_string(),
            provider: "anthropic".to_string(),
            model: "claude-sonnet-5".to_string(),
            pinned_packs: true,
            results,
        }
    }

    #[test]
    fn json_summary_carries_dag_selection_pct_per_tier() {
        let tr = selection_report("sonnet5", &[Some(true), Some(false), Some(true)]);
        let v = render_json(&[tr]);
        let pct = v["tiers"][0]["summary"]["dag_selection_pct"]
            .as_f64()
            .unwrap();
        assert!((pct - 2.0 / 3.0).abs() < 1e-12);
    }

    #[test]
    fn json_summary_dag_selection_pct_is_null_with_no_selection_fixtures() {
        let v = render_json(&[sample()]);
        assert!(v["tiers"][0]["summary"]["dag_selection_pct"].is_null());
    }

    #[test]
    fn overall_dag_selection_pct_combines_every_tier() {
        let a = selection_report("a", &[Some(true), Some(false)]);
        let b = selection_report("b", &[Some(true), Some(true)]);
        // 3 correct of 4 evaluated across both tiers.
        assert!((overall_dag_selection_pct(&[a, b]).unwrap() - 0.75).abs() < 1e-12);
    }

    #[test]
    fn overall_dag_selection_pct_is_none_when_nothing_attempted_a_selection_fixture() {
        assert_eq!(overall_dag_selection_pct(&[sample()]), None);
    }

    /// Lane R18c (A17 Q6): `selection_correct` was computed per task
    /// (`runner.rs`) but never reached the JSON report before this lane —
    /// a reader had only the tier-wide `dag_selection_pct` and no way to
    /// see WHICH select-* task(s) failed. Both the bool and its failure
    /// detail must round-trip into each task's JSON row.
    #[test]
    fn json_report_carries_selection_correct_and_failures_per_task() {
        let mut tr = selection_report("sonnet5", &[Some(true), Some(false)]);
        tr.results[1].selection_check_failures =
            vec!["must_call: escalate (never called)".to_string()];
        let v = render_json(&[tr]);
        let tasks = &v["tiers"][0]["tasks"];
        assert_eq!(tasks[0]["selection_correct"], true);
        assert!(tasks[0]["selection_check_failures"]
            .as_array()
            .unwrap()
            .is_empty());
        assert_eq!(tasks[1]["selection_correct"], false);
        assert_eq!(
            tasks[1]["selection_check_failures"][0],
            "must_call: escalate (never called)"
        );
    }

    /// A non-selection task's row carries `null`, never a fabricated verdict.
    #[test]
    fn json_report_selection_correct_is_null_for_a_non_selection_task() {
        let v = render_json(&[sample()]);
        assert!(v["tiers"][0]["tasks"][0]["selection_correct"].is_null());
    }

    // ── K18: per-role, per-provider cost accounting in the JSON report ─────

    #[test]
    fn json_report_carries_role_cost_per_task_and_in_summary() {
        let mut coordinator_only = TaskResult::new(
            "alpha",
            "classic",
            OracleOutcome::Pass,
            CostReading::known(0.10, false, 1),
        );
        coordinator_only.cost.coordinator_usd = Some(0.10);

        let mut with_local_worker = TaskResult::new(
            "bravo",
            "classic",
            OracleOutcome::Pass,
            CostReading::known(0.02, false, 1),
        );
        with_local_worker.cost.coordinator_usd = Some(0.02);
        with_local_worker.cost.worker_usd = Some(0.0);
        with_local_worker.cost.worker_local_tokens = Some(1_000);
        with_local_worker.cost.worker_offset_usd = crate::cost::worker_offset_usd(Some(1_000));

        let tr = TierReport {
            tier: "local".to_string(),
            provider: "ollama".to_string(),
            model: "qwen3".to_string(),
            pinned_packs: false,
            results: vec![coordinator_only, with_local_worker],
        };
        let v = render_json(&[tr]);
        let tasks = &v["tiers"][0]["tasks"];
        assert_eq!(tasks[0]["coordinator_usd"], 0.10);
        assert!(tasks[0]["worker_usd"].is_null());
        assert!(tasks[0]["worker_offset_usd"].is_null());

        assert_eq!(tasks[1]["worker_local_tokens"], 1_000);
        assert!(tasks[1]["worker_offset_usd"].as_f64().unwrap() > 0.0);

        let summary = &v["tiers"][0]["summary"];
        assert!((summary["coordinator_usd"].as_f64().unwrap() - 0.12).abs() < 1e-9);
        assert_eq!(summary["worker_usd"], 0.0);
        assert!(summary["worker_offset_usd"].as_f64().unwrap() > 0.0);
    }

    #[test]
    fn json_report_role_cost_is_null_without_role_data() {
        let v = render_json(&[sample()]);
        let summary = &v["tiers"][0]["summary"];
        assert!(summary["coordinator_usd"].is_null());
        assert!(summary["worker_usd"].is_null());
        assert!(summary["worker_offset_usd"].is_null());
        assert!(v["tiers"][0]["tasks"][0]["coordinator_usd"].is_null());
    }

    // ── L1/L2: landed vs including candidates, and the models that ran ──

    fn swe_row(id: &str, solved: bool, candidate: Option<bool>, cost: f64) -> TaskResult {
        let o = if solved {
            OracleOutcome::Pass
        } else {
            OracleOutcome::Fail
        };
        let mut r = TaskResult::new(id, "swe-bench", o, CostReading::known(cost, false, 3));
        r.candidate_resolved = candidate;
        r.candidate_source = candidate.map(|_| format!("goal/{id}@abc"));
        r
    }

    fn swe_tier() -> TierReport {
        let mut with_models = swe_row("a", true, None, 0.25);
        with_models.signals.role_models = Some(crate::harness_log::RoleModelsReceipt {
            coordinator: vec!["openai/gpt-5.4-mini".to_string()],
            planner: vec!["minimax/MiniMax-M2.5".to_string()],
            planner_fallbacks: 1,
            ..Default::default()
        });
        with_models.ledger_models = Some(vec![
            "openai/gpt-5.4-mini".to_string(),
            "zai/glm-5.2".to_string(),
        ]);
        TierReport {
            tier: "gpt54mini".to_string(),
            provider: "openai".to_string(),
            model: "gpt-5.4-mini".to_string(),
            pinned_packs: false,
            results: vec![
                with_models,
                swe_row("b", false, Some(true), 0.25),
                swe_row("c", false, Some(false), 0.25),
                swe_row("d", false, None, 0.25),
            ],
        }
    }

    /// AR4: the row says whether the final attempt was escalated and whether an
    /// escalated attempt produced the landed or candidate change; a run with
    /// no escalation reads false / null, never a guess.
    #[test]
    fn ar_report_row_records_escalation_and_whether_it_produced_the_change() {
        use crate::harness_log::{EscalatedAttempt, RoleModelsReceipt};
        let mut landed = swe_row("a", true, None, 0.25);
        landed.signals.escalated_attempts = vec![EscalatedAttempt {
            session_id: "s-9".to_string(),
            produced_reported_change: true,
        }];
        // Escalated, its branch is the judged candidate.
        let mut candidate = swe_row("b", false, Some(true), 0.25);
        candidate.candidate_source = Some("goal/s-7@abc".to_string());
        candidate.signals.escalated_attempts = vec![EscalatedAttempt {
            session_id: "s-7".to_string(),
            produced_reported_change: false,
        }];
        // Escalated (receipt only) but another attempt's change was reported.
        let mut other = swe_row("c", false, Some(false), 0.25);
        other.signals.role_models = Some(RoleModelsReceipt {
            worker_escalation: vec!["fake-prov/fake-strong".to_string()],
            ..Default::default()
        });
        let plain = swe_row("d", false, None, 0.25);
        let tier = TierReport {
            tier: "t".to_string(),
            provider: "p".to_string(),
            model: "m".to_string(),
            pinned_packs: false,
            results: vec![landed, candidate, other, plain],
        };
        let v = render_json(&[tier]);
        let tasks = &v["tiers"][0]["tasks"];
        assert_eq!(tasks[0]["worker_escalated"], true);
        assert_eq!(tasks[0]["escalated_attempt_produced_change"], true);
        assert_eq!(tasks[0]["escalated_attempts"][0]["session_id"], "s-9");
        assert_eq!(tasks[1]["escalated_attempt_produced_change"], true);
        assert_eq!(tasks[2]["worker_escalated"], true);
        assert_eq!(tasks[2]["escalated_attempt_produced_change"], false);
        assert_eq!(tasks[3]["worker_escalated"], false);
        assert!(tasks[3]["escalated_attempt_produced_change"].is_null());
        let summary = &v["tiers"][0]["summary"];
        assert_eq!(summary["worker_escalated_tasks"], 3);
        assert_eq!(summary["worker_escalation_produced_change"], 2);
    }

    /// Lane N: the JSON row carries `best_of`, `attempts_dispatched` and
    /// `selector` for `swe-summary` to label a run pass@N; a build that does
    /// not print the receipt suffix reads null, never 1.
    #[test]
    fn n3_report_row_records_the_best_of_fields() {
        let mut best = swe_row("a", true, None, 0.25);
        best.best_of = Some(2);
        best.attempts_dispatched = Some(2);
        best.selector = Some("agreement".to_string());
        let plain = swe_row("b", false, None, 0.25);
        let tier = TierReport {
            tier: "t".to_string(),
            provider: "p".to_string(),
            model: "m".to_string(),
            pinned_packs: false,
            results: vec![best, plain],
        };
        let v = render_json(&[tier]);
        let tasks = &v["tiers"][0]["tasks"];
        assert_eq!(tasks[0]["best_of"], 2);
        assert_eq!(tasks[0]["attempts_dispatched"], 2);
        assert_eq!(tasks[0]["selector"], "agreement");
        assert!(tasks[1]["best_of"].is_null());
        assert!(tasks[1]["attempts_dispatched"].is_null());
        assert!(tasks[1]["selector"].is_null());
    }

    #[test]
    fn candidate_totals_report_both_denominators_and_the_lost_tasks() {
        let t = candidate_totals(&swe_tier().results);
        assert_eq!(t.attempted, 4);
        assert_eq!(t.resolved_landed, 1);
        assert_eq!(t.resolved_including_candidates, 2);
        assert_eq!(t.lost_candidates, vec!["b"]);
        assert!((t.dollars_per_solved_landed.unwrap() - 1.0).abs() < 1e-9);
        assert!((t.dollars_per_solved_including_candidates.unwrap() - 0.5).abs() < 1e-9);
    }

    #[test]
    fn json_text_and_markdown_carry_both_numbers_and_the_models_that_ran() {
        let v = render_json(&[swe_tier()]);
        let summary = &v["tiers"][0]["summary"];
        assert_eq!(summary["solved"], 1, "solved stays landed-only");
        assert_eq!(summary["resolved_landed"], 1);
        assert_eq!(summary["resolved_including_candidates"], 2);
        assert_eq!(summary["lost_candidates"][0], "b");
        assert_eq!(summary["dollars_per_solved_including_candidates"], 0.5);
        assert_eq!(summary["planner_fallbacks"], 1);
        assert_eq!(summary["unattributed_models"][0], "zai/glm-5.2");
        let b = &v["tiers"][0]["tasks"][1];
        assert_eq!(b["solved"], false);
        assert_eq!(b["landed_resolved"], false);
        assert_eq!(b["candidate_resolved"], true);
        assert_eq!(b["candidate_source"], "goal/b@abc");
        assert!(b["role_models"].is_null(), "absent receipt stays null");
        assert_eq!(
            v["tiers"][0]["tasks"][0]["role_models"]["planner"][0],
            "minimax/MiniMax-M2.5"
        );

        let text = render_text(&[swe_tier()]);
        assert!(text.contains("model=gpt-5.4-mini"), "{text}");
        assert!(
            text.contains(
                "models that ran: coordinator=openai/gpt-5.4-mini planner=minimax/MiniMax-M2.5"
            ),
            "{text}"
        );
        assert!(
            text.contains(
                "resolved_landed=1/4 · resolved_including_candidates=2/4 · lost_candidates=1 (b)"
            ),
            "{text}"
        );
        assert!(text.contains(CANDIDATE_SENTENCE), "{text}");
        let md = render_markdown(&[swe_tier()]);
        assert!(md.contains(CANDIDATE_SENTENCE), "{md}");
        assert!(
            md.contains("unattributed (in the ledger, no role): zai/glm-5.2"),
            "{md}"
        );
        // A classic-only tier shows neither line.
        let classic = render_text(&[sample()]);
        assert!(!classic.contains("resolved_landed"));
        assert!(!classic.contains("models that ran"));
    }
}
