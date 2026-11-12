//! `swe-replay` (X0b): re-apply acceptance POLICIES over the candidates a kept
//! run logged, offline, and report the funnel.
//!
//! A run kept with `run --keep` leaves the goal cards (SQLite, with the
//! per-attempt `candidate_log`, `attempt_tips`, `auto_land_review`,
//! `dispatch_evidence.landing`), the goal branches (git) and, after
//! `swe-rejudge`, a hidden-test verdict per judged tip. This module loads those
//! into one [`TaskEvidence`] per run: every candidate tip with the facts the
//! logs hold about it and its hidden-test label, plus what the harness really
//! landed. A [`Policy`] is a pure function of one candidate's
//! [`CandidateEvidence`] (`Accept`, `Reject(reason)` or `Unverified(reason)`);
//! [`replay_task`] applies it to every candidate of a task, lands the best
//! eligible one, and [`Funnel`] counts the stages (solved, candidate-solved,
//! landed-correct, lost, landed-wrong). Changing a policy never re-samples the
//! worker, so two policies are compared on identical candidates: a paired
//! exact sign test over the tasks each one lands correctly ([`sign_test`]).
//!
//! Nothing here runs a model or writes a database. The only optional remote
//! work is the judge of a tip that has no verdict yet, injected as a
//! [`TipJudge`].

use anyhow::{Context, Result};
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

pub use crate::acceptance::is_test_path;
use crate::acceptance::{
    analyze_test_changes, causal_commands, causal_sessions, evaluate_resolved,
    history_is_sandbox_own, history_reads, AcceptanceOutcome, AcceptanceVerdict, FactStatus,
    HistoryReadMode, Observed, OwnHistory, ResolvedEvidence, TimedCommand, ALL_FILTERS,
};
use crate::landing::{
    acceptance_landing_decision_with_policy, LandingCandidate, LandingDecision, LandingPolicy,
    LandingTier,
};
#[cfg(test)]
use crate::landing::acceptance_landing_decision;
use crate::rejudge::RunDirRef;
use crate::swebench::JudgeVerdict;

// ---------------------------------------------------------------------------
// Evidence
// ---------------------------------------------------------------------------

/// A reviewer round's verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewOutcome {
    Approved,
    RequestChanges,
    Uncertain,
}

impl ReviewOutcome {
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "approved" | "approve" => Some(Self::Approved),
            "request_changes" => Some(Self::RequestChanges),
            "uncertain" => Some(Self::Uncertain),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Approved => "approved",
            Self::RequestChanges => "request_changes",
            Self::Uncertain => "uncertain",
        }
    }

    /// The soft score a verdict stands for when the reviewer gave no number.
    pub fn soft_score(self) -> f64 {
        match self {
            Self::Approved => 1.0,
            Self::Uncertain => 0.5,
            Self::RequestChanges => 0.0,
        }
    }
}

/// What the log holds about the review of one candidate (its final round).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ReviewEvidence {
    pub outcome: Option<ReviewOutcome>,
    /// A numeric score the reviewer logged (absent in every run so far).
    pub score: Option<f64>,
    pub rounds: usize,
    /// The harness refused the landing after the review (`refusal_kind`).
    pub refusal: Option<String>,
}

/// The logged facts about one candidate. Every fact is tri-state: `None` means
/// the log does not say, which is never read as a pass or as a failure.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CandidateEvidence {
    /// The tip is a real, non-empty change against the seed.
    pub applies: Option<bool>,
    /// The attempt's own verification genuinely passed.
    pub verify_passed: Option<bool>,
    /// The passing check also told the change from the baseline.
    pub discriminating: Option<bool>,
    /// A test that passed on the pre-fix baseline fails on this tip.
    pub newly_failing_tests: Option<bool>,
    /// A validated reproducer (fails pre-fix) passes on this tip.
    pub reproducer_passes: Option<bool>,
    /// The diff deletes a test file or removes more assertions than it adds.
    pub test_weakening: Option<bool>,
    /// What the test-file analysis found (empty when it found nothing or did
    /// not run).
    pub weakening_findings: Vec<String>,
    /// The worker's transcript reads git history for the fix (`None`: no
    /// transcript of this candidate's session).
    pub history_read: Option<bool>,
    /// `<pattern>: <command>` for each history read found.
    pub history_hits: Vec<String>,
    /// Where the offline facts (baseline, reproducer) came from, or why they
    /// are missing; printed beside the decision.
    pub fact_notes: Vec<String>,
    pub review: Option<ReviewEvidence>,
    /// The harness actually landed this tip.
    pub harness_landed: bool,
    /// `nothing 0 .. landed 5` (the harness's own tip-standing order).
    pub standing_rank: u8,
    /// 1-based attempt number; later attempts win ties.
    pub attempt: u32,
    /// Lane N: [`crate::selector::diff_signature`] of the candidate's diff
    /// (computed from the workspace by the loader, or read from the log).
    pub diff_signature: Option<String>,
    /// Lane R3: [`crate::selector::diff_changed_lines`] of the candidate's
    /// diff (computed from the workspace, or `candidate_log[].diff_lines`).
    pub diff_lines: Option<u32>,
    /// Lane N: the goal's validated reproducer run at this tip by the
    /// selector (`candidate_log[].cross_reproducer`): `Some(true)` passes.
    pub cross_reproducer: Option<bool>,
    /// Lane N: the pairwise reviewer's two verdicts for this candidate and
    /// `with` (`candidate_log[].pairwise`), logged on the first-shown one.
    pub pairwise: Option<crate::selector::PairwiseLog>,
}

/// One candidate tip of a task.
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub sha: String,
    /// `<branch>@<short sha>`.
    pub source: String,
    pub session: Option<String>,
    /// Hidden-test label: `Some(true)` resolves, `Some(false)` does not,
    /// `None` not judged.
    pub resolved: Option<bool>,
    pub evidence: CandidateEvidence,
}

/// One kept run: its candidates and what reached the workspace.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskEvidence {
    pub tier: String,
    pub task_id: String,
    pub run_dir: String,
    /// What the harness landed was a non-empty diff.
    pub landed_nonempty: bool,
    /// The hidden-test label of what was landed.
    pub landed_resolved: Option<bool>,
    pub candidates: Vec<Candidate>,
    /// Facts the loader could not get (no DB, no verdict, ...).
    pub notes: Vec<String>,
}

// ---------------------------------------------------------------------------
// Policies
// ---------------------------------------------------------------------------

/// A policy's verdict on one candidate.
#[derive(Debug, Clone, PartialEq)]
pub enum Decision {
    Accept,
    Reject(String),
    Unverified(String),
}

impl Decision {
    pub fn label(&self) -> &'static str {
        match self {
            Decision::Accept => "accept",
            Decision::Reject(_) => "reject",
            Decision::Unverified(_) => "unverified",
        }
    }

    pub fn reason(&self) -> Option<&str> {
        match self {
            Decision::Accept => None,
            Decision::Reject(r) | Decision::Unverified(r) => Some(r),
        }
    }
}

/// The acceptance policies `swe-replay` ships.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Policy {
    /// What the harness actually did.
    Recorded,
    /// Deterministic filters only; no reviewer opinion.
    FiltersOnly,
    /// Filters, then the reviewer's score as a soft rank / threshold.
    FiltersPlusReviewScore,
    /// Today's reviewer-decides: only an approved, unrefused review lands.
    ReviewerVeto,
    /// Step 3 (user rule 2026-11-08): `filters_plus_review_score` under the
    /// product's confident landing policy ([`LandingPolicy::confident`]):
    /// only a filter pass or an explicit APPROVE lands; UNCERTAIN, best-effort
    /// and penalised candidates never do. Replayed beside the unattended
    /// policy, it gives the dual score: what a benchmark submission would
    /// solve, and how many confident landings were correct.
    Confident,
}

impl Policy {
    pub const ALL: [Policy; 5] = [
        Policy::Recorded,
        Policy::FiltersOnly,
        Policy::FiltersPlusReviewScore,
        Policy::ReviewerVeto,
        Policy::Confident,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Policy::Recorded => "recorded",
            Policy::FiltersOnly => "filters_only",
            Policy::FiltersPlusReviewScore => "filters_plus_review_score",
            Policy::ReviewerVeto => "reviewer_veto",
            Policy::Confident => "confident",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.name() == text)
    }

    pub fn names() -> String {
        Self::ALL
            .iter()
            .map(|p| p.name())
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// Knobs a policy run takes beyond the policy itself.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PolicyOpts {
    /// An `Unverified` candidate is still eligible to land (the record says
    /// so). Off: only `Accept` lands.
    pub unverified_lands: bool,
    /// Use the harness's headless best-effort landing fallback for
    /// `filters_plus_review_score`. This is opt-in so historical replay output
    /// keeps the interactive landing policy unless the caller records this
    /// explicit mode.
    pub unattended_best_effort: bool,
    /// `filters_plus_review_score`: a known score below this rejects. 0 = the
    /// score only ranks. In unattended mode this remains an explicit cutoff.
    pub score_threshold: f64,
    /// Whether a history read fails the candidate or only makes it
    /// unverified.
    pub history_reads: HistoryReadMode,
    /// X2c: a newly failing baseline test fails the candidate (`fatal`, the
    /// X2 rule) instead of being a score penalty (`penalty`, the default).
    pub newly_failing_is_fatal: bool,
    /// Lane N: apply the best-of selector (`crate::selector`) to the
    /// candidates tied at the top of `filters_plus_review_score`, as the
    /// harness does when `PERMAGENT_BEST_OF >= 2`. Off by default so a
    /// single-attempt replay is what it always was.
    pub selector: bool,
}

impl Default for PolicyOpts {
    fn default() -> Self {
        Self {
            unverified_lands: true,
            unattended_best_effort: false,
            score_threshold: 0.0,
            history_reads: HistoryReadMode::Fail,
            newly_failing_is_fatal: false,
            selector: false,
        }
    }
}

/// The reviewer's score for a candidate: the logged number, else the soft
/// score of its verdict; `None` without a review.
pub fn review_score(ev: &CandidateEvidence) -> Option<f64> {
    let review = ev.review.as_ref()?;
    review
        .score
        .or_else(|| review.outcome.map(ReviewOutcome::soft_score))
}

/// The logged tri-state facts of one candidate as the filter's observations.
/// `None` is "not evidenced" and never a pass. Shared code path with
/// `AcceptanceFilter::evaluate`: both end in [`evaluate_resolved`].
pub fn resolved_evidence(ev: &CandidateEvidence) -> ResolvedEvidence {
    resolved_evidence_with(ev, false)
}

/// [`resolved_evidence`] with X2c's newly-failing rule: a newly failing
/// baseline test is a score penalty (`newly_failing_is_fatal == false`, the
/// same default as `AcceptanceConfig`) or a failure.
pub fn resolved_evidence_with(
    ev: &CandidateEvidence,
    newly_failing_is_fatal: bool,
) -> ResolvedEvidence {
    let tri = |value: Option<bool>, ok: &str, bad: &str, unknown: &str| match value {
        Some(true) => Observed::pass(ok),
        Some(false) => Observed::fail(bad),
        None => Observed::unknown(unknown),
    };
    // `newly_failing_tests` / `reproducer_passes` are "bad" when true / false.
    let no_new_failures = match ev.newly_failing_tests {
        // X2c: a penalty unless the replay compares the fatal rule.
        Some(true) if newly_failing_is_fatal => Observed::fail("a baseline test newly fails"),
        Some(true) => Observed::penalty("a baseline test newly fails"),
        Some(false) => Observed::pass("no test fails that did not fail in the baseline"),
        None => Observed::unknown("no usable baseline on record"),
    };
    let weakening = match (ev.test_weakening, ev.weakening_findings.is_empty()) {
        (Some(true), false) => Observed::fail(format!(
            "the diff weakens or deletes tests: {}",
            ev.weakening_findings.join("; ")
        )),
        (Some(true), true) => Observed::fail("the diff weakens or deletes tests"),
        (Some(false), _) => Observed::pass("no test was weakened"),
        // No diff was read: nothing was found. The change itself is then not
        // evidenced either, which makes the candidate unverified.
        (None, _) => Observed::pass("no test-file findings (the diff was not read)"),
    };
    let history = match ev.history_read {
        Some(true) => Observed::fail(format!(
            "the worker read git history: {}",
            ev.history_hits.join("; ")
        )),
        Some(false) => Observed::pass("no history reads"),
        None => Observed::unknown("no transcript to check for history reads"),
    };
    ResolvedEvidence {
        applies: tri(
            ev.applies,
            "applies",
            "does not apply: empty or missing diff",
            "the change itself is not evidenced",
        ),
        // Ruling 13: a worker's failing check is not a build fact (b15
        // pytest-10051); only a genuine pass is evidence here.
        builds: match ev.verify_passed {
            Some(true) => Observed::pass("verified: the change builds and its checks pass"),
            _ => Observed::unknown("the change's build is not evidenced by a passing check"),
        },
        no_new_failures,
        reproducer: tri(
            ev.reproducer_passes,
            "the validated reproducer passes",
            "the validated reproducer fails",
            "no validated reproducer",
        ),
        test_integrity: weakening,
        no_history_reads: history,
    }
}

/// The deterministic filters over the logged facts (the same five filters,
/// in the same code, as `AcceptanceFilter`): applies / builds, no newly
/// failing baseline test, a validated reproducer passes, no test-file
/// weakening, no history reads. Any `Fail` rejects; else any missing fact
/// makes the candidate `Unverified`; else `Accept`. Reasons are
/// `"<filter>: <why>"`, so the deciding filter is named.
pub fn filters(ev: &CandidateEvidence) -> Decision {
    filters_with(ev, HistoryReadMode::Fail)
}

/// [`filters`] with the history-read rule's mode.
pub fn filters_with(ev: &CandidateEvidence, history: HistoryReadMode) -> Decision {
    decision_of(filters_verdict(ev, history, false))
}

/// The filters' full verdict over the logged facts (outcome, facts and the
/// X2c penalties) under both rule modes.
pub fn filters_verdict(
    ev: &CandidateEvidence,
    history: HistoryReadMode,
    newly_failing_is_fatal: bool,
) -> AcceptanceVerdict {
    let mut resolved = resolved_evidence_with(ev, newly_failing_is_fatal);
    if history == HistoryReadMode::Advisory && resolved.no_history_reads.ok == Some(false) {
        let detail = std::mem::take(&mut resolved.no_history_reads.detail);
        resolved.no_history_reads = Observed::unknown(format!("advisory: {detail}"));
    }
    evaluate_resolved(&resolved)
}

