//! End of a headless coding-harness run: what happened to each goal, and what
//! the process exit status says about it.
//!
//! Run 2026-09-29 (coordinator `20260929_1`): the worker finished, the build
//! check passed, the goal sat in Review with an open `approve_review` decision
//! because auto-land was off by the user's own policy — and the run said
//! "1 still running at exit → parked" and exited 1 with
//! "Error: headless run has unfinished goals", exactly like a broken run.
//! This module states each goal's outcome as it is and separates "a human now
//! has to look" from "something failed".
//!
//! Exit status of `permagent run` in a coding-harness session:
//! - `0`: every goal the run owns reached Complete (or it dispatched none)
//!   and no coordinator decision is waiting for a person.
//! - [`AWAITING_REVIEW_EXIT_CODE`] (`3`): nothing failed; every goal is landed,
//!   awaiting your review, or blocked only on a goal awaiting your review, and
//!   headless auto-land was off for the run. Also returned for an otherwise
//!   successful run that filed a still-open coordinator decision, even if
//!   that question prevented the first goal. Printed as "awaiting review".
//! - [`PROVIDER_REFUSED_EXIT_CODE`] (`4`): the model provider refused every
//!   call for billing or authentication and no fallback model was configured
//!   for the role. Nothing was wrong with the task or the agent; the run
//!   ended at once with outcome `provider_refused_billing` /
//!   `provider_refused_auth` (see `permagent::providers::refusal`).
//! - `1`: anything else — a goal failed, was parked for a fault, was stopped
//!   while running, never started for another reason, or the run itself
//!   errored. With auto-land ON (`PERMAGENT_HEADLESS_AUTOLAND=1`, the eval), a
//!   goal still in Review means landing did not happen, so it stays `1`.

use permagent::agents::platform_extensions::acceptance_landing::VERIFIED_NO_CHANGE_BASIS;
use permagent::agents::platform_extensions::orchestrator::{CancelledGoalReport, RunEndGoalFacts};
use permagent::goal_state::GoalState;
use permagent::goal_transition::TimeoutPark;
use std::collections::{HashMap, HashSet};

/// Exit status of a headless run whose goals await a human review and nothing
/// failed. `1` is every error (anyhow's default), `2` is a usage error (clap),
/// 128+N is a signal; `3` collides with none of them.
pub const AWAITING_REVIEW_EXIT_CODE: i32 = 3;

/// Exit status of a headless run that ended because the provider refused it
/// for billing or authentication with no fallback (benchmark run `runs-b4`,
/// 2026-09-29: 22 tasks ran into an account with no credit and were graded as
/// failures). Distinct from `1`, `2`, `3` and 128+N.
pub const PROVIDER_REFUSED_EXIT_CODE: i32 = 4;

/// One goal's outcome at the end of the run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GoalOutcome {
    /// Complete, and its work landed on the working branch.
    Landed { commit: String },
    /// Complete, with nothing landed (no commits, or a merge a human must do).
    Completed,
    /// Complete with nothing to land: the worker found the goal already met
    /// and the final reviewer verified that claim (`verified_no_change`).
    VerifiedNoChange,
    /// In Review: a human decides.
    AwaitingReview {
        decision_id: Option<String>,
        commit: Option<String>,
    },
    /// 2026-09-29: in Review because its automated review was interrupted by
    /// the end of the run (or never completed). Nobody is asked to decide; a
    /// later run resumes the review with the still-open decision.
    ReviewInterrupted {
        why: String,
        decision_id: Option<String>,
        commit: Option<String>,
    },
    /// Never started because a prerequisite awaits review.
    BlockedOnReview { on: Vec<String> },
    /// Its worker was still running when the run ended, and nothing stopped it.
    StillRunning,
    /// Its worker was still running when the run ended, and the run parked it.
    StoppedWhileRunning {
        reason: String,
        decision_id: Option<String>,
    },
    /// Failed, cancelled, or left without a running worker.
    Failed {
        reason: String,
        decision_id: Option<String>,
    },
    /// Never handed to a worker, for a reason other than a pending review.
    NeverDispatched { why: String },
}

impl GoalOutcome {
    fn is_success(&self) -> bool {
        matches!(
            self,
            Self::Landed { .. } | Self::Completed | Self::VerifiedNoChange
        )
    }

    fn waits_on_review(&self) -> bool {
        matches!(
            self,
            Self::AwaitingReview { .. } | Self::BlockedOnReview { .. }
        )
    }
}

/// How the run as a whole ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunVerdict {
    Success,
    AwaitingReview,
    Failed,
}

/// The typed error a headless run returns when it ends awaiting review, so
/// `main` can exit with [`AWAITING_REVIEW_EXIT_CODE`] instead of anyhow's
/// "Error: …" and exit 1. Only produced after the turn and the drain both
/// succeeded (`final_headless_result` keeps the first failure).
#[derive(Debug)]
pub struct HeadlessAwaitingReview {
    pub summary: String,
}

impl std::fmt::Display for HeadlessAwaitingReview {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "awaiting review: {}", self.summary)
    }
}

impl std::error::Error for HeadlessAwaitingReview {}

/// The exit status a finished command result asks for, when it is the
/// awaiting-review outcome; `None` for success and for every real failure
/// (anyhow's own exit 1). Pure.
pub fn awaiting_review_exit_code<T>(result: &anyhow::Result<T>) -> Option<i32> {
    match result {
        Err(error) if error.downcast_ref::<HeadlessAwaitingReview>().is_some() => {
            Some(AWAITING_REVIEW_EXIT_CODE)
        }
        _ => None,
    }
}

/// The typed error a headless run returns when it ended on a terminal
/// provider refusal, so `main` exits with [`PROVIDER_REFUSED_EXIT_CODE`].
#[derive(Debug)]
pub struct HeadlessProviderRefused {
    pub refusal: permagent::providers::refusal::ProviderRefusal,
}

impl std::fmt::Display for HeadlessProviderRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.refusal.message())
    }
}

impl std::error::Error for HeadlessProviderRefused {}

