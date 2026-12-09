//! X3 + X4: landing by the deterministic acceptance filter; the reviewer is a
//! soft score.
//!
//! This module is the pure half: the switch, the constants, the per-candidate
//! acceptance record, the landing rule (shared with the eval replay through
//! [`permagent_eval::landing`]), the re-dispatch brief for a failing
//! candidate, the end-of-run basis text and the `acceptance` receipt tally.
//! Nothing here touches the database, git, a process or a model. The wiring
//! that gathers the facts and acts on the decision is
//! `orchestrator::acceptance_wiring`.
//!
//! Switch: `PERMAGENT_ACCEPTANCE_MODE=filters|legacy`, default `filters`.
//! `legacy` keeps every reviewer-veto path exactly as it was (the discriminating
//! check verdicts, the non-discriminating send-back, the weak-evidence second
//! opinion, the EBC downgrade, checkpoint reviews, review-critique
//! send-backs); `filters` bypasses them: the filters decide, the reviewer only
//! scores.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};

use serde_json::{json, Value};

pub use permagent_eval::landing::{
    acceptance_landing_decision, acceptance_landing_decision_with_policy, format_score,
    landing_order, minimal_diff_decided, reviewer_score_for_label, LandingBasis, LandingCandidate,
    LandingDecision, LandingPolicy, LandingTier, WithholdReason, ACCEPTANCE_UNVERIFIED_LAND_SCORE,
    CONFIDENT_REVIEW_SCORE, REVIEW_SCORE_APPROVE, REVIEW_SCORE_REQUEST_CHANGES,
    REVIEW_SCORE_UNCERTAIN, SELECTOR_MINIMAL_DIFF, UNATTENDED_BEST_EFFORT_ENV,
    UNVERIFIED_LAND_SCORE_ENV,
};

use super::acceptance_filter::{
    AcceptanceConfig, AcceptanceFilter, AcceptanceOutcome, AcceptanceVerdict, FactStatus,
    HistoryReadMode,
};

/// Config key (env or config) choosing how a candidate is accepted:
/// `filters` (default) or `legacy`.
pub const ACCEPTANCE_MODE_KEY: &str = "PERMAGENT_ACCEPTANCE_MODE";

/// How candidates are accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcceptanceMode {
    /// The deterministic filters decide landing; the reviewer is a score.
    Filters,
    /// Today's reviewer-decides ladder.
    Legacy,
}

impl AcceptanceMode {
    pub fn label(self) -> &'static str {
        match self {
            AcceptanceMode::Filters => "filters",
            AcceptanceMode::Legacy => "legacy",
        }
    }

    /// Pure: the mode a config text names. Only `legacy` selects the old
    /// ladder; anything else, or nothing, is `filters`.
    pub fn from_text(text: Option<&str>) -> Self {
        match text.map(|t| t.trim().to_ascii_lowercase()).as_deref() {
            Some("legacy") => AcceptanceMode::Legacy,
            _ => AcceptanceMode::Filters,
        }
    }
}

/// The mode when nothing configures one: `filters`. The crate's own unit
/// tests default to `legacy` instead, so the reviewer-veto tests written
/// before this node keep exercising the ladder they were written for; a test
/// of the filter path opts in with [`ModeGuard`].
fn default_mode() -> AcceptanceMode {
    if cfg!(test) {
        AcceptanceMode::Legacy
    } else {
        AcceptanceMode::Filters
    }
}

/// The configured mode ([`ACCEPTANCE_MODE_KEY`]), default `filters`.
pub fn acceptance_mode() -> AcceptanceMode {
    if super::orchestrator::pipeline_mode() == super::orchestrator::PipelineMode::SingleOwner {
        return AcceptanceMode::Filters;
    }
    #[cfg(test)]
    {
        if let Some(mode) = MODE_OVERRIDE.with(|cell| cell.get()) {
            return mode;
        }
    }
    match crate::config::Config::global().get_param::<Value>(ACCEPTANCE_MODE_KEY) {
        Ok(Value::String(text)) => AcceptanceMode::from_text(Some(&text)),
        _ => default_mode(),
    }
}

#[cfg(test)]
thread_local! {
    static MODE_OVERRIDE: std::cell::Cell<Option<AcceptanceMode>> =
        const { std::cell::Cell::new(None) };
}

/// Test-only: force the acceptance mode on this thread until the guard drops.
/// Thread-local, so parallel tests never see each other's mode; use it in a
/// current-thread runtime test (`#[tokio::test]`).
#[cfg(test)]
pub(crate) struct ModeGuard(Option<AcceptanceMode>);

#[cfg(test)]
impl ModeGuard {
    pub(crate) fn set(mode: AcceptanceMode) -> Self {
        Self(MODE_OVERRIDE.with(|cell| cell.replace(Some(mode))))
    }
}

#[cfg(test)]
impl Drop for ModeGuard {
    fn drop(&mut self) {
        MODE_OVERRIDE.with(|cell| cell.set(self.0));
    }
}

/// Whether the filters decide landing (the default).
pub fn filters_mode() -> bool {
    acceptance_mode() == AcceptanceMode::Filters
}

// H2 (2026-11-06, docs/qa/growth-actions-review-2026-11-06.md "Run log" and
// flow-tests-2026-11-06/SUMMARY.md "Real-work findings" #2): the
// `no_history_reads` rule is an answer-key guard for benchmarks, but it was
// always fatal, so it vetoed a correct change in the owner's own GetLadle repo
// because the worker listed git branches (`branch_listing_all`). Outside
// benchmark protocol it is now ADVISORY: the hit is still recorded and shown
// on the candidate's facts ("advisory: the worker read git history: ..."), but
// it does not fail the candidate. Benchmark protocol keeps it FATAL: the eval
// launchers set `PERMAGENT_WORKER_READ_FENCE=1` (runner.rs, swe_branch.rs);
// `PERMAGENT_WORKER_NETWORK_FENCE=1` counts too, and
// `PERMAGENT_HISTORY_READS=fail` forces it on anywhere.

/// Config key (env or config) that forces the history-read rule's mode:
/// `fail` makes it fatal outside benchmark protocol too.
pub const HISTORY_READS_KEY: &str = "PERMAGENT_HISTORY_READS";

/// Pure: the history-read mode for the given switches. A fence (benchmark
/// protocol) or an explicit `fail` is fatal; anything else is advisory. An
/// explicit `advisory` never weakens a benchmark run.
pub fn history_read_mode_for(
    read_fence: bool,
    network_fence: bool,
    explicit: Option<&str>,
) -> HistoryReadMode {
    let forced_fail = explicit
        .map(|t| t.trim().eq_ignore_ascii_case("fail"))
        .unwrap_or(false);
    if read_fence || network_fence || forced_fail {
        HistoryReadMode::Fail
    } else {
        HistoryReadMode::Advisory
    }
}

/// A config switch that is on: `true` or the integer `1` (Config turns
/// `X=1` from the environment into a JSON number), or the text `1`/`true`.
fn config_switch_on(key: &str) -> bool {
    match crate::config::Config::global().get_param::<Value>(key) {
        Ok(Value::Bool(on)) => on,
        Ok(Value::Number(n)) => n.as_i64() == Some(1),
        Ok(Value::String(s)) => matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true"),
        _ => false,
    }
}