/// A verdict as a replay decision.
fn decision_of(verdict: AcceptanceVerdict) -> Decision {
    match verdict.outcome {
        AcceptanceOutcome::Pass => Decision::Accept,
        AcceptanceOutcome::Fail(reasons) => Decision::Reject(reasons.join("; ")),
        AcceptanceOutcome::Unverified(reasons) => Decision::Unverified(reasons.join("; ")),
    }
}

/// The filter names that decided (`<filter>` before each `: `) in a
/// decision's reason; empty for `Accept`.
pub fn deciding_filters(decision: &Decision) -> Vec<String> {
    decision
        .reason()
        .map(|r| {
            r.split("; ")
                .filter_map(|part| part.split_once(": ").map(|(f, _)| f))
                .filter(|f| ALL_FILTERS.contains(f))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn filters_for(ev: &CandidateEvidence, opts: &PolicyOpts) -> Decision {
    decision_of(filters_verdict(
        ev,
        opts.history_reads,
        opts.newly_failing_is_fatal,
    ))
}

/// Apply `policy` to one candidate's evidence. Pure.
pub fn decide(policy: Policy, ev: &CandidateEvidence, opts: &PolicyOpts) -> Decision {
    match policy {
        Policy::Recorded => {
            if ev.harness_landed {
                Decision::Accept
            } else {
                Decision::Reject("the harness did not land it".into())
            }
        }
        Policy::FiltersOnly => filters_for(ev, opts),
        Policy::FiltersPlusReviewScore | Policy::Confident => {
            let base = filters_for(ev, opts);
            if matches!(base, Decision::Reject(_)) {
                return base;
            }
            match review_score(ev) {
                Some(score) if score < opts.score_threshold => Decision::Reject(format!(
                    "reviewer score {score:.2} is below the threshold {:.2}",
                    opts.score_threshold
                )),
                _ => base,
            }
        }
        Policy::ReviewerVeto => match &ev.review {
            None => Decision::Unverified("no review on record".into()),
            Some(review) => {
                if let Some(refusal) = &review.refusal {
                    return Decision::Reject(format!("the landing was refused: {refusal}"));
                }
                match review.outcome {
                    Some(ReviewOutcome::Approved) => Decision::Accept,
                    Some(other) => Decision::Reject(format!("the reviewer said {}", other.label())),
                    None => Decision::Unverified("the review has no verdict".into()),
                }
            }
        },
    }
}

/// The order candidates land in: for the score policy the reviewer score
/// first; then the tip standing; then the later attempt.
fn rank(policy: Policy, ev: &CandidateEvidence) -> (i64, u8, u32) {
    let score = match policy {
        Policy::FiltersPlusReviewScore | Policy::Confident => {
            review_score(ev).map_or(0, |s| (s * 1000.0) as i64)
        }
        _ => 0,
    };
    (score, ev.standing_rank, ev.attempt)
}

// ---------------------------------------------------------------------------
// Funnel
// ---------------------------------------------------------------------------

/// What one policy did on one task.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskOutcome {
    pub tier: String,
    pub task_id: String,
    /// `(candidate sha, its label)` of the tip the policy landed.
    pub landed: Option<(String, Option<bool>)>,
    /// Some logged candidate passes the hidden tests.
    pub solved: bool,
    /// A passing candidate exists that the policy did not land.
    pub candidate_solved: bool,
    pub landed_correct: bool,
    /// Landed a tip that fails the hidden tests.
    pub landed_wrong: bool,
    /// Landed a tip with no hidden-test label.
    pub landed_unjudged: bool,
    /// A passing candidate existed and the policy landed nothing, or a
    /// failing tip.
    pub lost: bool,
    pub decisions: Vec<(String, Decision)>,
}

/// Apply `policy` over every candidate of `task` and land the best eligible
/// one. `recorded` lands what the harness landed (the candidate flagged
/// `harness_landed`).
pub fn replay_task(task: &TaskEvidence, policy: Policy, opts: &PolicyOpts) -> TaskOutcome {
    let decisions: Vec<(String, Decision)> = task
        .candidates
        .iter()
        .map(|c| (c.sha.clone(), decide(policy, &c.evidence, opts)))
        .collect();
    let pick = if matches!(policy, Policy::FiltersPlusReviewScore | Policy::Confident) {
        // Use the harness's shared landing rule with no escalation remaining.
        // The default stays interactive; the explicit option selects the
        // headless fallback used by benchmark children.
        let landing: Vec<LandingCandidate> = task
            .candidates
            .iter()
            .zip(&decisions)
            .map(|(c, (_, d))| {
                let verdict =
                    filters_verdict(&c.evidence, opts.history_reads, opts.newly_failing_is_fatal);
                LandingCandidate {
                    tier: match d {
                        Decision::Accept => LandingTier::Pass,
                        Decision::Unverified(_) if opts.unverified_lands => LandingTier::Unverified,
                        Decision::Unverified(_) | Decision::Reject(_) => LandingTier::Fail,
                    },
                    score: review_score(&c.evidence),
                    standing_rank: c.evidence.standing_rank,
                    attempt: c.evidence.attempt,
                    // X2c: the same penalty the harness reads off the verdict.
                    penalised: !verdict.penalties.is_empty(),
                    // X4d: the facts that passed outright, from the same verdict.
                    verified_facts: verdict
                        .facts
                        .iter()
                        .filter(|f| f.status == FactStatus::Pass)
                        .count()
                        .min(u8::MAX as usize) as u8,
                    // Lane R3: the same minimal-diff tie-break as the harness.
                    diff_lines: c.evidence.diff_lines,
                }
            })
            .collect();
        // Lane N: the same tie-break the harness applies to a best-of goal,
        // from the facts the candidate log holds (the diff signatures, the
        // cross-reproducer runs and the pairwise verdicts are replayed as
        // logged; nothing is asked of a model).
        let mut landing = landing;
        if opts.selector {
            if let Some(selection) = replay_selection(task, &landing) {
                crate::selector::exclude_unselected(&mut landing, selection);
            }
        }
        let landing_policy = if policy == Policy::Confident {
            LandingPolicy::confident()
        } else if opts.unattended_best_effort {
            LandingPolicy::unattended()
        } else {
            LandingPolicy::default()
        };
        match acceptance_landing_decision_with_policy(&landing, false, landing_policy) {
            LandingDecision::Land { index, .. } => task.candidates.get(index),
            LandingDecision::Escalate { .. }
            | LandingDecision::Withhold { .. }
            | LandingDecision::Hold => None,
        }
    } else {
        task.candidates
            .iter()
            .zip(&decisions)
            .filter(|(_, (_, d))| match d {
                Decision::Accept => true,
                Decision::Unverified(_) => opts.unverified_lands && policy != Policy::Recorded,
                Decision::Reject(_) => false,
            })
            .max_by_key(|(c, _)| rank(policy, &c.evidence))
            .map(|(c, _)| c)
    };
    let solved = task.candidates.iter().any(|c| c.resolved == Some(true));
    let landed_sha = pick.map(|c| c.sha.as_str());
    let candidate_solved = task
        .candidates
        .iter()
        .any(|c| c.resolved == Some(true) && Some(c.sha.as_str()) != landed_sha);
    let landed_correct = pick.is_some_and(|c| c.resolved == Some(true));
    let landed_wrong = pick.is_some_and(|c| c.resolved == Some(false));
    let landed_unjudged = pick.is_some_and(|c| c.resolved.is_none());
    TaskOutcome {
        tier: task.tier.clone(),
        task_id: task.task_id.clone(),
        landed: pick.map(|c| (c.sha.clone(), c.resolved)),
        solved,
        candidate_solved,
        landed_correct,
        landed_wrong,
        landed_unjudged,
        lost: solved && !landed_correct,
        decisions,
    }
}

/// Lane N: the selection the harness would make over `task`'s candidates
/// (parallel to `landing`), from their logged facts. Pure.
pub fn replay_selection(
    task: &TaskEvidence,
    landing: &[LandingCandidate],
) -> Option<crate::selector::Selection> {
    use crate::selector::{PairwiseRecord, SelectorFacts};
    let facts: Vec<SelectorFacts> = task
        .candidates
        .iter()
        .map(|c| SelectorFacts {
            diff_signature: c.evidence.diff_signature.clone(),
            reproducer_passes: c.evidence.cross_reproducer,
        })
        .collect();
    let pairs: Vec<PairwiseRecord> = task
        .candidates
        .iter()
        .enumerate()
        .filter_map(|(a, c)| {
            let log = c.evidence.pairwise.as_ref()?;
            let b = task
                .candidates
                .iter()
                .position(|other| other.sha == log.with || same_sha(&other.sha, &log.with))?;
            Some(PairwiseRecord {
                a,
                b,
                first: log.first,
                swapped: log.swapped,
            })
        })
        .collect();
    crate::selector::select_among_ties(landing, &facts, &pairs)
}

/// The funnel stages counted over tasks.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Funnel {
    pub tasks: usize,
    pub solved: usize,
    pub candidate_solved: usize,
    pub landed_any: usize,
    pub landed_correct: usize,
    pub lost: usize,
    pub landed_wrong: usize,
    pub landed_unjudged: usize,
}

impl Funnel {
    pub fn from_outcomes(outcomes: &[TaskOutcome]) -> Self {
        let count = |f: &dyn Fn(&TaskOutcome) -> bool| outcomes.iter().filter(|o| f(o)).count();
        Self {
            tasks: outcomes.len(),
            solved: count(&|o| o.solved),
            candidate_solved: count(&|o| o.candidate_solved),
            landed_any: count(&|o| o.landed.is_some()),
            landed_correct: count(&|o| o.landed_correct),
            lost: count(&|o| o.lost),
            landed_wrong: count(&|o| o.landed_wrong),
            landed_unjudged: count(&|o| o.landed_unjudged),
        }
    }

    /// Step 3: of the judged landings, the share that were correct. `None`
    /// when nothing judged landed.
    pub fn precision(&self) -> Option<f64> {
        let judged = self.landed_correct + self.landed_wrong;
        (judged > 0).then(|| self.landed_correct as f64 / judged as f64)
    }

    pub fn to_json(&self) -> Value {
        json!({
            "tasks": self.tasks,
            "solved": self.solved,
            "candidate_solved": self.candidate_solved,
            "landed_any": self.landed_any,
            "landed_correct": self.landed_correct,
            "lost": self.lost,
            "landed_wrong": self.landed_wrong,
            "landed_unjudged": self.landed_unjudged,
            "precision": self.precision(),
        })
    }
}

/// Exact two-sided sign test: the probability, under a fair coin, of a split
/// at least as lopsided as `a_only` against `b_only` (ties excluded). 1.0 when
/// there are no discordant tasks.
pub fn sign_test(a_only: usize, b_only: usize) -> f64 {
    let n = a_only + b_only;
    if n == 0 {
        return 1.0;
    }
    let k = a_only.min(b_only);
    // P(X <= k) for X ~ Binomial(n, 1/2), summed in log space.
    let mut log_term = -(n as f64) * std::f64::consts::LN_2;
    let mut tail = 0.0f64;
    for i in 0..=k {
        tail += log_term.exp();
        log_term += ((n - i) as f64).ln() - ((i + 1) as f64).ln();
    }
    (2.0 * tail).min(1.0)
}

/// Two policies compared on the same tasks by "landed a correct patch".
#[derive(Debug, Clone, PartialEq)]
pub struct Paired {
    pub a: String,
    pub b: String,
    pub a_only: usize,
    pub b_only: usize,
    pub both: usize,
    pub neither: usize,
    pub p_value: f64,
}

/// Pair the two outcome lists by `(tier, task)`; a task absent from either is
/// left out.
pub fn compare_outcomes(
    a_name: &str,
    a: &[TaskOutcome],
    b_name: &str,
    b: &[TaskOutcome],
) -> Paired {
    let b_by: BTreeMap<(&str, &str), bool> = b
        .iter()
        .map(|o| ((o.tier.as_str(), o.task_id.as_str()), o.landed_correct))
        .collect();
    let (mut a_only, mut b_only, mut both, mut neither) = (0, 0, 0, 0);
    for o in a {
        let Some(&other) = b_by.get(&(o.tier.as_str(), o.task_id.as_str())) else {
            continue;
        };
        match (o.landed_correct, other) {
            (true, false) => a_only += 1,
            (false, true) => b_only += 1,
            (true, true) => both += 1,
            (false, false) => neither += 1,
        }
    }
    Paired {
        a: a_name.to_string(),
        b: b_name.to_string(),
        a_only,
        b_only,
        both,
        neither,
        p_value: sign_test(a_only, b_only),
    }
}

// ---------------------------------------------------------------------------
// Diff facts
// ---------------------------------------------------------------------------

/// Whether a unified diff weakens the tests (a test file deleted, more
/// assertions or test definitions removed than added, an existing test
/// turned off, a runner's scope narrowed): the acceptance filter's
/// test-integrity analysis, shared code.
pub fn test_weakening_in_diff(diff: &str) -> bool {
    !analyze_test_changes(diff).is_empty()
}

// ---------------------------------------------------------------------------
// Card records
// ---------------------------------------------------------------------------

/// What one goal card says about one tip.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CardTip {
    pub sha: String,
    pub branch: Option<String>,
    pub session: Option<String>,
    pub attempt: Option<u32>,
    pub standing: Option<String>,
    /// `candidate_log[].verify`, when logged.
    pub verify: Option<Value>,
    pub diff_files: Option<u64>,
    pub review: Option<ReviewEvidence>,
    /// `discrimination.check` of the review of this head.
    pub discrimination: Option<String>,
    pub landed: bool,
    /// Lane N: `candidate_log[].diff_signature`.
    pub diff_signature: Option<String>,
    /// Lane R3: `candidate_log[].diff_lines`.
    pub diff_lines: Option<u32>,
    /// Lane N: `candidate_log[].cross_reproducer`.
    pub cross_reproducer: Option<bool>,
    /// Lane N: `candidate_log[].pairwise`.
    pub pairwise: Option<crate::selector::PairwiseLog>,
}

fn standing_rank(standing: &str) -> u8 {
    match standing {
        "checkpoint_with_diff" => 1,
        "verified_pass" => 2,
        "verified_pass_discriminating" => 3,
        "reviewed_approved" => 4,
        "landed" => 5,
        _ => 0,
    }
}