/// The run's final result once a terminal provider refusal is known: the
/// refusal replaces the generic failure the run returned, because the refusal
/// is the cause. A run that recorded no refusal, one that succeeded anyway (a
/// worker was refused, the run still landed), and one that awaits the user's
/// review are unchanged. Pure.
pub fn with_provider_refusal(
    result: anyhow::Result<()>,
    refusal: Option<permagent::providers::refusal::ProviderRefusal>,
) -> anyhow::Result<()> {
    match refusal {
        Some(refusal) if result.is_err() && awaiting_review_exit_code(&result).is_none() => {
            Err(anyhow::Error::new(HeadlessProviderRefused { refusal }))
        }
        _ => result,
    }
}

/// The exit status a finished command result asks for when it is the
/// provider-refused outcome; `None` otherwise. Pure.
pub fn provider_refused_exit_code<T>(result: &anyhow::Result<T>) -> Option<i32> {
    match result {
        Err(error) if error.downcast_ref::<HeadlessProviderRefused>().is_some() => {
            Some(PROVIDER_REFUSED_EXIT_CODE)
        }
        _ => None,
    }
}

/// A commit sha shortened for a summary line. Card ids are always printed in
/// full: ids minted in one batch share their leading characters.
fn short_sha(id: &str) -> String {
    id.chars().take(9).collect()
}

fn one_line(text: &str) -> String {
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() > 200 {
        let head: String = flat.chars().take(200).collect();
        format!("{head}…")
    } else {
        flat
    }
}

/// Classify every goal the run owns (`in_run`), in input order. Pure.
pub fn classify_goals(facts: &[RunEndGoalFacts]) -> Vec<(String, GoalOutcome)> {
    let by_id: HashMap<&str, &RunEndGoalFacts> =
        facts.iter().map(|f| (f.card_id.as_str(), f)).collect();
    let mut memo: HashMap<String, GoalOutcome> = HashMap::new();
    facts
        .iter()
        .filter(|f| f.in_run)
        .map(|f| {
            let mut visiting = HashSet::new();
            let outcome = classify_one(f, &by_id, &mut memo, &mut visiting);
            (f.card_id.clone(), outcome)
        })
        .collect()
}

fn classify_one(
    fact: &RunEndGoalFacts,
    by_id: &HashMap<&str, &RunEndGoalFacts>,
    memo: &mut HashMap<String, GoalOutcome>,
    visiting: &mut HashSet<String>,
) -> GoalOutcome {
    if let Some(done) = memo.get(&fact.card_id) {
        return done.clone();
    }
    visiting.insert(fact.card_id.clone());
    let reason_of = |fallback: &str| {
        fact.last_error
            .as_deref()
            .map(one_line)
            .unwrap_or_else(|| fallback.to_string())
    };
    let outcome = match fact.state {
        GoalState::Complete => match &fact.landed_commit {
            Some(commit) => GoalOutcome::Landed {
                commit: commit.clone(),
            },
            None if fact.acceptance_basis.as_deref() == Some(VERIFIED_NO_CHANGE_BASIS) => {
                GoalOutcome::VerifiedNoChange
            }
            None => GoalOutcome::Completed,
        },
        GoalState::Review => match &fact.review_interrupted {
            Some(why) => GoalOutcome::ReviewInterrupted {
                why: one_line(why),
                decision_id: fact.review_decision_id.clone(),
                commit: fact.commit.clone(),
            },
            None => GoalOutcome::AwaitingReview {
                decision_id: fact.review_decision_id.clone(),
                commit: fact.commit.clone(),
            },
        },
        GoalState::InProgress if fact.attempt_running => GoalOutcome::StillRunning,
        GoalState::InProgress => GoalOutcome::Failed {
            reason: "its attempt ended but the goal was never settled".to_string(),
            decision_id: fact.unblock_decision_id.clone(),
        },
        GoalState::Failed => {
            let reason = reason_of("parked");
            match fact.last_error.as_deref().and_then(TimeoutPark::in_text) {
                Some(TimeoutPark::RunTimeLimit | TimeoutPark::Shutdown) => {
                    GoalOutcome::StoppedWhileRunning {
                        reason,
                        decision_id: fact.unblock_decision_id.clone(),
                    }
                }
                _ => GoalOutcome::Failed {
                    reason,
                    decision_id: fact.unblock_decision_id.clone(),
                },
            }
        }
        GoalState::Cancelled => GoalOutcome::Failed {
            reason: "cancelled".to_string(),
            decision_id: None,
        },
        GoalState::Triage | GoalState::Ready if fact.dispatched => GoalOutcome::Failed {
            reason: format!(
                "its attempt ended and it was not restarted before the run ended ({})",
                reason_of("no error recorded")
            ),
            decision_id: fact.unblock_decision_id.clone(),
        },
        GoalState::Triage | GoalState::Ready => {
            let mut review_blockers = Vec::new();
            let mut other_blockers = Vec::new();
            for dep in &fact.depends_on {
                let Some(parent) = by_id.get(dep.as_str()) else {
                    other_blockers.push(format!("{dep} (unknown goal)"));
                    continue;
                };
                if parent.state == GoalState::Complete {
                    continue;
                }
                if visiting.contains(dep) {
                    other_blockers.push(format!("{dep} (dependency cycle)"));
                    continue;
                }
                let parent_outcome = classify_one(parent, by_id, memo, visiting);
                if parent_outcome.waits_on_review() {
                    review_blockers.push(dep.clone());
                } else {
                    other_blockers.push(format!("{dep} ({})", parent.state.binding()));
                }
            }
            if !other_blockers.is_empty() {
                GoalOutcome::NeverDispatched {
                    why: format!("waiting on {}", other_blockers.join(", ")),
                }
            } else if !review_blockers.is_empty() {
                GoalOutcome::BlockedOnReview {
                    on: review_blockers,
                }
            } else {
                GoalOutcome::NeverDispatched {
                    why: "no worker started it before the run ended".to_string(),
                }
            }
        }
    };
    visiting.remove(&fact.card_id);
    memo.insert(fact.card_id.clone(), outcome.clone());
    outcome
}