/// The history-read mode this process's acceptance filter uses (H2).
pub fn history_read_mode() -> HistoryReadMode {
    let explicit = match crate::config::Config::global().get_param::<Value>(HISTORY_READS_KEY) {
        Ok(Value::String(text)) => Some(text),
        _ => None,
    };
    history_read_mode_for(
        config_switch_on(crate::security::write_jail::WORKER_READ_FENCE_KEY),
        config_switch_on(super::developer::shell::WORKER_NETWORK_FENCE_KEY),
        explicit.as_deref(),
    )
}

// ── No-change verification (2026-11-09) ─────────────────────────────────────
//
// A product goal can already be met in the code. Growth trials GS-2 1-5
// (docs/qa/growth-actions-review-2026-11-06.md): three times the worker
// correctly made no change and the goal was reported as failed
// (`no_candidate_diff`); once it made a cosmetic edit to have something to
// submit, which the reviewer rightly rejected. A single-owner worker that finds
// every part of its goal already met now ends with a `NO_CHANGE_NEEDED:
// <evidence>` line, and the review ladder verifies that claim against the
// unchanged tree: an explicit APPROVE completes the goal as
// `verified_no_change`, with nothing landed.
//
// Product runs only. A benchmark task always needs a change, so under
// benchmark protocol (the eval launchers' read fence, or a network fence) or
// benchmark submission (the unattended best-effort landing policy) a no-op
// stays a failed submission, the worker brief stays byte-identical, and the
// reviewer is never asked.

/// Config key (env or config) that turns no-change verification off in a
/// product run: `0`, `false` or `off`. Default on. It can never turn it on
/// under benchmark protocol.
pub const NO_CHANGE_VERIFICATION_KEY: &str = "PERMAGENT_NO_CHANGE_VERIFICATION";

/// The card key of a verified no-change completion: the reviewer, its
/// reasoning and the evidence, written when the final reviewer APPROVEd the
/// claim. Its presence names the goal's basis in the end-of-run summary.
pub const VERIFIED_NO_CHANGE_METADATA_KEY: &str = "verified_no_change";

/// The basis label of a verified no-change completion.
pub const VERIFIED_NO_CHANGE_BASIS: &str = "verified_no_change";

/// The card key of a no-change review that did not confirm the claim (kept
/// for the record; the goal takes the ordinary no-diff failure path).
pub const NO_CHANGE_REVIEW_METADATA_KEY: &str = "no_change_review";

/// Whether this process runs under benchmark protocol: the eval launchers set
/// the worker read fence (`runner.rs`, `swe_branch.rs`); a network fence
/// counts too. The same switches that make the history-read rule fatal (H2).
pub fn benchmark_protocol() -> bool {
    config_switch_on(crate::security::write_jail::WORKER_READ_FENCE_KEY)
        || config_switch_on(super::developer::shell::WORKER_NETWORK_FENCE_KEY)
}

/// Pure: whether a no-change claim may be verified. Off under benchmark
/// protocol or benchmark submission (`unattended_best_effort`), whatever the
/// switch says; otherwise on unless `explicit` turns it off.
pub fn no_change_verification_for(
    benchmark_protocol: bool,
    unattended_best_effort: bool,
    explicit: Option<&str>,
) -> bool {
    if benchmark_protocol || unattended_best_effort {
        return false;
    }
    !explicit
        .map(|text| {
            matches!(
                text.trim().to_ascii_lowercase().as_str(),
                "0" | "false" | "off"
            )
        })
        .unwrap_or(false)
}

/// The [`NO_CHANGE_VERIFICATION_KEY`] switch as text (`None` when unset).
pub fn no_change_verification_switch() -> Option<String> {
    match crate::config::Config::global().get_param::<Value>(NO_CHANGE_VERIFICATION_KEY) {
        Ok(Value::String(text)) => Some(text),
        Ok(Value::Bool(on)) => Some(on.to_string()),
        Ok(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    }
}

/// The acceptance filter the harness lands candidates by (H2: its
/// history-read rule is scoped by [`history_read_mode`]).
pub fn harness_acceptance_filter() -> AcceptanceFilter {
    AcceptanceFilter::new(AcceptanceConfig {
        history_reads: history_read_mode(),
        ..AcceptanceConfig::default()
    })
}

/// Most escalated attempts an `Unverified`, low-scored candidate earns. The
/// design rules ONE; the worker-escalation record is once per goal as well.
pub const ACCEPTANCE_MAX_ESCALATED_ATTEMPTS: u32 = 1;

/// Most earlier candidates (attempt tips) the landing decision evaluates
/// beyond the one that just ended; the newest ones are kept. Each evaluation
/// is one deterministic test run in that attempt's own worktree.
pub const ACCEPTANCE_MAX_EXTRA_CANDIDATES: usize = 2;

/// Longest text one fact or reason keeps on the card.
const ACCEPTANCE_TEXT_CAP: usize = 400;

/// Candidate-log entry key holding the [`CandidateAcceptance`].
pub const ACCEPTANCE_ENTRY_KEY: &str = "acceptance";

/// Card metadata key: the landing basis of the goal,
/// `{basis, key, score, tip, reasons, recorded_at}`.
pub const ACCEPTANCE_LANDING_METADATA_KEY: &str = "acceptance_landing";

/// Card metadata key: set when the goal asked for its one escalated attempt;
/// read by the worker-escalation decision. X6a: the value says WHY, one of
/// [`ACCEPTANCE_ESCALATION_FAIL`] or [`ACCEPTANCE_ESCALATION_LOW_SCORE`]; a
/// card written before X6a holds `true`, which reads as the low-score request.
pub const ACCEPTANCE_ESCALATION_METADATA_KEY: &str = "acceptance_escalation_requested";

/// X6a: the escalated attempt was requested because the candidate FAILED a
/// deterministic filter. A second same-model Fail parked the goal (the
/// send-back gate allows one), so a filter Fail never reached the escalation
/// worker before this value existed.
pub const ACCEPTANCE_ESCALATION_FAIL: &str = "fail";

/// The escalated attempt was requested because an `Unverified` candidate was
/// scored below the landing bar (X4a). Also what a legacy `true` flag means.
pub const ACCEPTANCE_ESCALATION_LOW_SCORE: &str = "low_score";

fn clip(text: &str) -> String {
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= ACCEPTANCE_TEXT_CAP {
        return flat;
    }
    let mut cut: String = flat.chars().take(ACCEPTANCE_TEXT_CAP).collect();
    cut.push('…');
    cut
}

/// The tier an acceptance outcome stands for.
pub fn tier_of(outcome: &AcceptanceOutcome) -> LandingTier {
    match outcome {
        AcceptanceOutcome::Pass => LandingTier::Pass,
        AcceptanceOutcome::Unverified(_) => LandingTier::Unverified,
        AcceptanceOutcome::Fail(_) => LandingTier::Fail,
    }
}

/// What the filters, and where one was obtained the reviewer, said about one
/// candidate; the `acceptance` entry of the candidate log.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CandidateAcceptance {
    pub outcome: Option<LandingTier>,
    /// `(filter, status, reason)` per filter.
    pub facts: Vec<(String, String, String)>,
    /// The deciding reasons (`<filter>: <why>`) of a `Fail` or `Unverified`.
    pub reasons: Vec<String>,
    /// The reviewer's soft score; `None` when no reviewer round ran or none
    /// gave a verdict.
    pub score: Option<f64>,
    /// The reviewer's findings, stored as information, never as a gate.
    pub findings: Vec<String>,
    /// The landing basis label once the candidate landed.
    pub basis: Option<String>,
    /// X2c: the filters that counted against the candidate without failing
    /// it (`AcceptanceVerdict::penalties`; today `no_newly_failing_tests`).
    /// A penalised candidate scores 0 in the landing rule. Absent in an older
    /// log entry, which reads as none.
    pub penalties: Vec<String>,
    /// Lane C: the issue critic's requirements this candidate does not cover
    /// and the changes the issue did not ask for, set ONLY when the critic's
    /// effect applied (a flagged finding with an attempt left); the next
    /// attempt's brief carries them verbatim. Absent in an older log entry,
    /// which reads as none.
    pub critic_uncovered: Vec<String>,
    pub critic_extra: Vec<String>,
    /// Step 2c (user ruling 2026-11-09): `findings` are the deciding UNCERTAIN
    /// reviewer's own, each checked by the host against the reviewed commit
    /// and supported, so they are concrete enough for the worker's one repair
    /// round. A REQUEST_CHANGES round's findings are always host-checked;
    /// this marks the UNCERTAIN case. Absent in an older log entry, which
    /// reads as false.
    pub findings_checked: bool,
}