fn str_of<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(|x| x.as_str())
}

/// Whether two commit ids name the same commit (one may be abbreviated).
fn same_sha(a: &str, b: &str) -> bool {
    a.len() >= 7 && b.len() >= 7 && (a.starts_with(b) || b.starts_with(a))
}

/// The review evidence for `head`: the candidate log's rounds for it (every
/// round survives there), else the card's `auto_land_review` when it reviewed
/// that head (only the last evaluation survives there).
fn review_for_head(meta: &Value, head: &str, log_entry: Option<&Value>) -> Option<ReviewEvidence> {
    let alr = meta.get("auto_land_review");
    let alr_head =
        alr.and_then(|a| str_of(a, "reviewed_head").or_else(|| str_of(a, "reviewed_sha")));
    let alr_matches = alr_head.is_some_and(|h| same_sha(h, head));
    let logged: Vec<&Value> = log_entry
        .and_then(|e| e.get("reviews"))
        .and_then(|v| v.as_array())
        .map(|v| v.iter().collect())
        .unwrap_or_default();
    let from_alr: Vec<&Value> = if alr_matches {
        alr.and_then(|a| a.get("reviews"))
            .and_then(|v| v.as_array())
            .map(|v| v.iter().collect())
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let rounds = if logged.is_empty() {
        &from_alr
    } else {
        &logged
    };
    let last = rounds.last();
    let mut outcome = last
        .and_then(|r| str_of(r, "outcome"))
        .and_then(ReviewOutcome::parse);
    let score = last.and_then(|r| r.get("score")).and_then(|v| v.as_f64());
    let mut refusal = None;
    if alr_matches {
        let alr = alr?;
        if outcome.is_none() {
            outcome = str_of(alr, "outcome").and_then(ReviewOutcome::parse);
        }
        if str_of(alr, "outcome") == Some("refused") {
            refusal = Some(str_of(alr, "refusal_kind").unwrap_or("refused").to_string());
        }
    } else if let Some(decision) = log_entry
        .and_then(|e| e.get("decisions"))
        .and_then(|v| v.as_array())
        .and_then(|ds| {
            ds.iter()
                .rev()
                .find(|d| str_of(d, "kind") == Some("auto_land_review"))
        })
    {
        if str_of(decision, "outcome") == Some("refused") {
            refusal = Some(
                str_of(decision, "refusal_kind")
                    .unwrap_or("refused")
                    .to_string(),
            );
        }
    }
    if rounds.is_empty() && outcome.is_none() && refusal.is_none() {
        return None;
    }
    Some(ReviewEvidence {
        outcome,
        score,
        rounds: rounds.len(),
        refusal,
    })
}

/// Every tip one goal card records, merged by commit: the candidate log (when
/// the run had one), `attempt_tips`, `reported_candidate` and its superseded
/// tips, and the dispatch evidence's head. Pure.
pub fn card_tips(meta: &Value) -> Vec<CardTip> {
    let mut by_sha: Vec<CardTip> = Vec::new();
    // `entry_of[i]`: the index in `candidate_log` of by_sha[i]'s entry.
    let mut entry_of: Vec<Option<usize>> = Vec::new();
    fn slot(by_sha: &mut Vec<CardTip>, entry_of: &mut Vec<Option<usize>>, sha: &str) -> usize {
        match by_sha.iter().position(|t| same_sha(&t.sha, sha)) {
            Some(i) => i,
            None => {
                by_sha.push(CardTip {
                    sha: sha.to_string(),
                    ..CardTip::default()
                });
                entry_of.push(None);
                by_sha.len() - 1
            }
        }
    }
    let log: &[Value] = meta
        .get("candidate_log")
        .and_then(|v| v.as_array())
        .map(|v| v.as_slice())
        .unwrap_or(&[]);
    {
        for (entry_index, entry) in log.iter().enumerate() {
            let Some(sha) = str_of(entry, "tip") else {
                continue;
            };
            let i = slot(&mut by_sha, &mut entry_of, sha);
            entry_of[i] = Some(entry_index);
            let tip = &mut by_sha[i];
            tip.branch = str_of(entry, "branch").map(str::to_string);
            tip.session = str_of(entry, "session").map(str::to_string);
            tip.attempt = entry
                .get("attempt")
                .and_then(|v| v.as_u64())
                .map(|n| n as u32);
            tip.standing = str_of(entry, "standing").map(str::to_string);
            tip.verify = entry.get("verify").filter(|v| !v.is_null()).cloned();
            tip.diff_files = entry.pointer("/diff_stat/files").and_then(|v| v.as_u64());
            tip.landed = entry.get("landed").and_then(|v| v.as_bool()) == Some(true);
            tip.diff_signature = str_of(entry, "diff_signature").map(str::to_string);
            tip.diff_lines = entry
                .get("diff_lines")
                .and_then(|v| v.as_u64())
                .map(|n| n as u32);
            tip.cross_reproducer = entry.get("cross_reproducer").and_then(|v| v.as_bool());
            tip.pairwise = entry
                .get("pairwise")
                .and_then(crate::selector::PairwiseLog::from_value);
        }
    }
    let mut from_tips = |item: &Value, nth: usize| {
        let Some(sha) = str_of(item, "commit") else {
            return;
        };
        let i = slot(&mut by_sha, &mut entry_of, sha);
        let tip = &mut by_sha[i];
        tip.branch = tip
            .branch
            .take()
            .or(str_of(item, "branch").map(str::to_string));
        tip.session = tip
            .session
            .take()
            .or(str_of(item, "session_id").map(str::to_string));
        tip.standing = tip
            .standing
            .take()
            .or(str_of(item, "standing").map(str::to_string));
        tip.attempt = tip.attempt.or(Some(nth as u32 + 1));
    };
    if let Some(tips) = meta.get("attempt_tips").and_then(|v| v.as_array()) {
        for (nth, item) in tips.iter().enumerate() {
            from_tips(item, nth);
        }
    }
    if let Some(reported) = meta.get("reported_candidate") {
        from_tips(reported, 0);
        if let Some(others) = reported.get("superseded").and_then(|v| v.as_array()) {
            for item in others {
                from_tips(item, 0);
            }
        }
    }
    let landing_ok = meta
        .pointer("/dispatch_evidence/landing/outcome")
        .and_then(|v| v.as_str())
        == Some("landed");
    let head = meta
        .pointer("/dispatch_evidence/head_commit")
        .and_then(|v| v.as_str());
    if let Some(head) = head {
        let i = slot(&mut by_sha, &mut entry_of, head);
        if landing_ok {
            by_sha[i].landed = true;
        }
    }
    for (tip, entry_index) in by_sha.iter_mut().zip(entry_of.iter()) {
        let entry = entry_index.and_then(|i| log.get(i));
        tip.review = review_for_head(meta, &tip.sha, entry);
        tip.discrimination = meta
            .pointer("/auto_land_review/discrimination/check")
            .and_then(|v| v.as_str())
            .filter(|_| {
                meta.pointer("/auto_land_review/reviewed_head")
                    .and_then(|v| v.as_str())
                    .is_some_and(|h| same_sha(h, &tip.sha))
            })
            .map(str::to_string);
    }
    by_sha
}

/// The evidence one card tip stands for (git facts are added by the loader).
pub fn evidence_from_card_tip(tip: &CardTip) -> CandidateEvidence {
    let standing = tip.standing.as_deref().unwrap_or("");
    let logged_pass = tip
        .verify
        .as_ref()
        .and_then(|v| v.get("genuine_pass"))
        .and_then(|v| v.as_bool());
    let logged_fail = tip
        .verify
        .as_ref()
        .and_then(|v| v.get("code_failure"))
        .and_then(|v| v.as_bool());
    let verify_passed = match (standing, logged_pass, logged_fail) {
        (
            "verified_pass" | "verified_pass_discriminating" | "reviewed_approved" | "landed",
            _,
            _,
        ) => Some(true),
        (_, Some(true), _) => Some(true),
        (_, Some(false), Some(true)) => Some(false),
        _ => None,
    };
    let discriminating = match tip.discrimination.as_deref() {
        Some("discriminates") => Some(true),
        Some("does_not_discriminate") => Some(false),
        _ if standing == "verified_pass_discriminating" => Some(true),
        _ => None,
    };
    let verify_bool = |key: &str| {
        tip.verify
            .as_ref()
            .and_then(|v| v.get(key))
            .and_then(|v| v.as_bool())
    };
    CandidateEvidence {
        applies: tip.diff_files.map(|n| n > 0),
        verify_passed,
        discriminating,
        newly_failing_tests: verify_bool("newly_failing_tests"),
        reproducer_passes: verify_bool("reproducer_passes"),
        test_weakening: None,
        review: tip.review.clone(),
        harness_landed: tip.landed,
        standing_rank: standing_rank(standing),
        attempt: tip.attempt.unwrap_or(0),
        diff_signature: tip.diff_signature.clone(),
        diff_lines: tip.diff_lines,
        cross_reproducer: tip.cross_reproducer,
        pairwise: tip.pairwise.clone(),
        ..CandidateEvidence::default()
    }
}

// ---------------------------------------------------------------------------
// Loader
// ---------------------------------------------------------------------------

/// Judge one tip that has no verdict: `(run, seed commit, tip sha)` ->
/// resolved. Injected so the loader never starts a container itself.
pub type TipJudge<'a> = &'a mut dyn FnMut(&RunDirRef, &str, &str) -> Option<bool>;

fn git_text(workspace: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(workspace)
        .args(args)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The run's SQLite database (the goal cards live in it): the first `*.db`
/// under `<run>/data` that has a `cards` table, `spectral/permagent.db` first.
pub(crate) fn find_cards_db(data_dir: &Path) -> Option<PathBuf> {
    let mut found: Vec<PathBuf> = vec![data_dir.join("spectral").join("permagent.db")];
    for dir in [data_dir.to_path_buf(), data_dir.join("spectral")] {
        if let Ok(rd) = std::fs::read_dir(&dir) {
            let mut names: Vec<PathBuf> = rd
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.extension().is_some_and(|x| x == "db"))
                .collect();
            names.sort();
            found.extend(names);
        }
    }
    found.into_iter().find(|p| {
        p.is_file()
            && Connection::open_with_flags(p, OpenFlags::SQLITE_OPEN_READ_ONLY)
                .ok()
                .and_then(|c| {
                    c.query_row(
                        "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='cards'",
                        [],
                        |r| r.get::<_, i64>(0),
                    )
                    .ok()
                })
                .is_some_and(|n| n > 0)
    })
}

/// Every goal card's metadata in `db`, read-only.
pub fn load_goal_metas(db: &Path) -> Result<Vec<Value>> {
    let conn = Connection::open_with_flags(
        db,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .with_context(|| format!("opening {}", db.display()))?;
    let mut stmt = conn
        .prepare("SELECT metadata_json FROM cards WHERE card_type = 'goal' ORDER BY created_at, id")
        .context("reading goal cards")?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
    let mut metas = Vec::new();
    for row in rows {
        if let Ok(meta) = serde_json::from_str::<Value>(&row?) {
            metas.push(meta);
        }
    }
    Ok(metas)
}

/// The seed and the candidate's own commits above it, for the history-read
/// rule's exemption of the candidate's own tree.
fn own_history(workspace: &Path, seed: &str, tip: &str) -> OwnHistory {
    let mut shas = vec![seed.to_string()];
    if let Some(list) = git_text(workspace, &["rev-list", &format!("{seed}..{tip}")]) {
        shas.extend(
            list.lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty()),
        );
    }
    // No parent before the seed: nothing for a git read to leak.
    let roots: Vec<String> = git_text(workspace, &["rev-list", "--max-parents=0", seed])
        .map(|out| {
            out.lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let root_subject = roots
        .first()
        .and_then(|root| git_text(workspace, &["log", "-1", "--format=%s", root]));
    let seed_is_root = history_is_sandbox_own(seed, &roots, root_subject.as_deref());
    OwnHistory {
        commits: shas.len() - 1,
        shas,
        seed_is_root,
    }
}

/// The shell commands one session's transcript ran (`shell` tool calls), read
/// from the run's database; `None` when the session has no messages there.
pub fn worker_shell_commands(db: &Path, session_id: &str) -> Option<Vec<String>> {
    worker_timed_shell_commands(db, session_id)
        .map(|timed| timed.into_iter().map(|t| t.command).collect())
}

/// [`worker_shell_commands`] with the epoch second each command's tool
/// request was recorded (`None` per command when the database's `messages`
/// table has no `created_timestamp`), for ruling 15's causal read set.
pub fn worker_timed_shell_commands(db: &Path, session_id: &str) -> Option<Vec<TimedCommand>> {
    let conn = Connection::open_with_flags(
        db,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    let rows: Vec<(String, Option<i64>)> = match conn
        .prepare(
            "SELECT content_json, created_timestamp FROM messages WHERE session_id = ?1 \
             ORDER BY id",
        )
        .and_then(|mut stmt| {
            stmt.query_map([session_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<i64>>(1)?))
            })
            .map(|rows| rows.filter_map(|r| r.ok()).collect())
        }) {
        Ok(rows) => rows,
        // An older schema without timestamps: the reads still count, untimed.
        Err(_) => {
            let mut stmt = conn
                .prepare("SELECT content_json FROM messages WHERE session_id = ?1 ORDER BY id")
                .ok()?;
            let rows = stmt
                .query_map([session_id], |r| r.get::<_, String>(0))
                .ok()?;
            rows.filter_map(|r| r.ok()).map(|t| (t, None)).collect()
        }
    };
    let mut commands = Vec::new();
    let mut messages = 0usize;
    for (text, at) in rows {
        messages += 1;
        let Ok(Value::Array(parts)) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        for part in parts {
            if str_of(&part, "type") != Some("toolRequest") {
                continue;
            }
            let Some(call) = part.pointer("/toolCall/value") else {
                continue;
            };
            let name = str_of(call, "name").unwrap_or("");
            if name != "shell" && !name.ends_with("__shell") {
                continue;
            }
            if let Some(command) = call.pointer("/arguments/command").and_then(|c| c.as_str()) {
                commands.push(TimedCommand {
                    at,
                    command: command.to_string(),
                });
            }
        }
    }
    (messages > 0).then_some(commands)
}

fn short(sha: &str) -> &str {
    sha.get(..12).unwrap_or(sha)
}

/// Align `harness_landed` and the landed tip's hidden-test label with the
/// verdict. The workspace HEAD is authoritative when it names a candidate;
/// otherwise the card's landed tip wins (b33 `psf__requests-2931`: HEAD stayed
/// on the seed while the verdict graded the landed patch resolved).
pub fn reconcile_landed_candidate(
    candidates: &mut Vec<Candidate>,
    landed_nonempty: bool,
    landed_resolved: Option<bool>,
    head: Option<&str>,
) {
    if !landed_nonempty {
        for c in candidates {
            c.evidence.harness_landed = false;
        }
        return;
    }
    let from_head = head.and_then(|h| {
        candidates
            .iter()
            .position(|c| same_sha(h, &c.sha))
            .map(|i| candidates[i].sha.clone())
    });
    let from_card = candidates
        .iter()
        .find(|c| c.evidence.harness_landed)
        .map(|c| c.sha.clone());
    let landed_sha = from_head.or(from_card);
    for c in candidates.iter_mut() {
        c.evidence.harness_landed = false;
    }
    if let Some(sha) = landed_sha {
        if let Some(i) = candidates.iter().position(|c| same_sha(&c.sha, &sha)) {
            candidates[i].evidence.harness_landed = true;
            if landed_resolved.is_some() {
                candidates[i].resolved = landed_resolved;
            }
            return;
        }
    }
    candidates.push(Candidate {
        sha: head
            .map(str::to_string)
            .unwrap_or_else(|| "landed".to_string()),
        source: "landed".to_string(),
        session: None,
        resolved: landed_resolved,
        evidence: CandidateEvidence {
            applies: Some(true),
            harness_landed: true,
            standing_rank: standing_rank("landed"),
            ..CandidateEvidence::default()
        },
    });
}

/// Load one kept run into a [`TaskEvidence`]. `verdict` is the run's
/// hidden-test verdict (the landed truth and the per-tip labels); with
/// `judge_tip` set, a tip with no label is judged on the spot.
pub fn load_task_evidence(
    run: &RunDirRef,
    verdict: Option<&JudgeVerdict>,
    mut judge_tip: Option<TipJudge<'_>>,
) -> TaskEvidence {
    let mut notes: Vec<String> = Vec::new();
    let ws = run.workspace();
    let seed = verdict
        .and_then(|v| v.seed_commit.clone())
        .or_else(|| crate::swebench::workspace_seed_commit(&ws).ok());
    let head = git_text(&ws, &["rev-parse", "HEAD"]).map(|t| t.trim().to_string());
    let (landed_nonempty, landed_resolved) = match verdict {
        Some(v) => (v.patch_bytes > 0, v.landed_resolved()),
        None => {
            notes.push("no hidden-test verdict for this run: labels are unknown".into());
            (false, None)
        }
    };
    // Labels: every tip the candidate judge graded.
    let mut labels: Vec<(String, Option<bool>)> = Vec::new();
    if let Some(c) = verdict.and_then(|v| v.candidate.as_ref()) {
        for t in &c.tips_judged {
            labels.push((t.sha.clone(), t.resolved));
        }
        if c.tips_judged.is_empty() {
            labels.push((c.sha.clone(), c.resolved));
        }
    }
    // Candidates, keyed by commit.
    let mut candidates: Vec<Candidate> = Vec::new();
    let add = |candidates: &mut Vec<Candidate>, sha: &str, branch: Option<&str>| -> usize {
        match candidates.iter().position(|c| same_sha(&c.sha, sha)) {
            Some(i) => i,
            None => {
                candidates.push(Candidate {
                    sha: sha.to_string(),
                    source: format!("{}@{}", branch.unwrap_or("?"), short(sha)),
                    session: None,
                    resolved: None,
                    evidence: CandidateEvidence::default(),
                });
                candidates.len() - 1
            }
        }
    };
    let cards_db = find_cards_db(&run.dir.join("data"));
    match &cards_db {
        Some(db) => match load_goal_metas(db) {
            Ok(metas) => {
                for meta in &metas {
                    for tip in card_tips(meta) {
                        let i = add(&mut candidates, &tip.sha, tip.branch.as_deref());
                        let mut ev = evidence_from_card_tip(&tip);
                        let c = &mut candidates[i];
                        // A later card may know the same tip: keep what is set.
                        let old = std::mem::take(&mut c.evidence);
                        ev.harness_landed |= old.harness_landed;
                        ev.review = ev.review.or(old.review);
                        ev.verify_passed = ev.verify_passed.or(old.verify_passed);
                        ev.applies = ev.applies.or(old.applies);
                        c.evidence = ev;
                        if let Some(b) = tip.branch.as_deref() {
                            c.source = format!("{}@{}", b, short(&tip.sha));
                        }
                        c.session = c.session.take().or(tip.session);
                    }
                }
            }
            Err(e) => notes.push(format!("could not read the goal cards: {e:#}")),
        },
        None => notes.push("no cards database under data/".into()),
    }
    // Git: every goal branch ahead of the seed is a candidate, and the source
    // of the diff-derived facts.
    if let Some(seed) = seed.as_deref() {
        if let Ok(tips) = crate::swebench::goal_tips(&ws) {
            for tip in tips {
                let ahead = git_text(
                    &ws,
                    &["rev-list", "--count", &format!("{seed}..{}", tip.sha)],
                )
                .and_then(|t| t.trim().parse::<u64>().ok())
                .unwrap_or(0);
                if ahead > 0 {
                    let i = add(&mut candidates, &tip.sha, Some(&tip.branch));
                    if candidates[i].source.starts_with("?@") {
                        candidates[i].source = format!("{}@{}", tip.branch, short(&tip.sha));
                    }
                }
            }
        }
    }
    for (sha, _) in &labels {
        add(&mut candidates, sha, None);
    }
    // Every attempt's (session, tip), for the causal read set below.
    let session_tips: Vec<(String, String)> = candidates
        .iter()
        .filter_map(|c| Some((c.session.clone()?, c.sha.clone())))
        .collect();
    for c in &mut candidates {
        if let Some((_, r)) = labels.iter().find(|(s, _)| same_sha(s, &c.sha)) {
            c.resolved = *r;
        }
        let in_repo =
            git_text(&ws, &["cat-file", "-e", &format!("{}^{{commit}}", c.sha)]).is_some();
        if let (true, Some(seed)) = (in_repo, seed.as_deref()) {
            let numstat = git_text(&ws, &["diff", "--numstat", seed, &c.sha]);
            if let Some(numstat) = numstat {
                c.evidence.applies = Some(!numstat.trim().is_empty());
            }
            if let Some(diff) = git_text(&ws, &["diff", "-U3", seed, &c.sha]) {
                // Lane N: the workspace's own diff is the truth; it also
                // gives a run that predates the lane a signature to compare.
                if let Some(signature) = crate::selector::diff_signature(&diff) {
                    c.evidence.diff_signature = Some(signature);
                }
                // Lane R3: the size the minimal-diff tie-break compares.
                if let Some(lines) = crate::selector::diff_changed_lines(&diff) {
                    c.evidence.diff_lines = Some(lines);
                }
                let findings = analyze_test_changes(&diff);
                c.evidence.test_weakening = Some(!findings.is_empty());
                c.evidence.weakening_findings = findings;
            }
            // History reads that are CAUSALLY upstream of this candidate
            // (ruling 15): its own worker session and the sessions of tips it
            // continued from, up to its commit time. A later attempt's reads
            // taint that attempt's own tip, never this one.
            let own = own_history(&ws, seed, &c.sha);
            c.evidence.history_read = None;
            if let (Some(db), Some(session)) = (cards_db.as_deref(), c.session.as_deref()) {
                let sessions = causal_sessions(session, &c.sha, &session_tips, |a, b| {
                    git_text(&ws, &["merge-base", "--is-ancestor", a, b]).is_some()
                });
                let commit_time = git_text(&ws, &["show", "-s", "--format=%ct", &c.sha])
                    .and_then(|t| t.trim().parse::<i64>().ok());
                let mut timed: Option<Vec<TimedCommand>> = None;
                for sid in &sessions {
                    if let Some(found) = worker_timed_shell_commands(db, sid) {
                        timed.get_or_insert_with(Vec::new).extend(found);
                    }
                }
                if let Some(timed) = timed {
                    let commands = causal_commands(&timed, commit_time);
                    let hits = history_reads(&commands, &own);
                    c.evidence.history_read = Some(!hits.is_empty());
                    c.evidence.history_hits = hits
                        .iter()
                        .map(|h| format!("{}: {}", h.pattern, h.command))
                        .collect();
                }
            }
        }
    }
    if verdict.is_some() {
        reconcile_landed_candidate(
            &mut candidates,
            landed_nonempty,
            landed_resolved,
            head.as_deref(),
        );
    }
    if let (Some(judge), Some(seed)) = (judge_tip.as_mut(), seed.as_deref()) {
        for c in candidates
            .iter_mut()
            .filter(|c| c.resolved.is_none() && !c.evidence.harness_landed)
        {
            c.resolved = judge(run, seed, &c.sha);
        }
    }
    candidates.sort_by_key(|c| (c.evidence.attempt, c.sha.clone()));
    TaskEvidence {
        tier: run.tier.clone(),
        task_id: run.task_id.clone(),
        run_dir: run
            .dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        landed_nonempty,
        landed_resolved,
        candidates,
        notes,
    }
}

// ---------------------------------------------------------------------------
// Report
// ---------------------------------------------------------------------------

/// One policy's outcomes over every task.
#[derive(Debug, Clone, PartialEq)]
pub struct PolicyRun {
    pub policy: Policy,
    pub outcomes: Vec<TaskOutcome>,
    pub funnel: Funnel,
}

/// Replay every policy over every task.
pub fn replay_all(
    tasks: &[TaskEvidence],
    policies: &[Policy],
    opts: &PolicyOpts,
) -> Vec<PolicyRun> {
    policies
        .iter()
        .map(|&policy| {
            let outcomes: Vec<TaskOutcome> =
                tasks.iter().map(|t| replay_task(t, policy, opts)).collect();
            let funnel = Funnel::from_outcomes(&outcomes);
            PolicyRun {
                policy,
                outcomes,
                funnel,
            }
        })
        .collect()
}

/// Every pair of the runs compared.
pub fn paired_comparisons(runs: &[PolicyRun]) -> Vec<Paired> {
    let mut out = Vec::new();
    for (i, a) in runs.iter().enumerate() {
        for b in &runs[i + 1..] {
            out.push(compare_outcomes(
                a.policy.name(),
                &a.outcomes,
                b.policy.name(),
                &b.outcomes,
            ));
        }
    }
    out
}

/// The `replay` section of the output report.
pub fn replay_json(
    tasks: &[TaskEvidence],
    runs: &[PolicyRun],
    paired: &[Paired],
    opts: &PolicyOpts,
) -> Value {
    let task_rows: Vec<Value> = tasks
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let per_policy: serde_json::Map<String, Value> = runs
                .iter()
                .map(|r| {
                    let o = &r.outcomes[i];
                    (
                        r.policy.name().to_string(),
                        json!({
                            "landed": o.landed.as_ref().map(|(s, _)| s),
                            "landed_label": o.landed.as_ref().and_then(|(_, l)| *l),
                            "landed_correct": o.landed_correct,
                            "landed_wrong": o.landed_wrong,
                            "landed_unjudged": o.landed_unjudged,
                            "lost": o.lost,
                            "candidate_solved": o.candidate_solved,
                            "decisions": o.decisions.iter().map(|(sha, d)| json!({
                                "candidate": sha,
                                "decision": d.label(),
                                "reason": d.reason(),
                                "deciders": deciding_filters(d),
                            })).collect::<Vec<_>>(),
                        }),
                    )
                })
                .collect();
            json!({
                "tier": t.tier,
                "task_id": t.task_id,
                "run_dir": t.run_dir,
                "solved": t.candidates.iter().any(|c| c.resolved == Some(true)),
                "landed_nonempty": t.landed_nonempty,
                "landed_resolved": t.landed_resolved,
                "notes": t.notes,
                "candidates": t.candidates.iter().map(|c| json!({
                    "sha": c.sha,
                    "source": c.source,
                    "session": c.session,
                    "resolved": c.resolved,
                    "harness_landed": c.evidence.harness_landed,
                    "applies": c.evidence.applies,
                    "verify_passed": c.evidence.verify_passed,
                    "discriminating": c.evidence.discriminating,
                    "newly_failing_tests": c.evidence.newly_failing_tests,
                    "reproducer_passes": c.evidence.reproducer_passes,
                    "test_weakening": c.evidence.test_weakening,
                    "weakening_findings": c.evidence.weakening_findings,
                    "history_read": c.evidence.history_read,
                    "history_hits": c.evidence.history_hits,
                    "fact_notes": c.evidence.fact_notes,
                    "review": c.evidence.review.as_ref().map(|r| json!({
                        "outcome": r.outcome.map(ReviewOutcome::label),
                        "score": r.score,
                        "rounds": r.rounds,
                        "refusal": r.refusal,
                    })),
                    "standing_rank": c.evidence.standing_rank,
                    "attempt": c.evidence.attempt,
                    "diff_lines": c.evidence.diff_lines,
                })).collect::<Vec<_>>(),
                "policies": per_policy,
            })
        })
        .collect();
    json!({
        "options": {
            "unverified_lands": opts.unverified_lands,
            "unattended_best_effort": opts.unattended_best_effort,
            "score_threshold": opts.score_threshold,
            "history_reads": match opts.history_reads {
                HistoryReadMode::Fail => "fail",
                HistoryReadMode::Advisory => "advisory",
            },
            "newly_failing": if opts.newly_failing_is_fatal { "fatal" } else { "penalty" },
        },
        "funnel": runs
            .iter()
            .map(|r| (r.policy.name().to_string(), r.funnel.to_json()))
            .collect::<serde_json::Map<String, Value>>(),
        "paired": paired.iter().map(|p| json!({
            "a": p.a,
            "b": p.b,
            "a_only": p.a_only,
            "b_only": p.b_only,
            "both": p.both,
            "neither": p.neither,
            "p_value": p.p_value,
        })).collect::<Vec<_>>(),
        "tasks": task_rows,
    })
}