/// One notice line for a goal. Pure. "still running at exit" is said only of
/// a goal whose worker was running when the run ended.
pub fn outcome_line(card_id: &str, outcome: &GoalOutcome) -> String {
    let decision = |id: &Option<String>| {
        id.as_deref()
            .map(|id| format!("; decision {id}"))
            .unwrap_or_default()
    };
    match outcome {
        GoalOutcome::Landed { commit } => {
            format!("goal {card_id}: landed as {}", short_sha(commit))
        }
        GoalOutcome::Completed => format!("goal {card_id}: complete, nothing landed"),
        GoalOutcome::VerifiedNoChange => format!(
            "goal {card_id}: verified: no change needed (the reviewer confirmed the goal was \
             already met; nothing landed)"
        ),
        GoalOutcome::AwaitingReview {
            decision_id,
            commit,
        } => format!(
            "goal {card_id}: awaiting your review (decision {}, commit {})",
            decision_id.as_deref().unwrap_or("none open"),
            commit.as_deref().unwrap_or("none"),
        ),
        GoalOutcome::ReviewInterrupted {
            why,
            decision_id,
            commit,
        } => format!(
            "goal {card_id}: review interrupted ({why}); resumable (decision {}, commit {})",
            decision_id.as_deref().unwrap_or("none open"),
            commit.as_deref().unwrap_or("none"),
        ),
        GoalOutcome::BlockedOnReview { on } => format!(
            "goal {card_id}: not started, blocked on {} awaiting your review",
            on.join(", ")
        ),
        GoalOutcome::StillRunning => {
            format!("goal {card_id}: worker still running at exit (not stopped)")
        }
        GoalOutcome::StoppedWhileRunning {
            reason,
            decision_id,
        } => format!(
            "goal {card_id}: still running at exit \u{2192} parked ({reason}{})",
            decision(decision_id)
        ),
        GoalOutcome::Failed {
            reason,
            decision_id,
        } => format!(
            "goal {card_id}: failed \u{2014} {reason}{}",
            decision(decision_id)
        ),
        GoalOutcome::NeverDispatched { why } => {
            format!("goal {card_id}: never dispatched \u{2014} {why}")
        }
    }
}

/// Why a goal's work is not on the working branch, in a few words, for the
/// stranded-change line. Pure.
fn not_landed_because(outcome: &GoalOutcome) -> String {
    match outcome {
        GoalOutcome::Landed { .. } => "it landed".to_string(),
        GoalOutcome::Completed => "the goal completed without landing it".to_string(),
        GoalOutcome::VerifiedNoChange => {
            "the reviewer verified that no change was needed".to_string()
        }
        GoalOutcome::AwaitingReview { .. } => "it is awaiting your review".to_string(),
        GoalOutcome::ReviewInterrupted { why, .. } => {
            format!("its review was interrupted ({why}); a later run resumes it")
        }
        GoalOutcome::BlockedOnReview { .. } => "it is blocked on a review".to_string(),
        GoalOutcome::StillRunning => "its worker is still running".to_string(),
        GoalOutcome::StoppedWhileRunning { reason, .. } | GoalOutcome::Failed { reason, .. } => {
            reason.clone()
        }
        GoalOutcome::NeverDispatched { why } => why.clone(),
    }
}

/// N5 (B0 run 2026-09-29): every line the end of a run prints for one goal —
/// its outcome ([`outcome_line`]), then each of its attempts (session id and
/// how it ended), then, when it did not land but its branch holds a change,
/// where that change is. Pure. The run printed "goal worker _2/_3/_4" and
/// "3 goal(s) finished" for ONE goal with three attempts, and never said a
/// correct change sat on its branch.
pub fn goal_report_lines(fact: &RunEndGoalFacts, outcome: &GoalOutcome) -> Vec<String> {
    let mut lines = vec![outcome_line(&fact.card_id, outcome)];
    // X4b: the acceptance filter's basis for this goal, when it reached it.
    if let Some(basis) = fact.acceptance_basis.as_deref() {
        lines.push(format!("  basis: {}", one_line(basis)));
    }
    let total = fact.attempts.len();
    for (index, attempt) in fact.attempts.iter().enumerate() {
        lines.push(format!(
            "  attempt {}/{total} ({}): {}",
            index + 1,
            attempt.session_id,
            one_line(&attempt.ended)
        ));
    }
    if let Some(change) = fact.stranded_change.as_ref() {
        if !matches!(outcome, GoalOutcome::Landed { .. }) {
            lines.push(format!(
                "  a change exists on {} @ {} ({} file{}, +{} \u{2212}{}) that was not landed: {}",
                change.branch,
                short_sha(&change.commit),
                change.files,
                if change.files == 1 { "" } else { "s" },
                change.insertions,
                change.deletions,
                one_line(&not_landed_because(outcome)),
            ));
        }
    }
    lines
}

/// N5: the run's one-line count — goals, not sessions — with the tally.
/// Pure.
pub fn run_count_line(facts: &[RunEndGoalFacts], outcomes: &[(String, GoalOutcome)]) -> String {
    let attempts: usize = facts
        .iter()
        .filter(|fact| fact.in_run)
        .map(|fact| fact.attempts.len())
        .sum();
    let goals = outcomes.len();
    format!(
        "{goals} goal{} ({attempts} attempt{}): {}",
        if goals == 1 { "" } else { "s" },
        if attempts == 1 { "" } else { "s" },
        tally(outcomes)
    )
}

/// The run's verdict. Pure. `auto_land` is the installed headless policy's
/// switch (`None`: no headless policy). Awaiting review is its own verdict only
/// when auto-land was explicitly off: with it on, or unknown, a goal left in
/// Review did not land and the run failed.
pub fn run_verdict(outcomes: &[(String, GoalOutcome)], auto_land: Option<bool>) -> RunVerdict {
    if outcomes.iter().all(|(_, o)| o.is_success()) {
        return RunVerdict::Success;
    }
    let only_review_left = outcomes
        .iter()
        .all(|(_, o)| o.is_success() || o.waits_on_review());
    if only_review_left && auto_land == Some(false) {
        RunVerdict::AwaitingReview
    } else {
        RunVerdict::Failed
    }
}