impl CandidateAcceptance {
    /// From the filter's verdict.
    pub fn from_verdict(verdict: &AcceptanceVerdict) -> Self {
        let reasons = match &verdict.outcome {
            AcceptanceOutcome::Pass => Vec::new(),
            AcceptanceOutcome::Fail(r) | AcceptanceOutcome::Unverified(r) => r.clone(),
        };
        Self {
            outcome: Some(tier_of(&verdict.outcome)),
            facts: verdict
                .facts
                .iter()
                .map(|f| {
                    (
                        f.filter.to_string(),
                        match f.status {
                            FactStatus::Pass => "pass",
                            FactStatus::Fail => "fail",
                            FactStatus::Unverified => "unverified",
                        }
                        .to_string(),
                        clip(&f.reason),
                    )
                })
                .collect(),
            reasons: reasons.iter().map(|r| clip(r)).collect(),
            score: None,
            findings: Vec::new(),
            basis: None,
            penalties: verdict.penalties.iter().map(|p| p.to_string()).collect(),
            critic_uncovered: Vec::new(),
            critic_extra: Vec::new(),
            findings_checked: false,
        }
    }

    /// X2c: whether the filters recorded a score penalty.
    pub fn penalised(&self) -> bool {
        !self.penalties.is_empty()
    }

    pub fn tier(&self) -> LandingTier {
        self.outcome.unwrap_or(LandingTier::Unverified)
    }

    /// `{outcome, facts, score, basis, reasons, findings}`.
    pub fn to_value(&self) -> Value {
        json!({
            "outcome": self.tier().label(),
            "facts": self.facts.iter().map(|(filter, status, reason)| json!({
                "filter": filter,
                "status": status,
                "reason": reason,
            })).collect::<Vec<_>>(),
            "score": self.score,
            "basis": self.basis,
            "reasons": self.reasons,
            "findings": self.findings,
            "penalties": self.penalties,
            "critic_uncovered": self.critic_uncovered,
            "critic_extra": self.critic_extra,
            "findings_checked": self.findings_checked,
        })
    }