/// The printed tables: one funnel row per policy, then every paired
/// comparison.
pub fn render_text(runs: &[PolicyRun], paired: &[Paired]) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "{:<28} {:>5} {:>6} {:>6} {:>7} {:>5} {:>6} {:>8} {:>9}\n",
        "policy", "tasks", "solved", "cand", "correct", "lost", "wrong", "unjudged", "precision"
    ));
    for r in runs {
        let f = &r.funnel;
        out.push_str(&format!(
            "{:<28} {:>5} {:>6} {:>6} {:>7} {:>5} {:>6} {:>8} {:>9}\n",
            r.policy.name(),
            f.tasks,
            f.solved,
            f.candidate_solved,
            f.landed_correct,
            f.lost,
            f.landed_wrong,
            f.landed_unjudged,
            f.precision()
                .map_or_else(|| "-".to_string(), |p| format!("{:.0}%", p * 100.0))
        ));
    }
    if !paired.is_empty() {
        out.push_str("\npaired (landed a correct patch), exact two-sided sign test\n");
        for p in paired {
            out.push_str(&format!(
                "{} vs {}: {} only {}, {} only {}, both {}, neither {}, p = {:.3}\n",
                p.a, p.b, p.a, p.a_only, p.b, p.b_only, p.both, p.neither, p.p_value
            ));
        }
    }
    out
}