/// One-line tally for the final message, e.g. "1 awaiting your review,
/// 2 blocked on review". Pure.
pub fn tally(outcomes: &[(String, GoalOutcome)]) -> String {
    let mut counts: Vec<(&str, usize)> = Vec::new();
    let mut bump = |label: &'static str| match counts.iter().position(|(l, _)| *l == label) {
        Some(i) => counts[i].1 += 1,
        None => counts.push((label, 1)),
    };
    for (_, outcome) in outcomes {
        bump(match outcome {
            GoalOutcome::Landed { .. } => "landed",
            GoalOutcome::Completed => "complete without landing",
            GoalOutcome::VerifiedNoChange => "verified: no change needed",
            GoalOutcome::AwaitingReview { .. } => "awaiting your review",
            GoalOutcome::ReviewInterrupted { .. } => "review interrupted (resumable)",
            GoalOutcome::BlockedOnReview { .. } => "blocked on review",
            GoalOutcome::StillRunning => "still running",
            GoalOutcome::StoppedWhileRunning { .. } => "stopped while running",
            GoalOutcome::Failed { .. } => "failed",
            GoalOutcome::NeverDispatched { .. } => "never dispatched",
        });
    }
    counts
        .iter()
        .map(|(label, n)| format!("{n} {label}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The failure message for a [`RunVerdict::Failed`] run: every goal that was
/// not a success, `id=outcome`. Pure.
pub fn failure_message(outcomes: &[(String, GoalOutcome)]) -> String {
    let unfinished: Vec<String> = outcomes
        .iter()
        .filter(|(_, o)| !o.is_success())
        .map(|(id, o)| {
            let label = match o {
                GoalOutcome::AwaitingReview { .. } => "review",
                GoalOutcome::ReviewInterrupted { .. } => "review_interrupted",
                GoalOutcome::BlockedOnReview { .. } => "blocked_on_review",
                GoalOutcome::StillRunning => "still_running",
                GoalOutcome::StoppedWhileRunning { .. } => "stopped_while_running",
                GoalOutcome::Failed { .. } => "failed",
                GoalOutcome::NeverDispatched { .. } => "never_dispatched",
                GoalOutcome::Landed { .. }
                | GoalOutcome::Completed
                | GoalOutcome::VerifiedNoChange => "complete",
            };
            format!("{id}={label}")
        })
        .collect();
    format!(
        "headless run has unfinished goals: {}",
        unfinished.join(", ")
    )
}

/// Lane Q3 (user run 2026-09-29): the block an interactive session prints
/// when it ends with goals it dispatched still running — which goals, what was
/// saved and where, and how each resumes. Empty when nothing was running.
/// Pure.
pub fn cancel_summary_lines(reports: &[CancelledGoalReport]) -> Vec<String> {
    if reports.is_empty() {
        return Vec::new();
    }
    let mut lines = vec![format!(
        "Stopped {} running goal{} before exit:",
        reports.len(),
        if reports.len() == 1 { "" } else { "s" }
    )];
    for report in reports {
        let title = if report.title.trim().is_empty() {
            String::new()
        } else {
            format!(" \u{201c}{}\u{201d}", one_line(&report.title))
        };
        let saved = match (&report.saved, &report.branch) {
            (Some(change), _) => format!(
                "saved on {} @ {} ({} file{})",
                change.branch,
                short_sha(&change.commit),
                change.files,
                if change.files == 1 { "" } else { "s" }
            ),
            (None, Some(branch)) => format!("no work to save yet ({branch} holds nothing new)"),
            (None, None) => "no worktree to save from".to_string(),
        };
        let held_back = if report.held_back {
            "; some changes were held back by the credential guard and left uncommitted in its \
             worktree"
        } else {
            ""
        };
        let state = match report.state {
            GoalState::Triage | GoalState::Failed if report.decision_id.is_some() => {
                "parked".to_string()
            }
            other => other.binding().replace('_', " "),
        };
        let decision = report
            .decision_id
            .as_deref()
            .map(|id| format!(" (decision {id})"))
            .unwrap_or_default();
        lines.push(format!(
            "  goal {}{title}: {saved}{held_back}; {state}{decision}",
            report.card_id
        ));
        let from = match (&report.saved, &report.branch) {
            (Some(change), _) => format!(" from {} @ {}", change.branch, short_sha(&change.commit)),
            (None, Some(branch)) => format!(" from {branch}"),
            (None, None) => String::new(),
        };
        if report.still_settling {
            lines.push(
                "    its completion handler was still settling it at exit; the next launch in \
                 this project reconciles it and keeps its work"
                    .to_string(),
            );
        } else if let Some(id) = report.decision_id.as_deref() {
            lines.push(format!(
                "    resume: approve decision {id} in the Decision Inbox \u{2014} the goal goes \
                 back to Ready and its next attempt continues{from}, with this attempt's state \
                 in its brief"
            ));
        } else if report.state == GoalState::InProgress {
            lines.push(
                "    it was not parked; the next launch in this project reconciles it and makes \
                 it resumable"
                    .to_string(),
            );
        }
    }
    lines
}

/// Lane Q3: after an interrupt, what happens to goals still running. `None`
/// when none is. Pure.
pub fn background_workers_line(running: usize) -> Option<String> {
    (running > 0).then(|| {
        format!(
            "{running} dispatched goal{} still running in the background while this session \
             is open; leaving the session stops {} and saves {} work on {} goal branch{}",
            if running == 1 { " is" } else { "s are" },
            if running == 1 { "it" } else { "them" },
            if running == 1 { "its" } else { "their" },
            if running == 1 { "its" } else { "their" },
            if running == 1 { "" } else { "es" },
        )
    })
}

// ── 2026-11-06 (H1): say so when the post-run drain gave up ─────────────────
//
// docs/qa/growth-actions-review-2026-11-06.md "Run log", GL-1 attempt 2: the
// drain's cap (then 240 s) expired with the worker still working, the run
// stopped it, and the goal was reported only as "The completed attempt
// produced no candidate diff" — which reads as the worker having failed the
// task, not as the run having stopped waiting. These say which it was.

/// Whether the post-run drain ran out its cap and parked goals still running
/// (rather than every goal settling, or a shutdown signal ending the wait
/// early). Pure. `parked` is `DrainSummary::timed_out`.
pub fn drain_gave_up(
    elapsed: std::time::Duration,
    cap: std::time::Duration,
    parked: usize,
) -> bool {
    parked > 0 && !cap.is_zero() && elapsed >= cap
}

/// The notice for a drain that gave up after `cap_secs`. Pure. Names the
/// variable, and warns that a stopped goal's own reason (e.g. "no candidate
/// diff") is where its worker was when it was stopped, not the task's result.
pub fn drain_gave_up_message(cap_secs: u64) -> String {
    format!(
        "stopped waiting after {cap_secs} s with goal(s) still running; set \
         PERMAGENT_HEADLESS_DRAIN_SECS to wait longer. A goal stopped here may report \
         \"no candidate diff\" — that is where its worker was when the run stopped it, \
         not the task's result"
    )
}

/// The run's failure message, led by the drain giving up when it did, so the
/// headline is the timeout and not a stopped goal's reason. Pure.
pub fn with_drain_gave_up(message: String, gave_up_after_secs: Option<u64>) -> String {
    match gave_up_after_secs {
        Some(secs) => format!(
            "stopped waiting after {secs} s (set PERMAGENT_HEADLESS_DRAIN_SECS to wait \
             longer): {message}"
        ),
        None => message,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-11-06 (H1): only a drain that hit its cap with goals still
    /// running gave up — not one where everything settled early, not one a
    /// signal cut short, never a disabled (`0`) drain.
    #[test]
    fn drain_gave_up_only_when_the_cap_ran_out_with_goals_parked() {
        use std::time::Duration;
        let cap = Duration::from_secs(240);
        assert!(drain_gave_up(Duration::from_millis(240_700), cap, 1));
        assert!(drain_gave_up(cap, cap, 2));
        assert!(
            !drain_gave_up(Duration::from_secs(120), cap, 1),
            "signal/early"
        );
        assert!(
            !drain_gave_up(Duration::from_secs(300), cap, 0),
            "all settled"
        );
        assert!(!drain_gave_up(Duration::from_secs(5), Duration::ZERO, 1));
    }

    /// 2026-11-06 (H1): the honest message names the wait and the variable,
    /// and the run's failure headline leads with it instead of a goal's
    /// "no candidate diff".
    #[test]
    fn a_drain_that_gave_up_says_so_instead_of_no_candidate_diff() {
        let notice = drain_gave_up_message(240);
        assert!(
            notice.starts_with("stopped waiting after 240 s"),
            "{notice}"
        );
        assert!(
            notice.contains("set PERMAGENT_HEADLESS_DRAIN_SECS"),
            "{notice}"
        );
        assert!(notice.contains("not the task's result"), "{notice}");

        let base = "headless run has unfinished goals: g1=failed".to_string();
        let message = with_drain_gave_up(base.clone(), Some(240));
        assert!(
            message.starts_with("stopped waiting after 240 s (set PERMAGENT_HEADLESS_DRAIN_SECS"),
            "{message}"
        );
        assert!(message.ends_with(&base), "{message}");
        assert_eq!(with_drain_gave_up(base.clone(), None), base);
    }

    fn fact(id: &str, state: GoalState) -> RunEndGoalFacts {
        RunEndGoalFacts {
            card_id: id.to_string(),
            in_run: true,
            state,
            landed_commit: None,
            commit: None,
            review_decision_id: None,
            unblock_decision_id: None,
            attempt_running: false,
            dispatched: state != GoalState::Triage,
            depends_on: Vec::new(),
            last_error: None,
            attempts: Vec::new(),
            stranded_change: None,
            review_interrupted: None,
            acceptance_basis: None,
        }
    }

    /// X4b: a goal that reached the acceptance filter names its basis in the
    /// report; one that did not prints exactly what it printed before.
    #[test]
    fn x4_the_report_names_the_acceptance_basis_per_goal() {
        let mut landed = fact("goal-a", GoalState::Complete);
        landed.landed_commit = Some("abcdef1234".to_string());
        let outcomes = classify_goals(std::slice::from_ref(&landed));
        let before = goal_report_lines(&landed, &outcomes[0].1);
        assert!(!before.iter().any(|l| l.contains("basis:")), "{before:?}");
        for basis in [
            "filter_pass",
            "unverified_reviewed(0.5)",
            "unverified_best_effort",
        ] {
            landed.acceptance_basis = Some(basis.to_string());
            let lines = goal_report_lines(&landed, &outcomes[0].1);
            assert_eq!(lines[1], format!("  basis: {basis}"), "{lines:?}");
            assert_eq!(lines[0], before[0]);
        }
        let mut failed = fact("goal-b", GoalState::Failed);
        failed.last_error = Some("parked".to_string());
        failed.acceptance_basis =
            Some("failed(no_newly_failing_tests: a baseline test newly fails: t::new)".to_string());
        let outcomes = classify_goals(std::slice::from_ref(&failed));
        let lines = goal_report_lines(&failed, &outcomes[0].1);
        assert!(lines[1].starts_with("  basis: failed("), "{lines:?}");
    }

    /// 2026-11-09: a goal the reviewer verified needed no change is reported
    /// as such, apart from "landed" and from a plain completion, and counts as
    /// a success.
    #[test]
    fn a_verified_no_change_goal_is_reported_apart_from_landed_and_failed() {
        let mut verified = fact("goal-v", GoalState::Complete);
        verified.acceptance_basis = Some(VERIFIED_NO_CHANGE_BASIS.to_string());
        let mut landed = fact("goal-l", GoalState::Complete);
        landed.landed_commit = Some("abcdef1234".to_string());
        let plain = fact("goal-c", GoalState::Complete);
        let mut failed = fact("goal-f", GoalState::Failed);
        failed.last_error = Some("no candidate diff".to_string());
        let facts = [verified.clone(), landed, plain, failed];
        let outcomes = classify_goals(&facts);
        assert_eq!(outcomes[0].1, GoalOutcome::VerifiedNoChange);
        assert!(matches!(outcomes[1].1, GoalOutcome::Landed { .. }));
        assert_eq!(outcomes[2].1, GoalOutcome::Completed);
        assert!(matches!(outcomes[3].1, GoalOutcome::Failed { .. }));
        let lines = goal_report_lines(&verified, &outcomes[0].1);
        assert_eq!(
            lines[0],
            "goal goal-v: verified: no change needed (the reviewer confirmed the goal was \
             already met; nothing landed)"
        );
        assert_eq!(lines[1], "  basis: verified_no_change");
        let tally_line = tally(&outcomes);
        assert!(
            tally_line.contains("1 verified: no change needed"),
            "{tally_line}"
        );
        assert!(tally_line.contains("1 landed"), "{tally_line}");
        assert!(tally_line.contains("1 failed"), "{tally_line}");
        assert_eq!(
            run_verdict(&outcomes[..1], Some(true)),
            RunVerdict::Success,
            "a verified no-change goal is a success"
        );
        // A landed commit wins over the basis text.
        let mut both = verified;
        both.landed_commit = Some("1234567890".to_string());
        assert!(matches!(
            classify_goals(&[both])[0].1,
            GoalOutcome::Landed { .. }
        ));
    }

    /// 2026-09-29 (b1 forensics, psf-1142): a goal whose automated review the
    /// end of the run interrupted is not "awaiting your review".
    #[test]
    fn run_outcome_an_interrupted_review_is_resumable_not_awaiting_you() {
        let mut goal = fact("goal-psf", GoalState::Review);
        goal.review_decision_id = Some("dec-9".to_string());
        goal.commit = Some("43d0ef9".to_string());
        goal.review_interrupted = Some(
            "review_interrupted: the run ended while vendor-b/mid-1 was reviewing (181s \
             elapsed); no verdict was obtained"
                .to_string(),
        );
        let outcomes = classify_goals(&[goal]);
        let line = outcome_line(&outcomes[0].0, &outcomes[0].1);
        assert!(
            line.starts_with("goal goal-psf: review interrupted ("),
            "{line}"
        );
        assert!(line.contains("vendor-b/mid-1"), "{line}");
        assert!(line.contains("resumable"), "{line}");
        assert!(!line.contains("awaiting your review"), "{line}");
        assert_eq!(tally(&outcomes), "1 review interrupted (resumable)");
        assert_eq!(run_verdict(&outcomes, Some(true)), RunVerdict::Failed);
        assert!(failure_message(&outcomes).contains("goal-psf=review_interrupted"));
    }

    fn lines(outcomes: &[(String, GoalOutcome)]) -> Vec<String> {
        outcomes.iter().map(|(id, o)| outcome_line(id, o)).collect()
    }

    /// AC3 (b5 sympy-14711): a Complete goal whose fix landed on the trunk in
    /// an earlier attempt (the last attempt committed nothing) is reported as
    /// landed with that commit — never "complete, nothing landed".
    #[test]
    fn ac3_a_complete_goal_with_its_fix_on_the_trunk_reports_landed() {
        let mut goal = fact("goal-sympy", GoalState::Complete);
        goal.landed_commit = Some("ed0a013dd361e3ef2d5ea53d9010cec7dc79aa65".to_string());
        goal.attempts = vec![
            permagent::agents::platform_extensions::orchestrator::RunEndAttempt {
                session_id: "20260930_2".to_string(),
                ended: "worker finished".to_string(),
            },
            permagent::agents::platform_extensions::orchestrator::RunEndAttempt {
                session_id: "20260930_3".to_string(),
                ended: "worker finished, no new commit".to_string(),
            },
        ];
        let outcomes = classify_goals(&[goal.clone()]);
        assert_eq!(
            outcomes[0].1,
            GoalOutcome::Landed {
                commit: "ed0a013dd361e3ef2d5ea53d9010cec7dc79aa65".to_string()
            }
        );
        let report = goal_report_lines(&goal, &outcomes[0].1).join("\n");
        assert!(report.contains("landed as ed0a013dd"), "{report}");
        assert!(!report.contains("nothing landed"), "{report}");
        assert!(!report.contains("was not landed"), "{report}");
        assert_eq!(run_verdict(&outcomes, Some(true)), RunVerdict::Success);
    }

    #[test]
    fn run_outcome_all_landed_is_success() {
        let mut a = fact("goal-a", GoalState::Complete);
        a.landed_commit = Some("8d250f9abcdef0123".to_string());
        let mut b = fact("goal-b", GoalState::Complete);
        b.landed_commit = Some("1234567890abc".to_string());
        let outcomes = classify_goals(&[a, b]);
        assert_eq!(run_verdict(&outcomes, Some(true)), RunVerdict::Success);
        assert_eq!(run_verdict(&outcomes, Some(false)), RunVerdict::Success);
        let lines = lines(&outcomes);
        assert_eq!(lines[0], "goal goal-a: landed as 8d250f9ab");
        assert!(lines.iter().all(|l| !l.contains("still running")));
    }

    /// The 2026-09-29 run: one goal in Review with auto-land off, two
    /// dependents that could not start.
    #[test]
    fn run_outcome_review_with_blocked_dependents_awaits_review_not_error() {
        let mut parent = fact("01a0eb59-parent", GoalState::Review);
        parent.review_decision_id = Some("dec-123".to_string());
        parent.commit = Some("8d250f9".to_string());
        let mut child_a = fact("01a0eb59-child-a", GoalState::Triage);
        child_a.depends_on = vec!["01a0eb59-parent".to_string()];
        let mut child_b = fact("01a0eb59-child-b", GoalState::Triage);
        child_b.depends_on = vec!["01a0eb59-parent".to_string()];
        let outcomes = classify_goals(&[parent, child_a, child_b]);

        assert_eq!(
            run_verdict(&outcomes, Some(false)),
            RunVerdict::AwaitingReview
        );
        let lines = lines(&outcomes);
        assert_eq!(
            lines[0],
            "goal 01a0eb59-parent: awaiting your review (decision dec-123, commit 8d250f9)"
        );
        assert_eq!(
            lines[1],
            "goal 01a0eb59-child-a: not started, blocked on 01a0eb59-parent awaiting your review"
        );
        assert!(lines.iter().all(|l| !l.contains("still running")));
        assert!(lines.iter().all(|l| !l.contains("Error")));
        assert_eq!(
            tally(&outcomes),
            "1 awaiting your review, 2 blocked on review"
        );
        let message = HeadlessAwaitingReview {
            summary: tally(&outcomes),
        }
        .to_string();
        assert!(message.starts_with("awaiting review: "));
        assert!(!message.contains("Error"));
    }

    /// With auto-land on (the eval) a goal left in Review did not land: that
    /// is a failure, never the awaiting-review pass-through. Same with no
    /// headless policy at all.
    #[test]
    fn run_outcome_review_with_auto_land_on_or_unknown_is_a_failure() {
        let mut parent = fact("p", GoalState::Review);
        parent.review_decision_id = Some("d".to_string());
        let outcomes = classify_goals(&[parent]);
        assert_eq!(run_verdict(&outcomes, Some(true)), RunVerdict::Failed);
        assert_eq!(run_verdict(&outcomes, None), RunVerdict::Failed);
        assert_eq!(
            failure_message(&outcomes),
            "headless run has unfinished goals: p=review"
        );
    }

    #[test]
    fn run_outcome_one_failed_goal_is_a_failure_even_beside_a_review() {
        let mut review = fact("r", GoalState::Review);
        review.review_decision_id = Some("d".to_string());
        let mut failed = fact("f", GoalState::Failed);
        failed.last_error =
            Some("attempt cap reached (3/3 attempts); last error: tests fail".into());
        failed.unblock_decision_id = Some("u-1".to_string());
        let outcomes = classify_goals(&[review, failed]);
        assert_eq!(run_verdict(&outcomes, Some(false)), RunVerdict::Failed);
        assert_eq!(
            outcome_line("f", &outcomes[1].1),
            "goal f: failed \u{2014} attempt cap reached (3/3 attempts); last error: tests fail; \
             decision u-1"
        );
        assert!(failure_message(&outcomes).contains("f=failed"));
    }

    /// A dependent blocked on a FAILED prerequisite is not "blocked on review".
    #[test]
    fn run_outcome_dependent_of_a_failed_goal_never_dispatched_is_a_failure() {
        let failed = fact("f", GoalState::Failed);
        let mut child = fact("c", GoalState::Triage);
        child.depends_on = vec!["f".to_string()];
        let outcomes = classify_goals(&[failed, child]);
        assert_eq!(
            outcomes[1].1,
            GoalOutcome::NeverDispatched {
                why: "waiting on f (failed)".to_string()
            }
        );
        assert_eq!(run_verdict(&outcomes, Some(false)), RunVerdict::Failed);
    }

    #[test]
    fn run_outcome_still_running_only_for_a_worker_running_at_exit() {
        let mut running = fact("w", GoalState::InProgress);
        running.attempt_running = true;
        let mut parked = fact("p", GoalState::Failed);
        parked.last_error = Some(format!(
            "wallclock cap exhausted (600s of 600s); last error: {}; salvage: nothing",
            TimeoutPark::RunTimeLimit.error_prefix()
        ));
        let mut idle = fact("i", GoalState::InProgress);
        idle.attempt_running = false;
        let outcomes = classify_goals(&[running, parked, idle]);
        let lines = lines(&outcomes);
        assert_eq!(
            lines[0],
            "goal w: worker still running at exit (not stopped)"
        );
        assert!(lines[1].starts_with("goal p: still running at exit \u{2192} parked ("));
        assert!(
            !lines[2].contains("still running"),
            "an attempt that already ended is not running: {}",
            lines[2]
        );
        assert_eq!(run_verdict(&outcomes, Some(false)), RunVerdict::Failed);
    }

    #[test]
    fn run_outcome_out_of_run_prerequisites_are_not_reported_themselves() {
        let mut old = fact("old", GoalState::Review);
        old.in_run = false;
        let mut child = fact("c", GoalState::Triage);
        child.depends_on = vec!["old".to_string()];
        let outcomes = classify_goals(&[child, old]);
        assert_eq!(outcomes.len(), 1);
        assert_eq!(
            outcomes[0].1,
            GoalOutcome::BlockedOnReview {
                on: vec!["old".to_string()]
            }
        );
        assert_eq!(
            run_verdict(&outcomes, Some(false)),
            RunVerdict::AwaitingReview
        );
    }

    #[test]
    fn run_outcome_no_goals_is_success() {
        assert_eq!(run_verdict(&[], Some(false)), RunVerdict::Success);
    }

    /// N5 (B0 run 2026-09-29): one goal with three attempts is one goal; each
    /// attempt is listed under it; the correct change stranded on its branch
    /// is named with branch, sha and diffstat.
    #[test]
    fn run_outcome_one_goal_with_three_attempts_and_a_stranded_change() {
        use permagent::agents::platform_extensions::orchestrator::{RunEndAttempt, StrandedChange};
        let mut goal = fact("01a0ebbf-goal", GoalState::Failed);
        goal.last_error = Some(
            "attempt cap exhausted (3/3 attempts); last error: -32603: Subagent runtime \
             cancelled"
                .to_string(),
        );
        goal.attempts = vec![
            RunEndAttempt {
                session_id: "20260929_2".to_string(),
                ended: "stalled: stopped at a progress check".to_string(),
            },
            RunEndAttempt {
                session_id: "20260929_3".to_string(),
                ended: "stalled: stopped at a progress check".to_string(),
            },
            RunEndAttempt {
                session_id: "20260929_4".to_string(),
                ended: "worker_failed: failed \u{2014} stopped by the drain: local-stall rule"
                    .to_string(),
            },
        ];
        goal.stranded_change = Some(StrandedChange {
            branch: "goal/20260929_4".to_string(),
            commit: "7a43ee7".to_string(),
            files: 2,
            insertions: 14,
            deletions: 3,
        });
        let facts = vec![goal];
        let outcomes = classify_goals(&facts);
        assert_eq!(outcomes.len(), 1, "one goal, however many attempts");

        let lines = goal_report_lines(&facts[0], &outcomes[0].1);
        assert!(
            lines[0].starts_with("goal 01a0ebbf-goal: failed"),
            "{lines:?}"
        );
        assert_eq!(
            lines[1],
            "  attempt 1/3 (20260929_2): stalled: stopped at a progress check"
        );
        assert!(lines[3].starts_with("  attempt 3/3 (20260929_4): worker_failed"));
        assert!(lines[3].contains("stopped by the drain"));
        assert_eq!(
            lines[4],
            "  a change exists on goal/20260929_4 @ 7a43ee7 (2 files, +14 \u{2212}3) that was \
             not landed: attempt cap exhausted (3/3 attempts); last error: -32603: Subagent \
             runtime cancelled"
        );
        assert_eq!(lines.len(), 5);
        assert_eq!(
            run_count_line(&facts, &outcomes),
            "1 goal (3 attempts): 1 failed"
        );

        // A landed goal names no stranded change.
        let mut landed = fact("l", GoalState::Complete);
        landed.landed_commit = Some("abcdef0123".to_string());
        landed.stranded_change = facts[0].stranded_change.clone();
        let landed_outcomes = classify_goals(std::slice::from_ref(&landed));
        assert_eq!(goal_report_lines(&landed, &landed_outcomes[0].1).len(), 1);
    }

    /// Lane Q3 (user run 2026-09-29): leaving an interactive session with a
    /// running worker prints which goal, what was saved and where, and how it
    /// resumes.
    #[test]
    fn lane_q3_cancel_summary_names_the_save_and_the_resume() {
        use permagent::agents::platform_extensions::orchestrator::StrandedChange;
        let report = CancelledGoalReport {
            card_id: "01a0ed42-ded4-7661-ac8d-17074d0e0439".to_string(),
            title: "Implement UTM instrumentation".to_string(),
            worker_session_id: Some("20260929_7".to_string()),
            state: GoalState::Failed,
            branch: Some("goal/20260929_7".to_string()),
            saved: Some(StrandedChange {
                branch: "goal/20260929_7".to_string(),
                commit: "3f2a1b9c0".to_string(),
                files: 1,
                insertions: 40,
                deletions: 0,
            }),
            decision_id: Some("dec-7".to_string()),
            held_back: false,
            still_settling: false,
        };
        let lines = cancel_summary_lines(std::slice::from_ref(&report));
        assert_eq!(lines[0], "Stopped 1 running goal before exit:");
        assert_eq!(
            lines[1],
            "  goal 01a0ed42-ded4-7661-ac8d-17074d0e0439 \u{201c}Implement UTM \
             instrumentation\u{201d}: saved on goal/20260929_7 @ 3f2a1b9c0 (1 file); parked \
             (decision dec-7)"
        );
        assert!(
            lines[2].contains("approve decision dec-7")
                && lines[2].contains("continues from goal/20260929_7 @ 3f2a1b9c0"),
            "{}",
            lines[2]
        );
        assert_eq!(lines.len(), 3);

        // Nothing to save yet: said so, never "saved".
        let mut empty = report.clone();
        empty.saved = None;
        let lines = cancel_summary_lines(&[empty]);
        assert!(
            lines[1].contains("no work to save yet (goal/20260929_7 holds nothing new)"),
            "{}",
            lines[1]
        );
        assert!(!lines[1].contains("saved on"), "{}", lines[1]);

        // No running goals: no block at all.
        assert!(cancel_summary_lines(&[]).is_empty());
        assert_eq!(background_workers_line(0), None);
        assert!(background_workers_line(1)
            .unwrap()
            .starts_with("1 dispatched goal is still running in the background"));
    }

    fn sample_refusal(
        class: permagent::providers::refusal::RefusalClass,
    ) -> permagent::providers::refusal::ProviderRefusal {
        permagent::providers::refusal::ProviderRefusal {
            class,
            provider: "acme".to_string(),
            model: "m-1".to_string(),
            role: "coordinator".to_string(),
        }
    }

    /// W2: a terminal refusal has its own exit code, replaces the turn's
    /// generic failure, and leaves a run without one untouched.
    #[test]
    fn w2_provider_refusal_has_its_own_exit_code_and_replaces_the_generic_failure() {
        use permagent::providers::refusal::RefusalClass;
        assert_eq!(PROVIDER_REFUSED_EXIT_CODE, 4);
        assert_ne!(PROVIDER_REFUSED_EXIT_CODE, AWAITING_REVIEW_EXIT_CODE);
        let generic = Err(anyhow::anyhow!(
            "headless agent turn ended with failed outcome"
        ));
        let result = with_provider_refusal(generic, Some(sample_refusal(RefusalClass::Billing)));
        assert_eq!(
            provider_refused_exit_code(&result),
            Some(PROVIDER_REFUSED_EXIT_CODE)
        );
        let text = result.unwrap_err().to_string();
        assert!(text.starts_with("provider_refused_billing:"), "{text}");
        assert!(
            text.contains("acme") && text.contains("coordinator"),
            "{text}"
        );

        assert_eq!(
            provider_refused_exit_code(&with_provider_refusal(Ok(()), None)),
            None
        );
        // A run that succeeded anyway, or awaits review, keeps its outcome.
        let refusal = Some(sample_refusal(RefusalClass::Auth));
        assert!(with_provider_refusal(Ok(()), refusal.clone()).is_ok());
        let awaiting = Err(anyhow::Error::new(HeadlessAwaitingReview {
            summary: "1 goal".to_string(),
        }));
        assert_eq!(
            awaiting_review_exit_code(&with_provider_refusal(awaiting, refusal)),
            Some(AWAITING_REVIEW_EXIT_CODE)
        );
        let failed = with_provider_refusal(Err(anyhow::anyhow!("goal failed")), None);
        assert_eq!(provider_refused_exit_code(&failed), None);
        assert_eq!(awaiting_review_exit_code(&failed), None);
    }
}