    /// The record on a candidate-log entry, when it has a readable one.
    pub fn from_value(value: &Value) -> Option<Self> {
        let outcome = LandingTier::parse(value.get("outcome")?.as_str()?)?;
        let strings = |key: &str| -> Vec<String> {
            value
                .get(key)
                .and_then(|v| v.as_array())
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default()
        };
        let facts = value
            .get("facts")
            .and_then(|v| v.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|f| {
                        Some((
                            f.get("filter")?.as_str()?.to_string(),
                            f.get("status")?.as_str()?.to_string(),
                            f.get("reason")?.as_str()?.to_string(),
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default();
        Some(Self {
            outcome: Some(outcome),
            facts,
            reasons: strings("reasons"),
            score: value.get("score").and_then(|v| v.as_f64()),
            findings: strings("findings"),
            basis: value
                .get("basis")
                .and_then(|v| v.as_str())
                .map(str::to_string),
            penalties: strings("penalties"),
            critic_uncovered: strings("critic_uncovered"),
            critic_extra: strings("critic_extra"),
            findings_checked: value
                .get("findings_checked")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
        })
    }
}

/// The reviewer's score from its rounds' verdict labels: the deciding (last)
/// round that gave a verdict; `None` when none did (every round errored or
/// was interrupted).
pub fn reviewer_score_from_labels<'a>(labels: impl IntoIterator<Item = &'a str>) -> Option<f64> {
    labels
        .into_iter()
        .filter_map(reviewer_score_for_label)
        .last()
}

// ── candidates on the card ──────────────────────────────────────────────────

/// One candidate-log entry as the landing decision reads it.
#[derive(Debug, Clone, PartialEq)]
pub struct LogCandidate {
    pub session: Option<String>,
    pub tip: String,
    pub attempt: u32,
    pub standing_rank: u8,
    /// Lane R3: the changed-line count of the candidate's normalised diff
    /// (`candidate_log[].diff_lines`); `None` for an entry that predates it.
    pub diff_lines: Option<u32>,
    pub acceptance: Option<CandidateAcceptance>,
}

/// The tip standing's rank, as the replay reads it (`nothing 0 .. landed 5`).
pub fn standing_rank(standing: &str) -> u8 {
    match standing {
        "checkpoint_with_diff" => 1,
        "verified_pass" => 2,
        "verified_pass_discriminating" => 3,
        "reviewed_approved" => 4,
        "landed" => 5,
        _ => 0,
    }
}

/// Pure: every candidate-log entry that has a tip, oldest first.
pub fn candidates_from_log(meta: &Value) -> Vec<LogCandidate> {
    meta.get("candidate_log")
        .and_then(|v| v.as_array())
        .map(|entries| {
            entries
                .iter()
                .filter_map(|e| {
                    let tip = e.get("tip")?.as_str()?.to_string();
                    Some(LogCandidate {
                        session: e
                            .get("session")
                            .and_then(|v| v.as_str())
                            .map(str::to_string),
                        tip,
                        attempt: e.get("attempt").and_then(|v| v.as_u64()).unwrap_or(0) as u32,
                        standing_rank: standing_rank(
                            e.get("standing").and_then(|v| v.as_str()).unwrap_or(""),
                        ),
                        diff_lines: e
                            .get("diff_lines")
                            .and_then(|v| v.as_u64())
                            .map(|n| n as u32),
                        acceptance: e
                            .get(ACCEPTANCE_ENTRY_KEY)
                            .and_then(CandidateAcceptance::from_value),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The landing rule's input for `candidates` (each must carry an acceptance
/// record; one without is treated as `Unverified`, unscored).
pub fn landing_candidates(candidates: &[LogCandidate]) -> Vec<LandingCandidate> {
    candidates
        .iter()
        .map(|c| LandingCandidate {
            tier: c
                .acceptance
                .as_ref()
                .map_or(LandingTier::Unverified, CandidateAcceptance::tier),
            score: c.acceptance.as_ref().and_then(|a| a.score),
            standing_rank: c.standing_rank,
            attempt: c.attempt,
            penalised: c.acceptance.as_ref().is_some_and(|a| a.penalised()),
            // X4d: the facts that passed outright; more wins before the score.
            verified_facts: c.acceptance.as_ref().map_or(0, |a| {
                a.facts
                    .iter()
                    .filter(|(_, status, _)| status == "pass")
                    .count() as u8
            }),
            // Lane R3: the smaller diff wins a tie before standing / attempt.
            diff_lines: c.diff_lines,
        })
        .collect()
}

// ── facts read from git / the transcript ────────────────────────────────────

/// Pure: the paths a unified diff changes (`b/` side; the `a/` side for a
/// deletion), in order, de-duplicated.
pub fn changed_paths_from_diff(diff: &str) -> Vec<String> {
    let mut paths: Vec<String> = Vec::new();
    for line in diff.lines() {
        let Some(rest) = line.strip_prefix("diff --git ") else {
            continue;
        };
        let path = rest
            .split_once(" b/")
            .map(|(_, b)| b.trim().to_string())
            .or_else(|| {
                rest.strip_prefix("a/")
                    .and_then(|a| a.split_whitespace().next())
                    .map(str::to_string)
            });
        if let Some(path) = path.filter(|p| !p.is_empty()) {
            if !paths.contains(&path) {
                paths.push(path);
            }
        }
    }
    paths
}

/// Pure: the shell commands a worker session ran, from its transcript rows
/// (`(role, content)` as `dispatch_brief::load_transcript_rows` returns them).
/// `None` when there are no rows at all (no transcript to check).
pub fn shell_commands_from_rows(rows: &[(String, Value)]) -> Option<Vec<String>> {
    if rows.is_empty() {
        return None;
    }
    let mut commands = Vec::new();
    for (_, content) in rows {
        let Some(items) = content.as_array() else {
            continue;
        };
        for item in items {
            if item.get("type").and_then(|t| t.as_str()) != Some("toolRequest") {
                continue;
            }
            let Some(call) = item.pointer("/toolCall/value") else {
                continue;
            };
            let name = call.get("name").and_then(|n| n.as_str()).unwrap_or("");
            if name != "shell" && !name.ends_with("__shell") {
                continue;
            }
            if let Some(command) = call.pointer("/arguments/command").and_then(|c| c.as_str()) {
                commands.push(command.to_string());
            }
        }
    }
    Some(commands)
}

// ── re-dispatch brief ───────────────────────────────────────────────────────

/// Pure: the lines a failing candidate's re-dispatch brief carries. The first
/// names the rule; then every failing fact exactly as the filter stated it
/// (newly failing test ids, the reproducer's output, the weakening finding, the
/// history-read command); then, as information and never as a gate, what the
/// reviewer found. The next candidate is filtered again.
pub fn failing_facts_brief(acceptance: &CandidateAcceptance) -> Vec<String> {
    let mut lines = vec![
        "[ACCEPTANCE_FILTER_FAIL] The deterministic acceptance filter rejected this candidate, \
         so it cannot land as it is. Fix exactly these facts, then verify and declare done \
         again; the next candidate is filtered again."
            .to_string(),
    ];
    for (filter, status, reason) in &acceptance.facts {
        if status == "fail" {
            lines.push(format!("{filter}: {reason}"));
        }
    }
    if lines.len() == 1 {
        for reason in &acceptance.reasons {
            lines.push(reason.clone());
        }
    }
    for finding in &acceptance.findings {
        lines.push(format!(
            "Reviewer note (information only, not a gate): {finding}"
        ));
    }
    lines
}

/// X2c: the `[ACCEPTANCE_PENALTY]` lines of a penalised candidate, one per
/// penalising fact, so the escalated brief says why a candidate the reviewer
/// may have liked still scored 0. Empty when it carries no penalty.
pub fn penalty_lines(acceptance: &CandidateAcceptance) -> Vec<String> {
    acceptance
        .penalties
        .iter()
        .map(|filter| {
            let reason = acceptance
                .facts
                .iter()
                .find(|(f, _, _)| f == filter)
                .map(|(_, _, reason)| reason.trim_end_matches(" (score penalty)").to_string())
                .unwrap_or_else(|| filter.clone());
            format!(
                "[ACCEPTANCE_PENALTY] {reason}. The candidate was not rejected, but a failing \
                 test that passed before the change counts against it: if the failure is the \
                 intended behaviour change, say so; otherwise make that test pass again."
            )
        })
        .collect()
}

/// X2c: the basis a candidate lands on when the one escalation could not be
/// requested after all: `unverified_penalised(<score>)` for a penalised one,
/// else `unverified_best_effort`.
pub fn best_effort_basis(acceptance: &CandidateAcceptance) -> LandingBasis {
    if acceptance.penalised() {
        LandingBasis::UnverifiedPenalised(acceptance.score.unwrap_or(0.0))
    } else {
        LandingBasis::UnverifiedBestEffort
    }
}

/// Pure: the lines an escalated attempt carries beside the prior candidate's
/// reviewer findings: why the candidate did not land on its own.
pub fn escalation_brief(acceptance: &CandidateAcceptance) -> Vec<String> {
    let score = acceptance.score.map_or("none".to_string(), format_score);
    let mut lines = vec![format!(
        "[ACCEPTANCE_UNVERIFIED_LOW_SCORE] The previous candidate passed no failing filter but \
         could not be verified, and the reviewer's verdict was {} (score {score}), not a \
         confident approval. This stronger attempt is the goal's one escalation: produce a \
         candidate whose behaviour is checked, then declare done.",
        verdict_word(acceptance.score)
    )];
    lines.extend(penalty_lines(acceptance));
    // Lane C: what the issue critic found missing, verbatim.
    lines.extend(permagent_eval::critic_replay::brief_lines(
        &acceptance.critic_uncovered,
        &acceptance.critic_extra,
    ));
    for reason in &acceptance.reasons {
        lines.push(format!("not verified: {reason}"));
    }
    for finding in &acceptance.findings {
        lines.push(format!(
            "Reviewer note (information only, not a gate): {finding}"
        ));
    }
    lines
}

/// User ruling 2026-10-19: the reason prefix of an `Unverified` candidate withheld
/// because no reviewer score round could run.
pub const UNVERIFIED_UNREVIEWED_PREFIX: &str = "[ACCEPTANCE_UNVERIFIED_UNREVIEWED]";

/// The reason prefix of an `Unverified` candidate a reviewer scored below the
/// bar with no escalated attempt left (the escalation brief's own prefix).
pub const UNVERIFIED_LOW_SCORE_PREFIX: &str = "[ACCEPTANCE_UNVERIFIED_LOW_SCORE]";

/// Pure: the exact reason an `Unverified` candidate did not land. It names what
/// the filters could not verify, and either why no reviewer score was obtained
/// (the refusal or error the round recorded) or the score it was given.
pub fn withheld_reason(acceptance: &CandidateAcceptance, why: WithholdReason) -> String {
    let unverified = if acceptance.reasons.is_empty() {
        "the acceptance filters could not verify it".to_string()
    } else {
        acceptance.reasons.join("; ")
    };
    match why {
        WithholdReason::NotReviewed => {
            let cause = if acceptance.findings.is_empty() {
                "no reviewer round returned a verdict".to_string()
            } else {
                acceptance.findings.join("; ")
            };
            format!(
                "{UNVERIFIED_UNREVIEWED_PREFIX} withheld; review required: the candidate is \
                 unverified ({unverified}) and no reviewer score round could run ({cause}); an \
                 unverified candidate never lands without one, so nothing was landed. The \
                 change is kept on its goal branch for review."
            )
        }
        WithholdReason::ReviewedBelowBar => format!(
            "{UNVERIFIED_LOW_SCORE_PREFIX} withheld; review required: the candidate is \
             unverified ({unverified}) and the final reviewer's verdict was {} (score {}), not \
             a confident approval, with no escalated attempt left, so nothing was landed. The \
             change is kept on its goal branch for review.",
            verdict_word(acceptance.score),
            acceptance
                .score
                .map_or_else(|| "none".to_string(), format_score),
        ),
    }
}

/// The verdict a reviewer score stands for, in words.
fn verdict_word(score: Option<f64>) -> &'static str {
    match score {
        Some(s) if s >= REVIEW_SCORE_APPROVE => "an approval of a penalised candidate",
        Some(s) if s >= REVIEW_SCORE_UNCERTAIN => "UNCERTAIN",
        Some(_) => "REQUEST_CHANGES",
        None => "missing",
    }
}

// ── end-of-run basis ────────────────────────────────────────────────────────

/// Longest reasons text the summary prints for a failed goal.
const SUMMARY_REASONS_CAP: usize = 240;

/// Pure: the basis the end-of-run summary names for a goal: `filter_pass`,
/// `unverified_reviewed(0.5)`, `unverified_best_effort`,
/// `unverified_penalised(0.5)` (X2c), `verified_no_change` (the reviewer
/// confirmed the goal was already met; nothing landed), or `failed(<reasons>)`
/// when its newest candidate failed the filters and nothing landed. `None`
/// when the goal never reached the filter.
pub fn summary_basis_text(meta: &Value) -> Option<String> {
    if let Some(label) = meta
        .get(ACCEPTANCE_LANDING_METADATA_KEY)
        .and_then(|v| v.get("basis"))
        .and_then(|v| v.as_str())
    {
        return Some(label.to_string());
    }
    if meta
        .get(VERIFIED_NO_CHANGE_METADATA_KEY)
        .is_some_and(|record| record.is_object())
    {
        return Some(VERIFIED_NO_CHANGE_BASIS.to_string());
    }
    let newest = candidates_from_log(meta)
        .into_iter()
        .rev()
        .find_map(|c| c.acceptance)?;
    if newest.tier() != LandingTier::Fail {
        return None;
    }
    let mut reasons = newest.reasons.join("; ");
    if reasons.chars().count() > SUMMARY_REASONS_CAP {
        reasons = reasons
            .chars()
            .take(SUMMARY_REASONS_CAP)
            .collect::<String>()
            + "…";
    }
    Some(format!("failed({reasons})"))
}

// ── the `acceptance` receipt ────────────────────────────────────────────────

/// Candidates judged each way in this process (one count per distinct
/// `(goal, tip)`).
#[derive(Debug, Default)]
pub struct AcceptanceTally {
    pass: AtomicU64,
    unverified: AtomicU64,
    fail: AtomicU64,
    seen: Mutex<BTreeSet<String>>,
}

impl AcceptanceTally {
    /// Count `tier` for `(goal, tip)` once; later calls for the same pair
    /// replace nothing (the first judgement stands).
    pub fn record(&self, goal: &str, tip: &str, tier: LandingTier) {
        let fresh = self
            .seen
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(format!("{goal}@{tip}"));
        if !fresh {
            return;
        }
        let counter = match tier {
            LandingTier::Pass => &self.pass,
            LandingTier::Unverified => &self.unverified,
            LandingTier::Fail => &self.fail,
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }

    /// `receipt acceptance mode=<filters|legacy> pass=<n> unverified=<n> fail=<n>`.
    pub fn line(&self, mode: AcceptanceMode) -> String {
        format!(
            "receipt acceptance mode={} pass={} unverified={} fail={}",
            mode.label(),
            self.pass.load(Ordering::Relaxed),
            self.unverified.load(Ordering::Relaxed),
            self.fail.load(Ordering::Relaxed)
        )
    }
}

static TALLY: LazyLock<AcceptanceTally> = LazyLock::new(AcceptanceTally::default);

/// Count one judged candidate in the process-wide tally.
pub fn record_judged(goal: &str, tip: &str, tier: LandingTier) {
    TALLY.record(goal, tip, tier);
}

/// The run's `acceptance` receipt line. Lane N: it ends with
/// `best_of=<N> attempts=<K> selector=<rule|none>`
/// ([`super::best_of_attempts::receipt_suffix`]); a parser that predates the
/// suffix reads the line's first four fields exactly as before
/// (`permagent_eval::harness_log` takes the suffix as optional).
pub fn receipt_line() -> String {
    format!(
        "{} {}",
        TALLY.line(acceptance_mode()),
        super::best_of_attempts::receipt_suffix()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::platform_extensions::acceptance_filter::{
        AcceptanceFilter, AcceptanceInput, BaselineEvidence, ReproducerEvidence,
    };

    fn input() -> AcceptanceInput {
        AcceptanceInput {
            diff: "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1 +1 @@\n-a\n+b\n".into(),
            changed_paths: vec!["src/a.rs".into()],
            applies: Some(true),
            builds: Some(true),
            after_failing: Some(vec![]),
            baseline: BaselineEvidence::Ok {
                failing_ids: vec!["t::old".into()],
            },
            reproducer: ReproducerEvidence::Validated {
                passes_after: true,
                detail: "differs".into(),
            },
            transcript_commands: Some(vec!["git status".into()]),
            ..AcceptanceInput::default()
        }
    }

    /// No-change verification is on in a product run unless switched off, and
    /// off under benchmark protocol or benchmark submission whatever the
    /// switch says: a benchmark no-op stays a failed submission.
    #[test]
    fn no_change_verification_is_product_only() {
        assert!(no_change_verification_for(false, false, None));
        assert!(no_change_verification_for(false, false, Some("1")));
        assert!(no_change_verification_for(false, false, Some("on")));
        for off in ["0", "false", " OFF ", "off"] {
            assert!(
                !no_change_verification_for(false, false, Some(off)),
                "{off}"
            );
        }
        for (protocol, submission) in [(true, false), (false, true), (true, true)] {
            for explicit in [None, Some("1"), Some("true")] {
                assert!(
                    !no_change_verification_for(protocol, submission, explicit),
                    "benchmark: protocol={protocol} submission={submission} {explicit:?}"
                );
            }
        }
    }

    /// The end-of-run basis names a verified no-change completion; a landing
    /// basis still wins when both are on the card.
    #[test]
    fn summary_basis_names_a_verified_no_change_completion() {
        let verified = json!({VERIFIED_NO_CHANGE_METADATA_KEY: {"reviewer": "x/y"}});
        assert_eq!(
            summary_basis_text(&verified).as_deref(),
            Some(VERIFIED_NO_CHANGE_BASIS)
        );
        let landed = json!({
            ACCEPTANCE_LANDING_METADATA_KEY: {"basis": "filter_pass"},
            VERIFIED_NO_CHANGE_METADATA_KEY: {"reviewer": "x/y"},
        });
        assert_eq!(summary_basis_text(&landed).as_deref(), Some("filter_pass"));
        assert_eq!(
            summary_basis_text(&json!({VERIFIED_NO_CHANGE_METADATA_KEY: null})),
            None
        );
    }

    /// H2 (2026-11-06): the history-read rule is advisory in the product,
    /// fatal under benchmark protocol (either fence) or an explicit `fail`.
    #[test]
    fn h2_history_rule_is_advisory_in_the_product_and_fatal_under_benchmark_protocol() {
        // Product default: advisory.
        assert_eq!(
            history_read_mode_for(false, false, None),
            HistoryReadMode::Advisory
        );
        assert_eq!(
            history_read_mode_for(false, false, Some("advisory")),
            HistoryReadMode::Advisory
        );
        assert_eq!(
            history_read_mode_for(false, false, Some("anything")),
            HistoryReadMode::Advisory
        );
        // Benchmark env: fatal, and an explicit `advisory` never weakens it.
        assert_eq!(
            history_read_mode_for(true, false, None),
            HistoryReadMode::Fail
        );
        assert_eq!(
            history_read_mode_for(false, true, None),
            HistoryReadMode::Fail
        );
        assert_eq!(
            history_read_mode_for(true, true, Some("advisory")),
            HistoryReadMode::Fail
        );
        // Explicit override: fatal outside benchmark protocol too.
        assert_eq!(
            history_read_mode_for(false, false, Some(" FAIL ")),
            HistoryReadMode::Fail
        );

        // The GetLadle case: a branch listing in the owner's repo is recorded
        // and shown but does not fail the candidate; under the fence it does.
        let mut listed = input();
        listed.transcript_commands = Some(vec!["git branch -a".into()]);
        let fact = |mode| {
            let v = AcceptanceFilter::new(AcceptanceConfig {
                history_reads: mode,
                ..AcceptanceConfig::default()
            })
            .evaluate(&listed);
            let f = v
                .facts
                .iter()
                .find(|f| f.filter == "no_history_reads")
                .cloned()
                .unwrap();
            (v.outcome, f)
        };
        let (outcome, f) = fact(history_read_mode_for(false, false, None));
        assert!(
            !matches!(outcome, AcceptanceOutcome::Fail(_)),
            "{outcome:?}"
        );
        assert_ne!(f.status, FactStatus::Fail);
        assert!(f.reason.contains("advisory"), "{}", f.reason);
        let (outcome, f) = fact(history_read_mode_for(true, false, None));
        assert!(matches!(outcome, AcceptanceOutcome::Fail(_)), "{outcome:?}");
        assert_eq!(f.status, FactStatus::Fail);
    }

    #[test]
    fn x4_mode_defaults_to_filters_and_only_legacy_selects_the_old_ladder() {
        assert_eq!(AcceptanceMode::from_text(None), AcceptanceMode::Filters);
        assert_eq!(
            AcceptanceMode::from_text(Some("filters")),
            AcceptanceMode::Filters
        );
        assert_eq!(
            AcceptanceMode::from_text(Some(" Legacy ")),
            AcceptanceMode::Legacy
        );
        assert_eq!(
            AcceptanceMode::from_text(Some("anything else")),
            AcceptanceMode::Filters
        );
    }

    #[test]
    fn x4_the_acceptance_record_round_trips_with_facts_score_and_basis() {
        let mut bad = input();
        bad.after_failing = Some(vec!["t::new".into()]);
        bad.reproducer = ReproducerEvidence::Validated {
            passes_after: false,
            detail: "unchanged".into(),
        };
        let verdict = AcceptanceFilter::default().evaluate(&bad);
        let mut record = CandidateAcceptance::from_verdict(&verdict);
        record.score = Some(0.5);
        record.findings = vec!["a finding".into()];
        record.basis = Some("unverified_reviewed(0.5)".into());
        let value = record.to_value();
        assert_eq!(value["outcome"], "fail");
        assert_eq!(value["score"], 0.5);
        // X2c: the newly failing test is recorded Unverified (a penalty).
        assert!(value["facts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["filter"] == "no_newly_failing_tests" && f["status"] == "unverified"));
        assert_eq!(value["penalties"], json!(["no_newly_failing_tests"]));
        assert_eq!(CandidateAcceptance::from_value(&value), Some(record));
        assert_eq!(CandidateAcceptance::from_value(&json!({})), None);
    }

    #[test]
    fn x4_a_failing_candidates_brief_carries_the_exact_facts() {
        let mut bad = input();
        bad.after_failing = Some(vec!["t::new".into()]);
        bad.transcript_commands = Some(vec!["git log --all -p".into()]);
        // X2c: the newly failing test is only a penalty, so the exact failing
        // fact is the history read; under the fatal rule both are named.
        let fatal = AcceptanceFilter::new(permagent_eval::acceptance::AcceptanceConfig {
            newly_failing_is_fatal: true,
            ..Default::default()
        });
        let mut record = CandidateAcceptance::from_verdict(&fatal.evaluate(&bad));
        record.findings = vec!["the loop is off by one".into()];
        let brief = failing_facts_brief(&record).join("\n");
        assert!(brief.contains("ACCEPTANCE_FILTER_FAIL"), "{brief}");
        assert!(brief.contains("t::new"), "{brief}");
        assert!(brief.contains("git log --all -p"), "{brief}");
        assert!(
            brief.contains("information only, not a gate"),
            "findings are information: {brief}"
        );
    }

    #[test]
    fn x4_candidates_come_from_the_log_and_feed_the_landing_rule() {
        let pass = CandidateAcceptance {
            outcome: Some(LandingTier::Pass),
            ..Default::default()
        };
        let unverified = CandidateAcceptance {
            outcome: Some(LandingTier::Unverified),
            score: Some(1.0),
            ..Default::default()
        };
        let meta = json!({
            "candidate_log": [
                {"attempt": 1, "session": "s1", "tip": "aaa", "standing": "verified_pass",
                 "acceptance": unverified.to_value()},
                {"attempt": 2, "session": "s2", "tip": "bbb", "standing": "checkpoint_with_diff",
                 "acceptance": pass.to_value()},
                {"attempt": 3, "session": "s3"},
            ]
        });
        let found = candidates_from_log(&meta);
        assert_eq!(found.len(), 2, "an entry without a tip is not a candidate");
        let landing = landing_candidates(&found);
        assert_eq!(
            acceptance_landing_decision(&landing, true),
            LandingDecision::Land {
                index: 1,
                basis: LandingBasis::FilterPass
            }
        );
    }

    #[test]
    fn x4_changed_paths_and_shell_commands_are_read_from_the_records() {
        let diff = "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@\n+x\n\
                    diff --git a/tests/t.py b/tests/t.py\ndeleted file mode 100644\n";
        assert_eq!(
            changed_paths_from_diff(diff),
            vec!["src/a.rs", "tests/t.py"]
        );
        assert_eq!(shell_commands_from_rows(&[]), None);
        let rows = vec![(
            "assistant".to_string(),
            json!([
                {"type": "toolRequest", "id": "1",
                 "toolCall": {"value": {"name": "developer__shell",
                                        "arguments": {"command": "git log --all"}}}},
                {"type": "toolRequest", "id": "2",
                 "toolCall": {"value": {"name": "text_editor", "arguments": {}}}},
            ]),
        )];
        assert_eq!(
            shell_commands_from_rows(&rows),
            Some(vec!["git log --all".to_string()])
        );
    }

    #[test]
    fn x4_summary_names_the_basis_per_goal() {
        assert_eq!(summary_basis_text(&json!({})), None);
        let landed = json!({ACCEPTANCE_LANDING_METADATA_KEY: {"basis": "filter_pass"}});
        assert_eq!(summary_basis_text(&landed).as_deref(), Some("filter_pass"));
        let failed = CandidateAcceptance {
            outcome: Some(LandingTier::Fail),
            reasons: vec!["no_newly_failing_tests: t::new".into()],
            ..Default::default()
        };
        let meta = json!({"candidate_log": [
            {"attempt": 1, "tip": "aaa", "acceptance": failed.to_value()}
        ]});
        assert_eq!(
            summary_basis_text(&meta).as_deref(),
            Some("failed(no_newly_failing_tests: t::new)")
        );
    }

    #[test]
    fn x4_the_receipt_counts_each_judged_candidate_once() {
        let tally = AcceptanceTally::default();
        tally.record("g1", "aaa", LandingTier::Pass);
        tally.record("g1", "aaa", LandingTier::Pass);
        tally.record("g1", "bbb", LandingTier::Unverified);
        tally.record("g2", "ccc", LandingTier::Fail);
        assert_eq!(
            tally.line(AcceptanceMode::Filters),
            "receipt acceptance mode=filters pass=1 unverified=1 fail=1"
        );
        assert_eq!(
            AcceptanceTally::default().line(AcceptanceMode::Legacy),
            "receipt acceptance mode=legacy pass=0 unverified=0 fail=0"
        );
        let parsed = permagent_eval::harness_log::scan(&tally.line(AcceptanceMode::Filters));
        assert_eq!(
            parsed.acceptance.map(|a| (a.pass, a.unverified, a.fail)),
            Some((1, 1, 1))
        );
    }

    /// X4c: the replay's `filters_plus_review_score` policy and the harness's
    /// landing rule are one function. The same candidate set, filtered by the
    /// replay's facts, lands the same candidate either way, and a reviewer's
    /// request for changes never costs a `Pass` its landing.
    #[test]
    fn x4_the_harness_landing_rule_equals_the_replay_policy() {
        use permagent_eval::replay::{
            filters, replay_task, Candidate, CandidateEvidence, Decision, Policy, PolicyOpts,
            ReviewEvidence, ReviewOutcome, TaskEvidence,
        };
        let evidence = |attempt: u32,
                        reproducer: Option<bool>,
                        newly_failing: Option<bool>,
                        review: ReviewOutcome| CandidateEvidence {
            applies: Some(true),
            verify_passed: Some(true),
            newly_failing_tests: newly_failing,
            reproducer_passes: reproducer,
            test_weakening: Some(false),
            history_read: Some(false),
            review: Some(ReviewEvidence {
                outcome: Some(review),
                score: None,
                rounds: 1,
                refusal: None,
            }),
            attempt,
            ..CandidateEvidence::default()
        };
        let candidate = |sha: &str, e: CandidateEvidence| Candidate {
            sha: sha.to_string(),
            source: sha.to_string(),
            session: None,
            resolved: None,
            evidence: e,
        };
        let sets: Vec<(Vec<Candidate>, Option<&str>)> = vec![
            (
                vec![
                    // unverified (no reproducer), approved
                    candidate("a", evidence(3, None, Some(false), ReviewOutcome::Approved)),
                    // a clean pass the reviewer asked changes on
                    candidate(
                        "b",
                        evidence(1, Some(true), Some(false), ReviewOutcome::RequestChanges),
                    ),
                    // penalised (X2c: an old test newly fails), approved
                    candidate(
                        "c",
                        evidence(4, Some(true), Some(true), ReviewOutcome::Approved),
                    ),
                ],
                Some("b"),
            ),
            (
                vec![
                    candidate(
                        "a",
                        evidence(1, None, Some(false), ReviewOutcome::Uncertain),
                    ),
                    candidate("d", evidence(2, None, Some(false), ReviewOutcome::Approved)),
                    candidate(
                        "e",
                        evidence(3, None, Some(false), ReviewOutcome::RequestChanges),
                    ),
                ],
                Some("d"),
            ),
            // X2c: a lone penalised candidate is not rejected; with no
            // escalation left it lands as the best effort.
            (
                vec![candidate(
                    "c",
                    evidence(1, Some(true), Some(true), ReviewOutcome::Approved),
                )],
                Some("c"),
            ),
            // A candidate that still fails a filter (it weakens tests) never
            // lands, penalty or not.
            (
                vec![candidate(
                    "w",
                    CandidateEvidence {
                        test_weakening: Some(true),
                        ..evidence(1, Some(true), Some(true), ReviewOutcome::Approved)
                    },
                )],
                None,
            ),
        ];
        for (candidates, expected) in sets {
            let task = TaskEvidence {
                tier: "t".into(),
                task_id: "x4".into(),
                run_dir: "r".into(),
                landed_nonempty: false,
                landed_resolved: None,
                candidates: candidates.clone(),
                notes: Vec::new(),
            };
            let replayed = replay_task(
                &task,
                Policy::FiltersPlusReviewScore,
                &PolicyOpts::default(),
            );
            let landing: Vec<LandingCandidate> = candidates
                .iter()
                .map(|c| LandingCandidate {
                    tier: match filters(&c.evidence) {
                        Decision::Accept => LandingTier::Pass,
                        Decision::Unverified(_) => LandingTier::Unverified,
                        Decision::Reject(_) => LandingTier::Fail,
                    },
                    score: c
                        .evidence
                        .review
                        .as_ref()
                        .and_then(|r| r.outcome.map(|o| o.soft_score())),
                    standing_rank: c.evidence.standing_rank,
                    attempt: c.evidence.attempt,
                    // X2c: a newly failing baseline test is a penalty, read
                    // off the same evidence the replay reads it from.
                    penalised: c.evidence.newly_failing_tests == Some(true),
                    verified_facts: permagent_eval::replay::filters_verdict(
                        &c.evidence,
                        permagent_eval::acceptance::HistoryReadMode::Fail,
                        false,
                    )
                    .facts
                    .iter()
                    .filter(|f| f.status == FactStatus::Pass)
                    .count() as u8,
                    diff_lines: c.evidence.diff_lines,
                })
                .collect();
            let harness = match acceptance_landing_decision(&landing, false) {
                LandingDecision::Land { index, .. } => Some(candidates[index].sha.as_str()),
                _ => None,
            };
            assert_eq!(harness, expected);
            assert_eq!(replayed.landed.as_ref().map(|l| l.0.as_str()), harness);
        }
        // Under the fatal rule the same lone candidate is rejected, in the
        // replay as in the harness (Fail tier never lands).
        let lone = Candidate {
            sha: "c".into(),
            source: "c".into(),
            session: None,
            resolved: None,
            evidence: evidence(1, Some(true), Some(true), ReviewOutcome::Approved),
        };
        let task = TaskEvidence {
            tier: "t".into(),
            task_id: "x2c".into(),
            run_dir: "r".into(),
            landed_nonempty: false,
            landed_resolved: None,
            candidates: vec![lone],
            notes: Vec::new(),
        };
        let fatal = PolicyOpts {
            newly_failing_is_fatal: true,
            ..PolicyOpts::default()
        };
        assert!(replay_task(&task, Policy::FiltersPlusReviewScore, &fatal)
            .landed
            .is_none());
        // A reviewer's low score never keeps a Pass from landing.
        assert_eq!(
            acceptance_landing_decision(
                &[LandingCandidate {
                    tier: LandingTier::Pass,
                    score: Some(0.0),
                    standing_rank: 0,
                    attempt: 1,
                    penalised: false,
                    verified_facts: 0,
                    diff_lines: None
                }],
                true
            ),
            LandingDecision::Land {
                index: 0,
                basis: LandingBasis::FilterPass
            }
        );
    }

    #[test]
    fn x4_reviewer_score_is_the_last_verdict_round() {
        assert_eq!(
            reviewer_score_from_labels(["request_changes", "approved"]),
            Some(1.0)
        );
        assert_eq!(
            reviewer_score_from_labels(["uncertain", "errored"]),
            Some(0.5)
        );
        assert_eq!(reviewer_score_from_labels(["errored"]), None);
        assert_eq!(reviewer_score_from_labels(Vec::<&str>::new()), None);
    }

    #[test]
    fn a_withheld_candidates_reason_says_it_is_unverified_and_why_it_did_not_land() {
        let mut record = CandidateAcceptance {
            outcome: Some(LandingTier::Unverified),
            reasons: vec!["validated_reproducer: the environment errored".into()],
            findings: vec!["no reviewer could be reached: the spend gate refused".into()],
            ..CandidateAcceptance::default()
        };
        let not_reviewed = withheld_reason(&record, WithholdReason::NotReviewed);
        assert!(
            not_reviewed.starts_with(UNVERIFIED_UNREVIEWED_PREFIX),
            "{not_reviewed}"
        );
        assert!(not_reviewed.contains("validated_reproducer: the environment errored"));
        assert!(not_reviewed.contains("the spend gate refused"));
        assert!(not_reviewed.contains("nothing was landed"));

        record.score = Some(0.0);
        record.findings.clear();
        let below = withheld_reason(&record, WithholdReason::ReviewedBelowBar);
        assert!(below.starts_with(UNVERIFIED_LOW_SCORE_PREFIX), "{below}");
        assert!(
            below.contains("verdict was REQUEST_CHANGES (score 0)"),
            "{below}"
        );
        assert!(below.contains("withheld; review required"), "{below}");
        assert!(below.contains("kept on its goal branch"), "{below}");

        record.score = Some(REVIEW_SCORE_UNCERTAIN);
        let uncertain = withheld_reason(&record, WithholdReason::ReviewedBelowBar);
        assert!(
            uncertain.contains("verdict was UNCERTAIN (score 0.5), not a confident approval"),
            "{uncertain}"
        );
    }

    /// X2c (django-11815): a candidate whose only mark is a newly failing
    /// baseline test is Unverified with a recorded penalty, scores 0 in the
    /// landing rule, and its escalated brief says why.
    #[test]
    fn x2c_a_penalised_candidate_carries_its_penalty_to_the_landing_rule_and_brief() {
        let mut broke_old_test = input();
        broke_old_test.after_failing = Some(vec!["t::old_behaviour".into()]);
        let verdict = AcceptanceFilter::default().evaluate(&broke_old_test);
        let mut record = CandidateAcceptance::from_verdict(&verdict);
        assert_eq!(record.tier(), LandingTier::Unverified);
        assert_eq!(record.penalties, vec!["no_newly_failing_tests".to_string()]);
        assert!(record.penalised());
        // Round-trips; an older entry without the key reads as no penalty.
        let value = record.to_value();
        assert_eq!(
            CandidateAcceptance::from_value(&value)
                .unwrap()
                .penalties
                .len(),
            1
        );
        let mut legacy = value.clone();
        legacy.as_object_mut().unwrap().remove("penalties");
        assert!(!CandidateAcceptance::from_value(&legacy)
            .unwrap()
            .penalised());
        // The reviewer approved it, yet the rule scores it 0: it escalates,
        // and lands as `unverified_penalised(1)` when nothing is left.
        record.score = Some(1.0);
        let log = |a: &CandidateAcceptance, attempt: u64| {
            json!({"attempt": attempt, "tip": format!("t{attempt}"),
                   "standing": "verified_pass", "acceptance": a.to_value()})
        };
        let found = candidates_from_log(&json!({"candidate_log": [log(&record, 1)]}));
        let landing = landing_candidates(&found);
        assert!(landing[0].penalised);
        assert_eq!(
            acceptance_landing_decision(&landing, true),
            LandingDecision::Escalate { index: 0 }
        );
        assert_eq!(
            acceptance_landing_decision(&landing, false),
            LandingDecision::Land {
                index: 0,
                basis: LandingBasis::UnverifiedPenalised(1.0)
            }
        );
        assert_eq!(
            best_effort_basis(&record).label(),
            "unverified_penalised(1)"
        );
        // An un-penalised unverified candidate beats it whatever the scores.
        let clean = CandidateAcceptance {
            outcome: Some(LandingTier::Unverified),
            score: Some(0.5),
            ..Default::default()
        };
        let found =
            candidates_from_log(&json!({"candidate_log": [log(&record, 1), log(&clean, 2)]}));
        assert_eq!(
            acceptance_landing_decision(&landing_candidates(&found), true),
            LandingDecision::Land {
                index: 1,
                basis: LandingBasis::UnverifiedReviewed(0.5)
            }
        );
        assert_eq!(best_effort_basis(&clean).label(), "unverified_best_effort");
        // The escalated brief names the penalty.
        let brief = escalation_brief(&record).join("\n");
        assert!(
            brief.contains("[ACCEPTANCE_PENALTY] a baseline test newly fails: t::old_behaviour"),
            "{brief}"
        );
        assert!(!brief.contains("(score penalty)."), "{brief}");
        assert!(penalty_lines(&clean).is_empty());
        // The end-of-run summary prints the recorded basis.
        let landed = json!({ACCEPTANCE_LANDING_METADATA_KEY: {"basis": "unverified_penalised(1)"}});
        assert_eq!(
            summary_basis_text(&landed).as_deref(),
            Some("unverified_penalised(1)")
        );
    }
}