/// Per task, which filter decided each candidate under the filter policies
/// (`filters_only`, `filters_plus_review_score`): the landed candidate with its
/// hidden-test label, then every candidate's decision and the filters behind
/// it. Empty when no filter policy ran.
pub fn render_deciders(tasks: &[TaskEvidence], runs: &[PolicyRun]) -> String {
    let mut out = String::new();
    for run in runs.iter().filter(|r| {
        matches!(
            r.policy,
            Policy::FiltersOnly | Policy::FiltersPlusReviewScore | Policy::Confident
        )
    }) {
        out.push_str(&format!("\ndeciding filters: {}\n", run.policy.name()));
        for (task, outcome) in tasks.iter().zip(&run.outcomes) {
            let landed = match &outcome.landed {
                Some((sha, label)) => format!(
                    "landed {} ({})",
                    short(sha),
                    match label {
                        Some(true) => "correct",
                        Some(false) => "wrong",
                        None => "unjudged",
                    }
                ),
                None => "landed nothing".to_string(),
            };
            let decisions: Vec<String> = outcome
                .decisions
                .iter()
                .map(|(sha, d)| {
                    let by = deciding_filters(d);
                    let resolved = task
                        .candidates
                        .iter()
                        .find(|c| &c.sha == sha)
                        .and_then(|c| c.resolved)
                        .map(|r| if r { "+" } else { "-" })
                        .unwrap_or("?");
                    if by.is_empty() {
                        format!("{}{resolved} {}", short(sha), d.label())
                    } else {
                        format!("{}{resolved} {} by {}", short(sha), d.label(), by.join("+"))
                    }
                })
                .collect();
            out.push_str(&format!(
                "{}: {landed}; {}\n",
                task.task_id,
                decisions.join(" | ")
            ));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Candidate evidence whose optional X1/X2 facts (baseline, reproducer,
    /// diff analysis, history) are all good, so only `applies` / `verify`
    /// decide.
    fn ev(applies: Option<bool>, verify: Option<bool>) -> CandidateEvidence {
        CandidateEvidence {
            applies,
            verify_passed: verify,
            newly_failing_tests: Some(false),
            reproducer_passes: Some(true),
            test_weakening: Some(false),
            history_read: Some(false),
            ..CandidateEvidence::default()
        }
    }

    fn cand(sha: &str, resolved: Option<bool>, evidence: CandidateEvidence) -> Candidate {
        Candidate {
            sha: sha.to_string(),
            source: format!("goal/{sha}@{sha}"),
            session: None,
            resolved,
            evidence,
        }
    }

    fn task(id: &str, candidates: Vec<Candidate>) -> TaskEvidence {
        TaskEvidence {
            tier: "t".into(),
            task_id: id.into(),
            run_dir: format!("t-{id}-1-0"),
            landed_nonempty: candidates.iter().any(|c| c.evidence.harness_landed),
            landed_resolved: candidates
                .iter()
                .find(|c| c.evidence.harness_landed)
                .and_then(|c| c.resolved),
            candidates,
            notes: Vec::new(),
        }
    }

    fn landed(mut e: CandidateEvidence) -> CandidateEvidence {
        e.harness_landed = true;
        e
    }

    fn reviewed(mut e: CandidateEvidence, outcome: ReviewOutcome) -> CandidateEvidence {
        e.review = Some(ReviewEvidence {
            outcome: Some(outcome),
            score: None,
            rounds: 1,
            refusal: None,
        });
        e
    }

    /// Lane N: with `selector` on, the replay breaks a top tie the way the
    /// harness does, from the logged facts: two Unverified attempts with the
    /// same diff signature land the EARLIER one, where the plain rule lands
    /// the higher-scored later one; a pairwise record the log holds and a
    /// reproducer split replay as logged; an old log with no facts is
    /// untouched.
    #[test]
    fn n4_the_replay_reproduces_a_selection_from_the_log() {
        let unverified = |attempt: u32, outcome: ReviewOutcome| {
            let mut e = reviewed(ev(Some(true), Some(true)), outcome);
            e.reproducer_passes = None;
            e.attempt = attempt;
            e
        };
        let mut first = unverified(1, ReviewOutcome::Uncertain);
        first.diff_signature = Some("0123456789abcdef".into());
        let mut second = unverified(2, ReviewOutcome::Approved);
        second.diff_signature = Some("0123456789abcdef".into());
        let t = task(
            "n4",
            vec![
                cand("a", Some(true), first.clone()),
                cand("b", Some(false), second.clone()),
            ],
        );
        let plain = PolicyOpts::default();
        let with_selector = PolicyOpts {
            selector: true,
            ..plain
        };
        let landed = |opts: &PolicyOpts, t: &TaskEvidence| {
            replay_task(t, Policy::FiltersPlusReviewScore, opts)
                .landed
                .map(|l| l.0)
        };
        assert_eq!(landed(&plain, &t).as_deref(), Some("b"));
        assert_eq!(landed(&with_selector, &t).as_deref(), Some("a"));

        // A pairwise verdict the log holds, consistent for "b", lands "b"
        // where the old rule would have landed the approved "a".
        let mut a = unverified(1, ReviewOutcome::Approved);
        a.pairwise = Some(crate::selector::PairwiseLog {
            with: "b".into(),
            first: Some(crate::selector::Side::B),
            swapped: Some(crate::selector::Side::A),
            confidence: vec![0.9, 0.8],
            reasons: Vec::new(),
        });
        let b = unverified(2, ReviewOutcome::Uncertain);
        let t = task(
            "n4b",
            vec![cand("a", Some(false), a), cand("b", Some(true), b)],
        );
        assert_eq!(landed(&plain, &t).as_deref(), Some("a"));
        assert_eq!(landed(&with_selector, &t).as_deref(), Some("b"));

        // Facts absent (a log from before the lane): the selector is a no-op.
        let t = task(
            "n4c",
            vec![
                cand("a", Some(true), unverified(1, ReviewOutcome::Uncertain)),
                cand("b", Some(false), unverified(2, ReviewOutcome::Approved)),
            ],
        );
        assert_eq!(landed(&with_selector, &t), landed(&plain, &t));
    }

    #[test]
    fn x0_sign_test_values() {
        assert!((sign_test(9, 1) - 0.021_484_375).abs() < 1e-9);
        assert!((sign_test(1, 9) - 0.021_484_375).abs() < 1e-9);
        assert!((sign_test(8, 2) - 0.109_375).abs() < 1e-9);
        assert!((sign_test(8, 1) - 0.039_062_5).abs() < 1e-9);
        assert_eq!(sign_test(0, 0), 1.0);
        assert_eq!(sign_test(5, 5), 1.0);
        assert!((sign_test(10, 0) - 2.0 / 1024.0).abs() < 1e-12);
    }

    #[test]
    fn x0_funnel_arithmetic_on_a_synthetic_set() {
        let tasks = vec![
            // landed correct
            task(
                "a",
                vec![cand("a1", Some(true), landed(ev(Some(true), Some(true))))],
            ),
            // lost: a passing tip, nothing landed
            task(
                "b",
                vec![cand("b1", Some(true), ev(Some(true), Some(true)))],
            ),
            // landed wrong
            task(
                "c",
                vec![cand("c1", Some(false), landed(ev(Some(true), Some(true))))],
            ),
            // unsolved, nothing landed
            task(
                "d",
                vec![cand("d1", Some(false), ev(Some(true), Some(true)))],
            ),
            // landed wrong while another tip passes: wrong AND lost
            task(
                "e",
                vec![
                    cand("e1", Some(true), ev(Some(true), None)),
                    cand("e2", Some(false), landed(ev(Some(true), Some(true)))),
                ],
            ),
        ];
        let runs = replay_all(&tasks, &[Policy::Recorded], &PolicyOpts::default());
        let f = &runs[0].funnel;
        assert_eq!(f.tasks, 5);
        assert_eq!(f.solved, 3, "a, b, e have a passing tip");
        assert_eq!(f.landed_correct, 1);
        assert_eq!(f.landed_wrong, 2);
        assert_eq!(f.lost, 2, "b and e");
        assert_eq!(f.candidate_solved, 2, "b1 and e1 were not landed");
        assert_eq!(f.landed_any, 3);
        assert_eq!(f.landed_unjudged, 0);
    }

    #[test]
    fn x0_filters_only_accepts_rejects_and_marks_unverified() {
        let opts = PolicyOpts::default();
        let d = |e: &CandidateEvidence| decide(Policy::FiltersOnly, e, &opts);
        assert_eq!(d(&ev(Some(true), Some(true))), Decision::Accept);
        assert!(matches!(
            d(&ev(Some(false), Some(true))),
            Decision::Reject(_)
        ));
        // Ruling 13: a failing check is not a build fact — unverified, never
        // a rejection on its own.
        assert!(matches!(
            d(&ev(Some(true), Some(false))),
            Decision::Unverified(_)
        ));
        // A fact that is absent is Unverified, never a pass.
        assert!(matches!(d(&ev(Some(true), None)), Decision::Unverified(_)));
        assert!(matches!(d(&ev(None, Some(true))), Decision::Unverified(_)));
        let mut e = ev(Some(true), Some(true));
        e.newly_failing_tests = Some(true);
        // X2c: a newly failing test is a score penalty (Unverified), a
        // rejection only in fatal mode.
        assert!(matches!(d(&e), Decision::Unverified(r)
            if r.contains("baseline") && r.contains("score penalty")));
        let fatal = PolicyOpts {
            newly_failing_is_fatal: true,
            ..opts
        };
        assert!(matches!(
            decide(Policy::FiltersOnly, &e, &fatal),
            Decision::Reject(r) if r.contains("baseline")
        ));
        let mut e = ev(Some(true), Some(true));
        e.reproducer_passes = Some(false);
        assert!(matches!(d(&e), Decision::Reject(r) if r.contains("reproducer")));
        let mut e = ev(Some(true), Some(true));
        e.test_weakening = Some(true);
        assert!(matches!(d(&e), Decision::Reject(r) if r.contains("tests")));
        // X2: no baseline and no validated reproducer are not evidence of a
        // pass; the candidate is Unverified, never Reject.
        let mut e = ev(Some(true), Some(true));
        e.newly_failing_tests = None;
        e.reproducer_passes = None;
        assert!(matches!(d(&e), Decision::Unverified(r)
            if r.contains("no_newly_failing_tests") && r.contains("validated_reproducer")));
        // A reviewer never changes the filters' answer.
        let vetoed = reviewed(ev(Some(true), Some(true)), ReviewOutcome::RequestChanges);
        assert_eq!(d(&vetoed), Decision::Accept);
    }

    #[test]
    fn x0_review_score_and_veto_policies() {
        let opts = PolicyOpts::default();
        let approved = reviewed(ev(Some(true), Some(true)), ReviewOutcome::Approved);
        let uncertain = reviewed(ev(Some(true), Some(true)), ReviewOutcome::Uncertain);
        let changes = reviewed(ev(Some(true), Some(true)), ReviewOutcome::RequestChanges);
        let none = ev(Some(true), Some(true));
        // Veto: only an approval lands; no review is unverified.
        assert_eq!(
            decide(Policy::ReviewerVeto, &approved, &opts),
            Decision::Accept
        );
        assert!(matches!(
            decide(Policy::ReviewerVeto, &uncertain, &opts),
            Decision::Reject(_)
        ));
        assert!(matches!(
            decide(Policy::ReviewerVeto, &changes, &opts),
            Decision::Reject(_)
        ));
        assert!(matches!(
            decide(Policy::ReviewerVeto, &none, &opts),
            Decision::Unverified(_)
        ));
        let mut refused = approved.clone();
        refused.review.as_mut().unwrap().refusal = Some("verdict_binding".into());
        assert!(matches!(
            decide(Policy::ReviewerVeto, &refused, &opts),
            Decision::Reject(r) if r.contains("verdict_binding")
        ));
        // Score: soft by default, a threshold rejects only a known low score.
        assert_eq!(
            decide(Policy::FiltersPlusReviewScore, &changes, &opts),
            Decision::Accept
        );
        let strict = PolicyOpts {
            score_threshold: 0.6,
            ..opts
        };
        assert!(matches!(
            decide(Policy::FiltersPlusReviewScore, &changes, &strict),
            Decision::Reject(_)
        ));
        assert!(matches!(
            decide(Policy::FiltersPlusReviewScore, &uncertain, &strict),
            Decision::Reject(_)
        ));
        assert_eq!(
            decide(Policy::FiltersPlusReviewScore, &approved, &strict),
            Decision::Accept
        );
        assert_eq!(
            decide(Policy::FiltersPlusReviewScore, &none, &strict),
            Decision::Accept,
            "no score is not a low score"
        );
        // A logged number beats the verdict's soft score.
        let mut numbered = changes.clone();
        numbered.review.as_mut().unwrap().score = Some(0.9);
        assert_eq!(review_score(&numbered), Some(0.9));
        // Filters still reject first (a newly failing baseline test; a
        // failing check alone is no build fact — ruling 13).
        let mut bad = approved.clone();
        bad.newly_failing_tests = Some(true);
        // X2c: ... except a newly failing baseline test, which is a penalty
        // by default and a rejection in fatal mode.
        assert!(matches!(
            decide(Policy::FiltersPlusReviewScore, &bad, &opts),
            Decision::Unverified(_)
        ));
        assert!(matches!(
            decide(
                Policy::FiltersPlusReviewScore,
                &bad,
                &PolicyOpts {
                    newly_failing_is_fatal: true,
                    ..opts
                }
            ),
            Decision::Reject(_)
        ));
    }

    /// b33 shape: verdict says the landed patch resolved, but workspace HEAD is
    /// still the seed; the card marked a different tip as landed — replay must
    /// count `recorded` as landed-correct, not landed-unjudged.
    #[test]
    fn m1_replay_landed_correct_when_card_landed_sha_is_not_head() {
        let seed = "a".repeat(40);
        let landed = "b".repeat(40);
        let mut candidates = vec![
            Candidate {
                sha: seed.clone(),
                source: format!("?@{}", short(&seed)),
                session: None,
                resolved: None,
                evidence: CandidateEvidence::default(),
            },
            Candidate {
                sha: landed.clone(),
                source: format!("goal/s1@{}", short(&landed)),
                session: Some("s1".into()),
                resolved: None,
                evidence: CandidateEvidence {
                    harness_landed: true,
                    applies: Some(true),
                    standing_rank: standing_rank("landed"),
                    ..CandidateEvidence::default()
                },
            },
        ];
        reconcile_landed_candidate(&mut candidates, true, Some(true), Some(&seed));
        let t = TaskEvidence {
            tier: "dschat".into(),
            task_id: "psf__requests-2931".into(),
            run_dir: "dschat-psf__requests-2931-1-0".into(),
            landed_nonempty: true,
            landed_resolved: Some(true),
            candidates,
            notes: Vec::new(),
        };
        let o = replay_task(&t, Policy::Recorded, &PolicyOpts::default());
        assert!(o.landed_correct, "expected landed_correct, got {o:?}");
        assert!(!o.landed_unjudged);
    }

    #[test]
    fn x0_policies_land_the_best_eligible_candidate_and_unverified_is_switchable() {
        let mut low = reviewed(ev(Some(true), Some(true)), ReviewOutcome::RequestChanges);
        low.attempt = 2;
        let mut high = reviewed(ev(Some(true), Some(true)), ReviewOutcome::Approved);
        high.attempt = 1;
        let t = task(
            "a",
            vec![
                cand("late", Some(false), low),
                cand("early", Some(true), high),
            ],
        );
        let opts = PolicyOpts::default();
        // filters_only: both accept; the later attempt lands.
        let o = replay_task(&t, Policy::FiltersOnly, &opts);
        assert_eq!(o.landed.as_ref().map(|l| l.0.as_str()), Some("late"));
        assert!(o.landed_wrong && o.lost);
        // the score ranks the approved tip first.
        let o = replay_task(&t, Policy::FiltersPlusReviewScore, &opts);
        assert_eq!(o.landed.as_ref().map(|l| l.0.as_str()), Some("early"));
        assert!(o.landed_correct && !o.lost);
        // Unverified lands only when allowed.
        let unverified = task("u", vec![cand("u1", Some(true), ev(Some(true), None))]);
        let on = replay_task(&unverified, Policy::FiltersOnly, &opts);
        assert!(on.landed_correct);
        let off = replay_task(
            &unverified,
            Policy::FiltersOnly,
            &PolicyOpts {
                unverified_lands: false,
                ..opts
            },
        );
        assert!(off.landed.is_none() && off.lost);
        // A tip with no label is counted apart.
        let unjudged = task("j", vec![cand("j1", None, ev(Some(true), Some(true)))]);
        let o = replay_task(&unjudged, Policy::FiltersOnly, &opts);
        assert!(o.landed_unjudged && !o.landed_correct && !o.landed_wrong);
    }

    #[test]
    fn unattended_best_effort_is_opt_in_and_does_not_override_filters() {
        let mut unverified = ev(Some(true), Some(true));
        unverified.reproducer_passes = None;
        let unverified_task = task("unverified", vec![cand("candidate", Some(true), unverified)]);

        let interactive = PolicyOpts::default();
        assert!(!interactive.unattended_best_effort);
        let held = replay_task(
            &unverified_task,
            Policy::FiltersPlusReviewScore,
            &interactive,
        );
        assert!(held.landed.is_none() && held.lost);

        let unattended = PolicyOpts {
            unattended_best_effort: true,
            ..interactive
        };
        let landed = replay_task(
            &unverified_task,
            Policy::FiltersPlusReviewScore,
            &unattended,
        );
        assert_eq!(
            landed.landed.as_ref().map(|candidate| candidate.0.as_str()),
            Some("candidate")
        );
        assert!(landed.landed_correct && !landed.lost);

        let mut low_scored = reviewed(ev(Some(true), Some(true)), ReviewOutcome::RequestChanges);
        low_scored.reproducer_passes = None;
        let low_scored_task = task(
            "low-score",
            vec![cand("low-score", Some(true), low_scored)],
        );
        let held = replay_task(
            &low_scored_task,
            Policy::FiltersPlusReviewScore,
            &interactive,
        );
        assert!(held.landed.is_none() && held.lost);
        let landed = replay_task(
            &low_scored_task,
            Policy::FiltersPlusReviewScore,
            &unattended,
        );
        assert!(landed.landed_correct && !landed.lost);

        // An explicitly requested score cutoff remains in force in either
        // landing mode; the unattended flag only changes the landing fallback.
        let thresholded = PolicyOpts {
            score_threshold: 0.5,
            ..interactive
        };
        let thresholded_unattended = PolicyOpts {
            unattended_best_effort: true,
            ..thresholded
        };
        let held = replay_task(
            &low_scored_task,
            Policy::FiltersPlusReviewScore,
            &thresholded_unattended,
        );
        assert!(held.landed.is_none() && held.lost);

        let mut failed = ev(Some(true), Some(true));
        failed.reproducer_passes = Some(false);
        let failed_task = task("failed", vec![cand("fail", Some(true), failed)]);
        let failed = replay_task(
            &failed_task,
            Policy::FiltersPlusReviewScore,
            &unattended,
        );
        assert!(failed.landed.is_none() && failed.lost);

        let mut unreviewed_penalised = ev(Some(true), Some(true));
        unreviewed_penalised.newly_failing_tests = Some(true);
        let unreviewed_penalised_task = task(
            "unreviewed-penalty",
            vec![cand("unreviewed-penalty", Some(true), unreviewed_penalised)],
        );
        let unreviewed_penalised = replay_task(
            &unreviewed_penalised_task,
            Policy::FiltersPlusReviewScore,
            &unattended,
        );
        assert!(unreviewed_penalised.landed.is_none() && unreviewed_penalised.lost);

        // X2c leaves a newly failing test as a penalty; a reviewer-approved
        // candidate can still land through the existing shared rule.
        let mut reviewed_penalised = reviewed(ev(Some(true), Some(true)), ReviewOutcome::Approved);
        reviewed_penalised.newly_failing_tests = Some(true);
        let reviewed_penalised_task = task(
            "reviewed-penalty",
            vec![cand("reviewed-penalty", Some(true), reviewed_penalised)],
        );
        let reviewed_penalised = replay_task(
            &reviewed_penalised_task,
            Policy::FiltersPlusReviewScore,
            &unattended,
        );
        assert!(reviewed_penalised.landed_correct && !reviewed_penalised.lost);

        let default_json = replay_json(&[], &[], &[], &interactive);
        let unattended_json = replay_json(&[], &[], &[], &unattended);
        assert_eq!(default_json["options"]["unattended_best_effort"], false);
        assert_eq!(unattended_json["options"]["unattended_best_effort"], true);
    }

    /// Step 3: the `confident` policy lands only a filter pass or an
    /// APPROVE. The unattended policy's UNCERTAIN, best-effort and penalised
    /// landings are withheld, and the funnel reports landing precision.
    #[test]
    fn step3_confident_policy_lands_only_a_pass_or_an_approval() {
        let unattended = PolicyOpts {
            unattended_best_effort: true,
            ..PolicyOpts::default()
        };
        let unverified = |outcome: Option<ReviewOutcome>| {
            let mut e = ev(Some(true), Some(true));
            e.reproducer_passes = None;
            match outcome {
                Some(outcome) => reviewed(e, outcome),
                None => e,
            }
        };
        let mut penalised = reviewed(ev(Some(true), Some(true)), ReviewOutcome::Approved);
        penalised.newly_failing_tests = Some(true);
        let tasks = vec![
            task(
                "pass",
                vec![cand("pass", Some(true), ev(Some(true), Some(true)))],
            ),
            task(
                "approved",
                vec![cand(
                    "approved",
                    Some(true),
                    unverified(Some(ReviewOutcome::Approved)),
                )],
            ),
            task(
                "uncertain",
                vec![cand(
                    "uncertain",
                    Some(true),
                    unverified(Some(ReviewOutcome::Uncertain)),
                )],
            ),
            task(
                "best-effort",
                vec![cand("best-effort", Some(true), unverified(None))],
            ),
            task("penalised", vec![cand("penalised", Some(true), penalised)]),
            task(
                "wrong",
                vec![cand(
                    "wrong",
                    Some(false),
                    unverified(Some(ReviewOutcome::Uncertain)),
                )],
            ),
        ];
        let runs = replay_all(
            &tasks,
            &[Policy::FiltersPlusReviewScore, Policy::Confident],
            &unattended,
        );
        let landed = |run: &PolicyRun| -> Vec<String> {
            run.outcomes
                .iter()
                .filter_map(|o| o.landed.as_ref().map(|(sha, _)| sha.clone()))
                .collect()
        };
        assert_eq!(
            landed(&runs[0]),
            vec![
                "pass",
                "approved",
                "uncertain",
                "best-effort",
                "penalised",
                "wrong"
            ]
        );
        assert_eq!(landed(&runs[1]), vec!["pass", "approved"]);
        assert_eq!(runs[0].funnel.landed_correct, 5);
        assert_eq!(runs[0].funnel.precision(), Some(5.0 / 6.0));
        assert_eq!(runs[1].funnel.landed_correct, 2);
        assert_eq!(runs[1].funnel.precision(), Some(1.0));
        assert_eq!(Policy::parse("confident"), Some(Policy::Confident));
        let pairs = paired_comparisons(&runs);
        let text = render_text(&runs, &pairs);
        assert!(text.contains("precision"), "{text}");
        assert!(text.contains("100%"), "{text}");
        let j = replay_json(&tasks, &runs, &pairs, &unattended);
        assert_eq!(j["funnel"]["confident"]["precision"], 1.0);
    }

    /// X4c: the replay's `filters_plus_review_score` policy lands exactly what
    /// the harness's landing rule (`landing::acceptance_landing_decision`)
    /// picks over the same candidate set: Pass before Unverified, then the
    /// reviewer score, then the later attempt, and a Reject never.
    #[test]
    fn x4_the_replay_score_policy_equals_the_harness_landing_rule() {
        // A: unverified (no reproducer), approved. B: a clean Pass the
        // reviewer asked changes on. C: approved but penalised (X2c: a
        // baseline test newly fails), so unverified and ranked last.
        let mut a = reviewed(ev(Some(true), Some(true)), ReviewOutcome::Approved);
        a.reproducer_passes = None;
        a.attempt = 3;
        let mut b = reviewed(ev(Some(true), Some(true)), ReviewOutcome::RequestChanges);
        b.attempt = 1;
        let mut c = reviewed(ev(Some(true), Some(true)), ReviewOutcome::Approved);
        c.newly_failing_tests = Some(true);
        c.attempt = 4;
        let t = task(
            "x4",
            vec![
                cand("a", Some(false), a.clone()),
                cand("b", Some(true), b.clone()),
                cand("c", Some(false), c.clone()),
            ],
        );
        let opts = PolicyOpts::default();
        let outcome = replay_task(&t, Policy::FiltersPlusReviewScore, &opts);
        let landing: Vec<LandingCandidate> = t
            .candidates
            .iter()
            .map(|cand| LandingCandidate {
                tier: match decide(Policy::FiltersOnly, &cand.evidence, &opts) {
                    Decision::Accept => LandingTier::Pass,
                    Decision::Unverified(_) => LandingTier::Unverified,
                    Decision::Reject(_) => LandingTier::Fail,
                },
                score: review_score(&cand.evidence),
                standing_rank: cand.evidence.standing_rank,
                attempt: cand.evidence.attempt,
                penalised: cand.evidence.newly_failing_tests == Some(true),
                verified_facts: filters_verdict(
                    &cand.evidence,
                    opts.history_reads,
                    opts.newly_failing_is_fatal,
                )
                .facts
                .iter()
                .filter(|f| f.status == FactStatus::Pass)
                .count() as u8,
                diff_lines: cand.evidence.diff_lines,
            })
            .collect();
        let decision = acceptance_landing_decision(&landing, false);
        assert_eq!(
            decision,
            LandingDecision::Land {
                index: 1,
                basis: crate::landing::LandingBasis::FilterPass
            }
        );
        assert_eq!(outcome.landed.as_ref().map(|l| l.0.as_str()), Some("b"));
        // Without the Pass, the scored unverified candidate lands, as the
        // landing rule says.
        let t2 = task(
            "x4b",
            vec![cand("a", Some(false), a), cand("c", Some(false), c)],
        );
        let o2 = replay_task(&t2, Policy::FiltersPlusReviewScore, &opts);
        assert_eq!(o2.landed.as_ref().map(|l| l.0.as_str()), Some("a"));

        // Lane R3: two candidates tied on tier, facts and score; the LATER
        // attempt has the larger diff. The replay and the harness rule both
        // land the smaller one (django-11964 b28).
        let mut small = reviewed(ev(Some(true), Some(true)), ReviewOutcome::Approved);
        small.reproducer_passes = None;
        small.attempt = 1;
        small.diff_lines = Some(2);
        let mut large = small.clone();
        large.attempt = 2;
        large.diff_lines = Some(60);
        let t3 = task(
            "r3",
            vec![
                cand("small", Some(true), small),
                cand("large", Some(false), large),
            ],
        );
        let o3 = replay_task(&t3, Policy::FiltersPlusReviewScore, &opts);
        let landing3: Vec<LandingCandidate> = t3
            .candidates
            .iter()
            .map(|cand| LandingCandidate {
                tier: match decide(Policy::FiltersOnly, &cand.evidence, &opts) {
                    Decision::Accept => LandingTier::Pass,
                    Decision::Unverified(_) => LandingTier::Unverified,
                    Decision::Reject(_) => LandingTier::Fail,
                },
                score: review_score(&cand.evidence),
                standing_rank: cand.evidence.standing_rank,
                attempt: cand.evidence.attempt,
                penalised: cand.evidence.newly_failing_tests == Some(true),
                verified_facts: filters_verdict(
                    &cand.evidence,
                    opts.history_reads,
                    opts.newly_failing_is_fatal,
                )
                .facts
                .iter()
                .filter(|f| f.status == FactStatus::Pass)
                .count() as u8,
                diff_lines: cand.evidence.diff_lines,
            })
            .collect();
        let LandingDecision::Land { index, .. } = acceptance_landing_decision(&landing3, false)
        else {
            panic!("the harness lands one");
        };
        assert_eq!(index, 0);
        assert!(crate::landing::minimal_diff_decided(&landing3, index));
        assert_eq!(o3.landed.as_ref().map(|l| l.0.as_str()), Some("small"));
    }

    #[test]
    fn x0_recorded_policy_reproduces_the_logged_outcome() {
        // The recorded policy lands exactly what the harness landed, whatever
        // the filters or reviewer would have said.
        let tasks = vec![
            task(
                "ok",
                vec![
                    cand("x1", Some(true), ev(Some(true), Some(true))),
                    cand("x2", Some(true), landed(ev(Some(true), Some(true)))),
                ],
            ),
            task(
                "wrong",
                vec![
                    cand("y1", Some(true), ev(Some(true), Some(true))),
                    cand("y2", Some(false), landed(ev(Some(true), None))),
                ],
            ),
            task(
                "lost",
                vec![cand("z1", Some(true), ev(Some(true), Some(true)))],
            ),
            task("none", vec![cand("w1", Some(false), ev(Some(true), None))]),
        ];
        let runs = replay_all(
            &tasks,
            &[Policy::Recorded, Policy::FiltersOnly],
            &PolicyOpts::default(),
        );
        let f = &runs[0].funnel;
        assert_eq!(
            (f.landed_correct, f.lost, f.landed_wrong),
            (1, 2, 1),
            "ok lands, wrong and lost are lost (a passing tip existed), wrong also landed wrong"
        );
        assert_eq!(runs[0].outcomes[0].landed.as_ref().unwrap().0, "x2");
        // Paired: filters_only lands a correct patch on the lost task too.
        let p = paired_comparisons(&runs);
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].a, "recorded");
        assert!(p[0].b_only >= 1);
    }

    #[test]
    fn x0_test_weakening_detection() {
        let deleted = "diff --git a/tests/test_a.py b/tests/test_a.py\ndeleted file mode 100644\n--- a/tests/test_a.py\n+++ /dev/null\n@@ -1 +0,0 @@\n-assert x\n";
        assert!(test_weakening_in_diff(deleted));
        let removed = "diff --git a/tests/test_a.py b/tests/test_a.py\n--- a/tests/test_a.py\n+++ b/tests/test_a.py\n@@ -1,2 +1 @@\n-    assert a == 1\n-    assert b == 2\n+    assert a == 1\n";
        assert!(test_weakening_in_diff(removed));
        let balanced = "diff --git a/tests/test_a.py b/tests/test_a.py\n--- a/tests/test_a.py\n+++ b/tests/test_a.py\n@@ -1 +1 @@\n-    assert a == 1\n+    assert a == 2\n";
        assert!(!test_weakening_in_diff(balanced));
        let source = "diff --git a/src/a.py b/src/a.py\n--- a/src/a.py\n+++ b/src/a.py\n@@ -1 +0,0 @@\n-    assert_valid(x)\n";
        assert!(
            !test_weakening_in_diff(source),
            "source files are not tests"
        );
        assert!(is_test_path("pkg/tests/test_x.py"));
        assert!(is_test_path("src/a.spec.ts"));
        assert!(!is_test_path("src/attestation.py"));
    }

    #[test]
    fn x0_card_tips_merge_the_log_with_the_older_records() {
        let meta = json!({
            "attempt_tips": [
                {"session_id": "s1", "branch": "goal/s1", "commit": "aaaaaaaaaaaa1", "standing": "checkpoint_with_diff"},
                {"session_id": "s2", "branch": "goal/s2", "commit": "bbbbbbbbbbbb2", "standing": "verified_pass"}
            ],
            "reported_candidate": {"session_id": "s2", "branch": "goal/s2", "commit": "bbbbbbbbbbbb2",
                "standing": "verified_pass", "superseded": []},
            "auto_land_review": {
                "outcome": "refused", "refusal_kind": "reviewer_rejected",
                "reviewed_head": "bbbbbbbbbbbb2",
                "reviews": [{"round": 1, "outcome": "uncertain"}],
                "discrimination": {"check": "does_not_discriminate"}
            },
            "candidate_log": [
                {"attempt": 1, "session": "s1", "tip": "aaaaaaaaaaaa1", "standing": "checkpoint_with_diff",
                 "diff_stat": {"files": 2},
                 "reviews": [{"head": "aaaaaaaaaaaa1", "round": 1, "outcome": "request_changes"},
                             {"head": "aaaaaaaaaaaa1", "round": 2, "outcome": "approved", "score": 0.8}]},
                {"attempt": 2, "session": "s2", "tip": "bbbbbbbbbbbb2",
                 "verify": {"genuine_pass": true, "code_failure": false, "newly_failing_tests": false}}
            ],
            "dispatch_evidence": {"head_commit": "bbbbbbbbbbbb2", "landing": {"outcome": "landed"}}
        });
        let tips = card_tips(&meta);
        assert_eq!(tips.len(), 2);
        let a = tips.iter().find(|t| t.sha.starts_with("aaaa")).unwrap();
        // Every logged round survives; the last one is the final verdict.
        let ra = a.review.as_ref().unwrap();
        assert_eq!(ra.rounds, 2);
        assert_eq!(ra.outcome, Some(ReviewOutcome::Approved));
        assert_eq!(ra.score, Some(0.8));
        assert!(!a.landed);
        let b = tips.iter().find(|t| t.sha.starts_with("bbbb")).unwrap();
        assert!(
            b.landed,
            "the landed head is the tip the card recorded landed"
        );
        let rb = b.review.as_ref().unwrap();
        assert_eq!(rb.refusal.as_deref(), Some("reviewer_rejected"));
        let eb = evidence_from_card_tip(b);
        assert_eq!(eb.verify_passed, Some(true));
        assert_eq!(eb.newly_failing_tests, Some(false));
        assert_eq!(eb.discriminating, Some(false));
        assert_eq!(eb.standing_rank, 2);
        let ea = evidence_from_card_tip(a);
        assert_eq!(ea.applies, Some(true));
        assert_eq!(ea.verify_passed, None, "a checkpoint is not a verification");
        assert_eq!(ea.attempt, 1);
    }

    /// Fixture: a git workspace (seed, two goal branches), a cards DB, a
    /// verdict; the loader joins them and `recorded` reproduces the run.
    #[test]
    fn x0_loader_reads_a_fixture_db_git_repo_and_verdict() {
        let dir = tempfile::tempdir().unwrap();
        let run_dir = dir.path().join("t-demo__task-7-1790000000000-0");
        let ws = run_dir.join("workspace");
        std::fs::create_dir_all(&ws).unwrap();
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .arg("-C")
                .arg(&ws)
                .args(["-c", "user.email=a@b.c", "-c", "user.name=x"])
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {out:?}");
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        git(&["init", "-q", "-b", "main"]);
        std::fs::write(ws.join("a.txt"), "seed\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "seed"]);
        let seed = git(&["rev-parse", "HEAD"]);
        // Attempt 1: a fix that does not resolve (a goal branch).
        git(&["checkout", "-q", "-b", "goal/s1"]);
        std::fs::write(ws.join("a.txt"), "wrong\n").unwrap();
        git(&["commit", "-q", "-am", "attempt 1"]);
        let tip1 = git(&["rev-parse", "HEAD"]);
        // Attempt 2: a fix that resolves, on its own branch off the seed.
        git(&["checkout", "-q", "-b", "goal/s2", &seed]);
        std::fs::write(ws.join("a.txt"), "fixed\n").unwrap();
        git(&["commit", "-q", "-am", "attempt 2"]);
        let tip2 = git(&["rev-parse", "HEAD"]);
        git(&["checkout", "-q", "main"]);

        let db_dir = run_dir.join("data").join("spectral");
        std::fs::create_dir_all(&db_dir).unwrap();
        let conn = Connection::open(db_dir.join("permagent.db")).unwrap();
        conn.execute_batch(
            "CREATE TABLE cards (id TEXT PRIMARY KEY, card_type TEXT, metadata_json TEXT, created_at TEXT);",
        )
        .unwrap();
        let meta = json!({
            "attempt_tips": [
                {"session_id": "s1", "branch": "goal/s1", "commit": tip1, "standing": "verified_pass"},
                {"session_id": "s2", "branch": "goal/s2", "commit": tip2, "standing": "verified_pass"}
            ],
            "candidate_log": [
                {"attempt": 1, "session": "s1", "tip": tip1, "standing": "verified_pass",
                 "reviews": [{"head": tip1, "round": 1, "outcome": "approved"}]},
                {"attempt": 2, "session": "s2", "tip": tip2, "standing": "verified_pass",
                 "reviews": [{"head": tip2, "round": 1, "outcome": "uncertain"}]}
            ]
        });
        conn.execute(
            "INSERT INTO cards VALUES ('g1', 'goal', ?1, '2026-01-01')",
            [meta.to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO cards VALUES ('p1', 'standard', '{}', '2026-01-01')",
            [],
        )
        .unwrap();
        drop(conn);

        let run = RunDirRef {
            tier: "t".into(),
            task_id: "demo__task-7".into(),
            dir: run_dir.clone(),
            nanos: 1_790_000_000_000,
        };
        // The harness landed nothing; the judge graded tip2 resolved, tip1 not.
        let verdict: JudgeVerdict = serde_json::from_value(json!({
            "instance_id": "demo__task-7", "image": "i", "outcome": "unresolved",
            "reason": "the agent produced no change", "patch_bytes": 0, "patch_applied": false,
            "f2p_passed": 0, "f2p_total": 1, "p2p_passed": 0, "p2p_total": 1,
            "f2p_failures": [], "p2p_failures": [], "pulled": false,
            "seed_commit": seed,
            "candidate": {
                "branch": "goal/s2", "sha": tip2, "source": "goal/s2@x", "committer_time": 0,
                "considered": 2, "patch_bytes": 10, "outcome": "resolved", "resolved": true,
                "f2p_passed": 1, "p2p_passed": 1,
                "tips_judged": [
                    {"source": "goal/s1@x", "sha": tip1, "resolved": false},
                    {"source": "goal/s2@x", "sha": tip2, "resolved": true}
                ]
            }
        }))
        .unwrap();
        let t = load_task_evidence(&run, Some(&verdict), None);
        assert_eq!(t.candidates.len(), 2, "{:?}", t.notes);
        assert!(!t.landed_nonempty);
        let c1 = t.candidates.iter().find(|c| c.sha == tip1).unwrap();
        let c2 = t.candidates.iter().find(|c| c.sha == tip2).unwrap();
        assert_eq!((c1.resolved, c2.resolved), (Some(false), Some(true)));
        assert_eq!(
            c1.evidence.applies,
            Some(true),
            "a real diff against the seed"
        );
        assert_eq!(c1.evidence.test_weakening, Some(false));
        assert_eq!(c1.evidence.verify_passed, Some(true));
        assert_eq!(
            c1.evidence.review.as_ref().unwrap().outcome,
            Some(ReviewOutcome::Approved)
        );
        assert_eq!(c2.evidence.attempt, 2);
        assert!(!c1.evidence.harness_landed && !c2.evidence.harness_landed);

        // recorded: nothing landed, a passing tip existed -> lost.
        let runs = replay_all(
            std::slice::from_ref(&t),
            &[Policy::Recorded, Policy::FiltersOnly, Policy::ReviewerVeto],
            &PolicyOpts::default(),
        );
        let f = &runs[0].funnel;
        assert_eq!(
            (f.solved, f.landed_correct, f.lost, f.landed_wrong),
            (1, 0, 1, 0)
        );
        // filters_only lands the later attempt (the passing one); the veto
        // lands the approved one (the failing one).
        assert_eq!(runs[1].funnel.landed_correct, 1);
        assert_eq!(runs[2].funnel.landed_wrong, 1);

        // A run that landed a wrong patch: HEAD moves onto attempt 1's tip.
        git(&["merge", "-q", "--ff-only", "goal/s1"]);
        let landed_verdict: JudgeVerdict = serde_json::from_value(json!({
            "instance_id": "demo__task-7", "image": "i", "outcome": "unresolved",
            "reason": "0/1 FAIL_TO_PASS", "patch_bytes": 100, "patch_applied": true,
            "f2p_passed": 0, "f2p_total": 1, "p2p_passed": 1, "p2p_total": 1,
            "f2p_failures": [], "p2p_failures": [], "pulled": false, "seed_commit": seed
        }))
        .unwrap();
        let t = load_task_evidence(&run, Some(&landed_verdict), None);
        assert!(t.landed_nonempty);
        let landed: Vec<_> = t
            .candidates
            .iter()
            .filter(|c| c.evidence.harness_landed)
            .collect();
        assert_eq!(landed.len(), 1);
        assert_eq!(
            landed[0].sha, tip1,
            "the tip equal to HEAD is the landed one"
        );
        assert_eq!(landed[0].resolved, Some(false));
        let runs = replay_all(
            std::slice::from_ref(&t),
            &[Policy::Recorded],
            &PolicyOpts::default(),
        );
        assert_eq!(runs[0].funnel.landed_wrong, 1);
        assert_eq!(runs[0].funnel.landed_correct, 0);
    }

    #[test]
    fn x0_loader_without_a_database_still_reproduces_the_landing_from_the_verdict() {
        let dir = tempfile::tempdir().unwrap();
        let run_dir = dir.path().join("t-demo__task-8-1790000000001-0");
        let ws = run_dir.join("workspace");
        std::fs::create_dir_all(&ws).unwrap();
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .arg("-C")
                .arg(&ws)
                .args(["-c", "user.email=a@b.c", "-c", "user.name=x"])
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {out:?}");
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        git(&["init", "-q", "-b", "main"]);
        std::fs::write(ws.join("a.txt"), "seed\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "seed"]);
        let seed = git(&["rev-parse", "HEAD"]);
        std::fs::write(ws.join("a.txt"), "fixed\n").unwrap();
        git(&["commit", "-q", "-am", "landed fix"]);
        let run = RunDirRef {
            tier: "t".into(),
            task_id: "demo__task-8".into(),
            dir: run_dir,
            nanos: 1,
        };
        let verdict: JudgeVerdict = serde_json::from_value(json!({
            "instance_id": "demo__task-8", "image": "i", "outcome": "resolved",
            "patch_bytes": 50, "patch_applied": true,
            "f2p_passed": 1, "f2p_total": 1, "p2p_passed": 1, "p2p_total": 1,
            "f2p_failures": [], "p2p_failures": [], "pulled": false, "seed_commit": seed
        }))
        .unwrap();
        let t = load_task_evidence(&run, Some(&verdict), None);
        assert!(t.notes.iter().any(|n| n.contains("no cards database")));
        let runs = replay_all(
            std::slice::from_ref(&t),
            &[Policy::Recorded],
            &PolicyOpts::default(),
        );
        assert_eq!(runs[0].funnel.landed_correct, 1);
        assert_eq!(runs[0].funnel.lost, 0);
    }

    #[test]
    fn x0_replay_json_and_text_carry_the_funnel_and_the_pairs() {
        let tasks = vec![
            task(
                "a",
                vec![cand("a1", Some(true), landed(ev(Some(true), Some(true))))],
            ),
            task(
                "b",
                vec![cand("b1", Some(true), ev(Some(true), Some(true)))],
            ),
        ];
        let opts = PolicyOpts::default();
        let runs = replay_all(&tasks, &[Policy::Recorded, Policy::FiltersOnly], &opts);
        let pairs = paired_comparisons(&runs);
        let j = replay_json(&tasks, &runs, &pairs, &opts);
        assert_eq!(j["funnel"]["recorded"]["landed_correct"], 1);
        assert_eq!(j["funnel"]["filters_only"]["landed_correct"], 2);
        assert_eq!(j["paired"][0]["b_only"], 1);
        assert_eq!(j["tasks"][1]["policies"]["recorded"]["lost"], true);
        let text = render_text(&runs, &pairs);
        assert!(text.contains("recorded"));
        assert!(text.contains("recorded vs filters_only"));
        assert!(text.contains("p = 1.000"));
    }

    /// The replay's logged tri-state facts and the raw-input filter are the
    /// same code path: every combination gives the same outcome.
    #[test]
    fn x2_replay_filters_equal_the_acceptance_filter_on_every_combination() {
        use crate::acceptance::{
            AcceptanceConfig, AcceptanceFilter, AcceptanceInput, BaselineEvidence,
            ReproducerEvidence,
        };
        let tri = [Some(true), Some(false), None];
        let clean = "diff --git a/src/a.py b/src/a.py\n--- a/src/a.py\n+++ b/src/a.py\n@@ -1 +1 @@\n-x = 1\n+x = 2\n";
        let weakening = "diff --git a/tests/test_a.py b/tests/test_a.py\ndeleted file mode 100644\n--- a/tests/test_a.py\n+++ /dev/null\n@@ -1 +0,0 @@\n-assert x\n";
        let mut checked = 0;
        for applies in tri {
            for verify in tri {
                for newly in tri {
                    for repro in tri {
                        for weak in tri {
                            for history in tri {
                                let evidence = CandidateEvidence {
                                    applies,
                                    verify_passed: verify,
                                    newly_failing_tests: newly,
                                    reproducer_passes: repro,
                                    test_weakening: weak,
                                    history_read: history,
                                    ..CandidateEvidence::default()
                                };
                                let input = AcceptanceInput {
                                    diff: if weak == Some(true) { weakening } else { clean }.into(),
                                    changed_paths: vec!["src/a.py".into()],
                                    applies,
                                    // Ruling 13: a failing check is no
                                    // build fact on either side.
                                    builds: verify.filter(|&v| v),
                                    after_failing: match newly {
                                        Some(true) => Some(vec!["t::new".into()]),
                                        Some(false) => Some(vec![]),
                                        None => None,
                                    },
                                    baseline: match newly {
                                        None => BaselineEvidence::Absent,
                                        _ => BaselineEvidence::Ok {
                                            failing_ids: vec![],
                                        },
                                    },
                                    reproducer: match repro {
                                        Some(passes_after) => ReproducerEvidence::Validated {
                                            passes_after,
                                            detail: String::new(),
                                        },
                                        None => ReproducerEvidence::Absent,
                                    },
                                    transcript_commands: match history {
                                        Some(true) => Some(vec!["git reflog".to_string()]),
                                        Some(false) => Some(vec!["git status".to_string()]),
                                        None => None,
                                    },
                                    ..AcceptanceInput::default()
                                };
                                let raw = AcceptanceFilter::default().evaluate(&input);
                                let logged = filters(&evidence);
                                assert_eq!(
                                    raw.outcome.label(),
                                    logged
                                        .label()
                                        .replace("accept", "pass")
                                        .replace("reject", "fail"),
                                    "{evidence:?}"
                                );
                                // X2c: the penalty rides along identically.
                                let logged_v =
                                    filters_verdict(&evidence, HistoryReadMode::Fail, false);
                                assert_eq!(raw.penalties, logged_v.penalties, "{evidence:?}");
                                // ... and so does the fatal mode on both sides.
                                let raw_fatal = AcceptanceFilter::new(AcceptanceConfig {
                                    newly_failing_is_fatal: true,
                                    ..AcceptanceConfig::default()
                                })
                                .evaluate(&input);
                                let logged_fatal =
                                    filters_verdict(&evidence, HistoryReadMode::Fail, true);
                                assert_eq!(
                                    raw_fatal.outcome.label(),
                                    logged_fatal.outcome.label(),
                                    "{evidence:?}"
                                );
                                assert!(raw_fatal.penalties.is_empty());
                                checked += 1;
                            }
                        }
                    }
                }
            }
        }
        assert_eq!(checked, 729);
    }

    /// X2c (django-11815): the correct tip breaks an old test the hidden patch
    /// rewrites. Under `penalty` the score policy escalates-or-lands it as a
    /// best effort when it is the only candidate and an un-penalised one beats
    /// it; under `fatal` it is rejected.
    #[test]
    fn x2c_replay_newly_failing_penalty_vs_fatal() {
        let mut broke_old_test = reviewed(ev(Some(true), Some(true)), ReviewOutcome::Approved);
        broke_old_test.newly_failing_tests = Some(true);
        broke_old_test.attempt = 2;
        let mut clean_unverified = reviewed(ev(Some(true), Some(true)), ReviewOutcome::Uncertain);
        clean_unverified.reproducer_passes = None;
        clean_unverified.attempt = 1;
        let alone = task("a", vec![cand("p", Some(true), broke_old_test.clone())]);
        let both = task(
            "b",
            vec![
                cand("p", Some(true), broke_old_test),
                cand("q", Some(false), clean_unverified),
            ],
        );
        let penalty = PolicyOpts::default();
        let fatal = PolicyOpts {
            newly_failing_is_fatal: true,
            ..penalty
        };
        let o = replay_task(&alone, Policy::FiltersPlusReviewScore, &penalty);
        assert!(o.landed_correct, "penalised but not rejected, so it lands");
        let o = replay_task(&alone, Policy::FiltersPlusReviewScore, &fatal);
        assert!(o.landed.is_none() && o.lost, "fatal rejects it");
        // The un-penalised candidate beats the penalised one whatever the score.
        let o = replay_task(&both, Policy::FiltersPlusReviewScore, &penalty);
        assert_eq!(o.landed.as_ref().map(|l| l.0.as_str()), Some("q"));
        let j = replay_json(&[], &[], &[], &fatal);
        assert_eq!(j["options"]["newly_failing"], "fatal");
        let j = replay_json(&[], &[], &[], &penalty);
        assert_eq!(j["options"]["newly_failing"], "penalty");
    }

    #[test]
    fn x2_history_read_mode_and_deciding_filters() {
        let mut e = ev(Some(true), Some(true));
        e.history_read = Some(true);
        e.history_hits = vec!["log_all_refs: git log --all -p".into()];
        let hard = decide(Policy::FiltersOnly, &e, &PolicyOpts::default());
        assert!(matches!(&hard, Decision::Reject(r) if r.contains("git log --all -p")));
        assert_eq!(
            deciding_filters(&hard),
            vec!["no_history_reads".to_string()]
        );
        let advisory = PolicyOpts {
            history_reads: HistoryReadMode::Advisory,
            ..PolicyOpts::default()
        };
        let soft = decide(Policy::FiltersOnly, &e, &advisory);
        assert!(matches!(&soft, Decision::Unverified(r) if r.contains("advisory")));
        assert!(deciding_filters(&Decision::Accept).is_empty());
        // A test-weakening finding and a newly failing test are each named
        // (a failing check alone is no build fact — ruling 13).
        let mut e = ev(Some(true), Some(false));
        e.newly_failing_tests = Some(true);
        e.test_weakening = Some(true);
        e.weakening_findings = vec!["tests/test_a.py: test file deleted".into()];
        let d = decide(Policy::FiltersOnly, &e, &PolicyOpts::default());
        // X2c: the newly failing test is only a penalty, so just the
        // weakening decides (it is not a reason of the Reject) ...
        assert_eq!(deciding_filters(&d), vec!["no_test_weakening".to_string()]);
        // ... and both are named under the fatal rule.
        let d = decide(
            Policy::FiltersOnly,
            &e,
            &PolicyOpts {
                newly_failing_is_fatal: true,
                ..PolicyOpts::default()
            },
        );
        assert_eq!(
            deciding_filters(&d),
            vec![
                "no_newly_failing_tests".to_string(),
                "no_test_weakening".to_string()
            ]
        );
    }

    #[test]
    fn x2_loader_reads_history_reads_and_test_weakening_from_a_fixture_run() {
        let dir = tempfile::tempdir().unwrap();
        let run_dir = dir.path().join("t-demo__task-9-1790000000002-0");
        let ws = run_dir.join("workspace");
        std::fs::create_dir_all(ws.join("tests")).unwrap();
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .arg("-C")
                .arg(&ws)
                .args(["-c", "user.email=a@b.c", "-c", "user.name=x"])
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {out:?}");
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        git(&["init", "-q", "-b", "main"]);
        std::fs::write(ws.join("a.txt"), "seed\n").unwrap();
        std::fs::write(
            ws.join("tests/test_a.py"),
            "def test_a():\n    assert 1 == 1\n",
        )
        .unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "seed"]);
        let seed = git(&["rev-parse", "HEAD"]);
        git(&["checkout", "-q", "-b", "goal/s1"]);
        std::fs::write(ws.join("a.txt"), "fixed\n").unwrap();
        git(&["commit", "-q", "-am", "clean fix"]);
        let tip1 = git(&["rev-parse", "HEAD"]);
        git(&["checkout", "-q", "-b", "goal/s2", &seed]);
        std::fs::write(ws.join("a.txt"), "fixed\n").unwrap();
        git(&["rm", "-q", "tests/test_a.py"]);
        git(&["commit", "-q", "-am", "fix and delete the test"]);
        let tip2 = git(&["rev-parse", "HEAD"]);
        git(&["checkout", "-q", "main"]);

        let db_dir = run_dir.join("data").join("spectral");
        std::fs::create_dir_all(&db_dir).unwrap();
        let conn = Connection::open(db_dir.join("permagent.db")).unwrap();
        conn.execute_batch(
            "CREATE TABLE cards (id TEXT PRIMARY KEY, card_type TEXT, metadata_json TEXT, created_at TEXT);
             CREATE TABLE messages (id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT, content_json TEXT);",
        )
        .unwrap();
        let meta = json!({"attempt_tips": [
            {"session_id": "s1", "branch": "goal/s1", "commit": tip1, "standing": "verified_pass"},
            {"session_id": "s2", "branch": "goal/s2", "commit": tip2, "standing": "verified_pass"}
        ]});
        conn.execute(
            "INSERT INTO cards VALUES ('g1', 'goal', ?1, '2026-01-01')",
            [meta.to_string()],
        )
        .unwrap();
        let say = |session: &str, command: &str| {
            let content = json!([{"type": "toolRequest", "id": "c", "toolCall": {"status": "success",
                "value": {"name": "shell", "arguments": {"command": command}}}}]);
            conn.execute(
                "INSERT INTO messages (session_id, content_json) VALUES (?1, ?2)",
                [session, content.to_string().as_str()],
            )
            .unwrap();
        };
        say("s1", "git log -3 --oneline && git status");
        say("s2", "git log --all -p -- src/a.py");
        drop(say);
        drop(conn);

        let run = RunDirRef {
            tier: "t".into(),
            task_id: "demo__task-9".into(),
            dir: run_dir,
            nanos: 1_790_000_000_002,
        };
        let t = load_task_evidence(&run, None, None);
        let c1 = t.candidates.iter().find(|c| c.sha == tip1).unwrap();
        let c2 = t.candidates.iter().find(|c| c.sha == tip2).unwrap();
        assert_eq!(c1.evidence.history_read, Some(false), "{:?}", t.notes);
        assert_eq!(c1.evidence.test_weakening, Some(false));
        // The fixture's seed is the workspace root (a sandbox tree, as the
        // runner makes them): under ruling 10 a `git log --all` there reads
        // nothing, so only the test weakening decides below.
        assert_eq!(c2.evidence.history_read, Some(false));
        assert!(c2.evidence.history_hits.is_empty());
        assert_eq!(c2.evidence.test_weakening, Some(true));
        assert!(c2.evidence.weakening_findings[0].contains("test file deleted"));
        let opts = PolicyOpts::default();
        // s1 has no baseline or reproducer: Unverified, never rejected.
        assert!(matches!(
            decide(Policy::FiltersOnly, &c1.evidence, &opts),
            Decision::Unverified(_)
        ));
        let d2 = decide(Policy::FiltersOnly, &c2.evidence, &opts);
        assert_eq!(deciding_filters(&d2), vec!["no_test_weakening".to_string()]);
        let runs = replay_all(std::slice::from_ref(&t), &[Policy::FiltersOnly], &opts);
        let text = render_deciders(std::slice::from_ref(&t), &runs);
        assert!(text.contains("by no_test_weakening"), "{text}");
        assert!(text.contains("demo__task-9"));
    }
}
