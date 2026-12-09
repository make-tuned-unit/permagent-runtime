//! X3 + X4 wiring (DAG X): landing by the deterministic acceptance filter.
//!
//! A child of `orchestrator` so it can use the review, landing and
//! send-back machinery that module keeps private. Only `filters` mode
//! (`PERMAGENT_ACCEPTANCE_MODE`, the default) reaches this code; `legacy`
//! never calls it and every reviewer-veto path stays as it was.
//!
//! One candidate is one attempt's committed tip. When an attempt ends with
//! one (the worker said done, a stalled or turn-capped attempt's checkpoint
//! was verified or could not be, an escalated attempt) the goal arrives here
//! from [`settle_by_filter`] (goal in Review, `approve_review` open) or
//! [`salvage_by_filter`] (goal still InProgress). Both do the same thing:
//!
//! 1. evaluate the filters on the candidate ([`evaluate_candidate`]) and write
//!    the result on its candidate-log entry (`acceptance`);
//! 2. evaluate the earlier attempt tips that have no result yet;
//! 3. when no candidate passed and this one is `Unverified`, take ONE reviewer
//!    round for a score (the reviewer never gates: approve = 1, uncertain =
//!    0.5, request_changes = 0, and its findings are stored as information);
//! 4. apply the pure landing rule
//!    (`permagent_eval::landing::acceptance_landing_decision`, the same
//!    function the eval replay calls): land the best non-failing candidate,
//!    spend the one escalated attempt on a low-scored `Unverified` one, or
//!    re-dispatch / park a candidate that failed its filters.
//!
//! Lane N (`PERMAGENT_BEST_OF=2`): a goal may have a second, independent
//! partner attempt (`best_of_attempts`). `plan_landing` then waits for it (or
//! stops it when this attempt is accepted outright) and, when two candidates
//! tie at the top of the landing order, asks the selector
//! (`permagent_eval::selector`) to break the tie before the unchanged landing
//! rule runs. With `PERMAGENT_BEST_OF=1` none of that code is reached.

use super::*;

use crate::agents::platform_extensions::best_of_attempts::{self as bo, Attempt};
use permagent_eval::selector as sel;

use crate::agents::platform_extensions::acceptance_filter::{
    self as filter, AcceptanceInput, AcceptanceVerdict,
};
use crate::agents::platform_extensions::acceptance_landing::{
    self as al, CandidateAcceptance, LandingBasis, LandingDecision, LandingTier, WithholdReason,
    ACCEPTANCE_ENTRY_KEY, ACCEPTANCE_ESCALATION_METADATA_KEY, ACCEPTANCE_LANDING_METADATA_KEY,
};
use crate::agents::platform_extensions::baseline_tests;
use crate::agents::platform_extensions::change_consumers;

/// The candidate that just ended, with what the filters read.
struct Current {
    session: Option<String>,
    tip: String,
    /// A checkout of the tip (the attempt's worktree).
    dir: std::path::PathBuf,
    diff: String,
    /// The worker's own bound verification, when it has one (Review stage).
    verification: Option<GoalReviewVerification>,
    /// What the salvage hand-off already said about the missing verification.
    note: String,
}

/// The candidate the landing rule picked.
struct Chosen {
    native_binding: Option<crate::goal_candidates::NativeReviewBinding>,
    tip: String,
    session: Option<String>,
    dir: std::path::PathBuf,
    acceptance: CandidateAcceptance,
    /// Lane N: the selector rule that broke a tie in this candidate's favour
    /// (`agreement`, `cross_reproducer`, `pairwise_review`) or, from lane R3,
    /// `minimal_diff` (the smaller normalised diff); `None` when the
    /// ordinary landing order chose it.
    selector: Option<&'static str>,
}

/// What the landing rule decided for the goal.
enum Plan {
    Land {
        chosen: Chosen,
        basis: LandingBasis,
    },
    Escalate {
        chosen: Chosen,
    },
    /// User ruling 2026-10-19: the best candidate is `Unverified` and may not land:
    /// it has no reviewer score, or a reviewer scored it below the bar with
    /// no escalated attempt left. Nothing lands; the caller parks it or sends
    /// it back with [`al::withheld_reason`].
    Withheld {
        chosen: Chosen,
        why: WithholdReason,
    },
    /// Every candidate failed its filters; the newest one's record.
    Failed {
        acceptance: CandidateAcceptance,
    },
}

async fn fresh_card(pool: &sqlx::Pool<sqlx::Sqlite>, card_id: &str) -> Option<cards::Card> {
    cards::get_card(pool, card_id).await.ok().flatten()
}

fn short(sha: &str) -> &str {
    sha.get(..7).unwrap_or(sha)
}

// ── facts ───────────────────────────────────────────────────────────────────

/// Whether the attempt that made `tip` built / imported: a genuine verify pass
/// in its transcript is `Some(true)`; a logged code failure that never passed
/// is `Some(false)`; anything else (a vacuous pass, an environment block, no
/// check at all) is not evidenced. Only the current attempt records the
/// verification receipts, exactly as the legacy gate did.
async fn builds_fact(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card: &cards::Card,
    session: Option<&str>,
    tip: &str,
    record_receipts: bool,
) -> Option<bool> {
    let evidence = match session {
        Some(sid) if record_receipts => session_verify_evidence(pool, Some(sid)).await,
        Some(sid) => {
            let contents = session_message_contents(pool, sid).await;
            let scan = scan_verify_evidence(&contents);

            scan.evidence
        }
        None => VerifyEvidence::None,
    };
    if evidence.is_genuine() {
        return Some(true);
    }
    let entry = card
        .metadata_json
        .get("candidate_log")
        .and_then(|v| v.as_array())
        .and_then(|entries| {
            entries
                .iter()
                .rev()
                .find(|e| e.get("tip").and_then(|t| t.as_str()) == Some(tip))
        });
    // A verify that FAILED on the code is not a build fact (b15
    // pytest-10051: a correct candidate's own check failed and the filter
    // read that as "does not build"). Failing tests are filter (b)'s and the
    // escalation trigger's business; here only a genuine pass is evidence.
    let _ = entry.and_then(|e| e.get("verify"));
    None
}

/// Every `(session, tip)` the goal recorded, oldest first: the candidate log
/// and the attempt tips.
fn recorded_session_tips(card: &cards::Card) -> Vec<(String, String)> {
    let mut tips: Vec<(String, String)> = al::candidates_from_log(&card.metadata_json)
        .into_iter()
        .filter_map(|c| Some((c.session?, c.tip)))
        .collect();
    for tip in attempt_tips_from_meta(&card.metadata_json) {
        if !tips
            .iter()
            .any(|(s, t)| *s == tip.session_id && *t == tip.commit)
        {
            tips.push((tip.session_id, tip.commit));
        }
    }
    tips
}

/// One session's shell commands with the epoch second of each request. `None`
/// when the session has no transcript. A database without `created_timestamp`
/// still yields the commands, untimed.
async fn timed_session_commands(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    session_id: &str,
) -> Result<Option<Vec<permagent_eval::acceptance::TimedCommand>>, ()> {
    use permagent_eval::acceptance::TimedCommand;
    let timed: Result<Vec<(String, String, Option<i64>)>, _> = sqlx::query_as(
        "SELECT role, content_json, created_timestamp FROM messages WHERE session_id = ? \
         ORDER BY id",
    )
    .bind(session_id)
    .fetch_all(pool)
    .await;
    let rows: Vec<(String, serde_json::Value, Option<i64>)> = match timed {
        Ok(rows) => rows
            .into_iter()
            .map(|(role, content, at)| {
                (
                    role,
                    serde_json::from_str(&content).unwrap_or(serde_json::Value::Null),
                    at,
                )
            })
            .collect(),
        Err(_) => {
            match super::super::dispatch_brief::load_transcript_rows(pool, session_id).await {
                Ok(rows) => rows
                    .into_iter()
                    .map(|(role, content)| (role, content, None))
                    .collect(),
                Err(_) => return Err(()),
            }
        }
    };
    let nested_commands =
        match crate::agents::nested_tool_evidence::load_shell_commands(pool, session_id).await {
            Ok(commands) => commands,
            Err(error) => {
                tracing::warn!(
                    session_id,
                    "nested command history could not be loaded for acceptance: {error}"
                );
                return Err(());
            }
        };
    if rows.is_empty() && nested_commands.is_empty() {
        return Ok(None);
    }
    let mut commands = nested_commands;
    for (role, content, at) in rows {
        if let Some(found) = al::shell_commands_from_rows(&[(role, content)]) {
            commands.extend(
                found
                    .into_iter()
                    .map(|command| TimedCommand { at, command }),
            );
        }
    }
    Ok(Some(commands))
}

/// The shell commands CAUSALLY upstream of `tip` (ruling 15, Fable
/// 2026-10-02): those of the session that produced the tip and of the
/// sessions whose tips it was continued from, up to the tip's commit time. A
/// later attempt's reads taint that attempt's own tip, never an earlier one.
/// b19 (psf__requests-1142): the old rule pooled every session up to the
/// current one, and an escalated attempt's answer-key grep rejected the first
/// attempt's correct commit that the eval replay accepted. `session` is the
/// attempt that just ended, used only when the tip is not on record (a fresh
/// tip is its own producer). `dir` is any checkout holding the tip, for
/// ancestry and the commit time. `None` when no transcript is on record.
pub(super) async fn transcript_commands(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card: &cards::Card,
    session: Option<&str>,
    tip: &str,
    dir: Option<&std::path::Path>,
) -> Option<Vec<String>> {
    let tips = recorded_session_tips(card);
    let current = card
        .metadata_json
        .get("worker_session_id")
        .and_then(|v| v.as_str());
    // The earliest session that recorded this commit made it (a zero-progress
    // continuation records its base again under its own session).
    let producer = tips
        .iter()
        .find(|(_, t)| t == tip)
        .map(|(s, _)| s.clone())
        .or_else(|| session.map(str::to_string))
        .or_else(|| current.map(str::to_string))?;
    let mut ancestors: Vec<String> = Vec::new();
    let mut commit_time: Option<i64> = None;
    if let Some(dir) = dir {
        for (other_session, other) in &tips {
            if *other_session == producer || other == tip || ancestors.contains(other) {
                continue;
            }
            let reaches =
                git_in_worktree(dir, &["merge-base", "--is-ancestor", other.as_str(), tip])
                    .await
                    .is_ok();
            if reaches {
                ancestors.push(other.clone());
            }
        }
        commit_time = git_in_worktree(dir, &["show", "-s", "--format=%ct", tip])
            .await
            .ok()
            .and_then(|t| t.trim().parse::<i64>().ok());
    }
    let mut sessions =
        permagent_eval::acceptance::causal_sessions(&producer, tip, &tips, |a, _| {
            ancestors.iter().any(|x| x == a)
        });
    // The continuation's recorded base, when git cannot be asked.
    if dir.is_none() && Some(producer.as_str()) == current {
        if let Some(prior) = card
            .metadata_json
            .pointer("/redispatch_continued_from/prior_worker_session_id")
            .and_then(|v| v.as_str())
        {
            if !sessions.iter().any(|s| s == prior) {
                sessions.insert(0, prior.to_string());
            }
        }
    }
    let mut timed: Option<Vec<permagent_eval::acceptance::TimedCommand>> = None;
    for sid in &sessions {
        match timed_session_commands(pool, sid).await {
            Ok(Some(found)) => timed.get_or_insert_with(Vec::new).extend(found),
            Ok(None) => {}
            Err(()) => return None,
        }
    }
    timed.map(|t| permagent_eval::acceptance::causal_commands(&t, commit_time))
}

/// Run the five deterministic filters on one candidate. Reads git (the diff
/// was measured by the caller), re-runs the X1 baseline command on the
/// candidate's tree for the after-change failing set, and reads the worker
/// transcripts for history reads. Never asks a model.
#[allow(clippy::too_many_arguments)]
async fn evaluate_candidate(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card: &cards::Card,
    diff: &str,
    test_dir: Option<&std::path::Path>,
    session: Option<&str>,
    tip: &str,
    is_current: bool,
    verification: Option<&super::super::developer::verify::VerificationRecord>,
    git_dir: Option<&std::path::Path>,
    reproducer_override: Option<filter::ReproducerEvidence>,
) -> AcceptanceVerdict {
    let mut baseline_record =
        baseline_tests::BaselineTests::from_card_metadata(&card.metadata_json);
    let mut after = match (baseline_record.as_ref(), test_dir) {
        (Some(record), Some(dir)) if record.is_ok() => Some(
            baseline_tests::run_recorded_on_candidate(
                dir,
                record,
                baseline_tests::BASELINE_TIME_BOX_SECS,
            )
            .await,
        ),
        _ => None,
    };
    // H5: the JS/TS tests the candidate touched, on its final tree against the
    // goal's base. Folded into the same evidence the X1/T2 check feeds.
    let seed = card
        .metadata_json
        .pointer("/dispatch_evidence/baseline_commit")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let (Some(dir), Some(seed)) = (test_dir, seed) {
        let changed = al::changed_paths_from_diff(diff);
        if let Some(js) = baseline_tests::js_touched_on_candidate(dir, seed, &changed).await {
            (baseline_record, after) = baseline_tests::fold_js_touched(baseline_record, after, js);
        }
    }
    let after_failing = match after {
        Some(after) if after.is_ok() => {
            // Lane T2c: keep the candidate's touched-file run on the card so
            // the escalated brief can quote the test it newly broke.
            if !baseline_tests::store_candidate_touched(pool, &card.id, &after).await {
                tracing::warn!(target: "acceptance", "could not store the touched-file run");
            }
            Some(after.failing_ids)
        }
        _ => None,
    };
    // Lane N: a best-of partner's tip is judged against the reproducer run AT
    // that tip (`reproduce_step::passes_at`), which the caller supplies; the
    // goal-level record belongs to the primary attempt.
    let reproducer = if let Some(evidence) = reproducer_override {
        evidence
    } else if is_current {
        let candidate_hash = if let Some(dir) = test_dir {
            if head_matches_tip(dir, tip).await
                && git_in_worktree(dir, &["diff", "--quiet", "HEAD", "--"])
                    .await
                    .is_ok()
            {
                super::super::developer::issue_observable::reproducer_candidate_hash(dir)
            } else {
                None
            }
        } else {
            None
        };
        filter::reproducer_evidence_at_candidate(
            super::super::developer::issue_observable::issue_reproducer_for_candidate(
                &card.id,
                candidate_hash.as_deref(),
            )
            .as_ref(),
            candidate_hash.as_deref(),
        )
    } else {
        filter::ReproducerEvidence::Absent
    };
    let input = AcceptanceInput {
        diff: diff.to_string(),
        changed_paths: al::changed_paths_from_diff(diff),
        applies: Some(!diff.trim().is_empty()),
        builds: builds_fact(pool, card, session, tip, is_current).await,
        after_failing,
        baseline: filter::baseline_evidence(baseline_record.as_ref()),
        reproducer,
        definition_changed: filter::definition_changed(verification),
        transcript_commands: transcript_commands(pool, card, session, tip, git_dir).await,
        own_history: own_history(card, test_dir, tip).await,
    };
    // H2 (2026-11-06): the history-read rule is fatal only under benchmark
    // protocol; see `acceptance_landing::history_read_mode`.
    al::harness_acceptance_filter().evaluate(&input)
}

/// Test seam for production-path fixtures that need an earlier candidate's
/// real filter facts before the current candidate is evaluated.
#[cfg(test)]
pub(super) async fn evaluate_prior_candidate_for_test(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card: &cards::Card,
    diff: &str,
    dir: &std::path::Path,
    session: &str,
    tip: &str,
) -> AcceptanceVerdict {
    evaluate_candidate(
        pool,
        card,
        diff,
        Some(dir),
        Some(session),
        tip,
        false,
        None,
        Some(dir),
        None,
    )
    .await
}

/// The commits the candidate owns — the goal's seed and everything it made on
/// top of it — so a worker reading its own `git show <seed>:path` or
/// `git diff HEAD~1` is not a history read. b11 (astropy-14309): the input
/// left this at its default (no seed, no commits), so every revision argument
/// read as another branch's history.
pub(super) async fn own_history(
    card: &cards::Card,
    worktree: Option<&std::path::Path>,
    tip: &str,
) -> filter::OwnHistory {
    let seed = card
        .metadata_json
        .pointer("/dispatch_evidence/baseline_commit")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let mut shas: Vec<String> = seed.iter().cloned().collect();
    let mut seed_is_root = false;
    if let (Some(seed), Some(dir)) = (seed.as_deref(), worktree) {
        if let Ok(list) = git_in_worktree(dir, &["rev-list", &format!("{seed}..{tip}")]).await {
            shas.extend(
                list.lines()
                    .map(|l| l.trim().to_string())
                    .filter(|l| !l.is_empty()),
            );
        }
        // The history before the seed is the sandbox's own (its root is the
        // seed or the materializer's seed commit): nothing a git read could
        // leak. The rule itself is the eval crate's, shared with the replay.
        let roots: Vec<String> = git_in_worktree(dir, &["rev-list", "--max-parents=0", seed])
            .await
            .map(|out| {
                out.lines()
                    .map(|l| l.trim().to_string())
                    .filter(|l| !l.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        let root_subject = match roots.first() {
            Some(root) => git_in_worktree(dir, &["log", "-1", "--format=%s", root])
                .await
                .ok(),
            None => None,
        };
        seed_is_root = permagent_eval::acceptance::history_is_sandbox_own(
            seed,
            &roots,
            root_subject.as_deref(),
        );
    } else if !tip.trim().is_empty() {
        shas.push(tip.trim().to_string());
    }
    filter::OwnHistory {
        commits: shas.len().saturating_sub(1),
        shas,
        seed_is_root,
    }
}

/// G1: the `ExecutionCheck` step-journal line for one candidate's acceptance
/// record: `pass` / `fail` / `unverified`, the tier the deterministic filters
/// reached. No model is asked, so there is no provider, cost or call count.
/// A candidate whose record is rewritten (the issue critic lowering its score)
/// journals again, with the new tier. Pure.
fn execution_check_line(
    card_id: &str,
    session: Option<&str>,
    acceptance: &CandidateAcceptance,
) -> super::super::step_journal::StepRecord {
    use super::super::step_journal as sj;
    let outcome = match acceptance.tier() {
        LandingTier::Pass => sj::StepOutcome::Pass,
        LandingTier::Fail => sj::StepOutcome::Fail,
        LandingTier::Unverified => sj::StepOutcome::Unverified,
    };
    sj::StepRecord::new(sj::StepType::ExecutionCheck, outcome)
        .with_goal(card_id)
        .with_session(session)
        .with_role("acceptance_filter")
        .with_detail(&format!(
            "filters={} penalties={}",
            acceptance.facts.len(),
            acceptance.penalties.len()
        ))
        .with_score(acceptance.score)
}

/// Write one candidate's acceptance record on its candidate-log entry and
/// count it for the receipt.
async fn record_acceptance(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card_id: &str,
    session: Option<&str>,
    tip: &str,
    acceptance: &CandidateAcceptance,
    diff: &str,
) {
    al::record_judged(card_id, tip, acceptance.tier());
    super::super::step_journal::record(execution_check_line(card_id, session, acceptance));
    let mut update = serde_json::json!({
        "tip": tip,
        ACCEPTANCE_ENTRY_KEY: acceptance.to_value(),
    });
    // Lane R3: the size the minimal-diff tie-break reads back from the log.
    if let Some(lines) = sel::diff_changed_lines(diff) {
        update["diff_lines"] = serde_json::json!(lines);
    }
    record_candidate_log(pool, card_id, session, Some(tip), update).await;
}

/// Lane G: the sibling sites the candidate's diff did not touch, found by a
/// whole-word search at the tip and the tree-sitter data, written on its
/// candidate-log entry as `change_consumers`. Advisory: it never reaches a
/// filter or the landing rule, asks no model, and a candidate with nothing to
/// list leaves its entry as it was. The next attempt's brief quotes it.
async fn record_change_consumers(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card_id: &str,
    session: Option<&str>,
    tip: &str,
    dir: &std::path::Path,
    diff: &str,
) {
    let (dir_owned, tip_owned, diff_owned) = (dir.to_path_buf(), tip.to_string(), diff.to_string());
    let found = tokio::task::spawn_blocking(move || {
        change_consumers::compute(&dir_owned, &tip_owned, &diff_owned)
    })
    .await;
    let Some(value) = found
        .ok()
        .and_then(|found| change_consumers::log_value(&found))
    else {
        return;
    };
    let mut update = serde_json::json!({ "tip": tip });
    update[change_consumers::CHANGE_CONSUMERS_ENTRY_KEY] = value;
    record_candidate_log(pool, card_id, session, Some(tip), update).await;
}

// ── the reviewer as a score ─────────────────────────────────────────────────

/// One reviewer round's score and findings.
struct Scored {
    native_binding: Option<crate::goal_candidates::NativeReviewBinding>,
    score: Option<f64>,
    findings: Vec<String>,
    /// Step 2c: `findings` are a final UNCERTAIN's host-checked findings
    /// ([`CandidateAcceptance::findings_checked`]).
    findings_checked: bool,
}

/// Step 2c: the deciding (last) UNCERTAIN round's own findings that the host
/// checked and found supported (`uncertain_findings` on its review record),
/// or none. Only the deciding round counts: when the strongest reviewer to
/// look named no checkable problem, earlier rounds' findings do not earn the
/// repair round. Pure.
fn deciding_uncertain_findings(reviews: &[serde_json::Value]) -> Vec<String> {
    reviews
        .iter()
        .rev()
        .find(|review| review.get("outcome").and_then(|v| v.as_str()) == Some("uncertain"))
        .and_then(|review| review.get(super::UNCERTAIN_FINDINGS_KEY))
        .and_then(|v| v.as_array())
        .map(|lines| {
            lines
                .iter()
                .filter_map(|line| line.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
thread_local! {
    static SCORE_STUB: std::cell::RefCell<Option<(Option<f64>, Vec<String>)>> =
        const { std::cell::RefCell::new(None) };
    /// How many reviewer rounds the stub answered since it was installed.
    static SCORE_STUB_CALLS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Test-only: answer the reviewer round with `score` and `findings` on this
/// thread until the guard drops (no model is called).
#[cfg(test)]
pub(super) struct ScoreStub;

#[cfg(test)]
pub(super) fn stub_reviewer_score(score: Option<f64>, findings: Vec<String>) -> ScoreStub {
    SCORE_STUB.with(|stub| *stub.borrow_mut() = Some((score, findings)));
    SCORE_STUB_CALLS.with(|calls| calls.set(0));
    ScoreStub
}

/// Test-only: the reviewer rounds the stub has answered on this thread.
#[cfg(test)]
pub(super) fn reviewer_score_calls() -> u32 {
    SCORE_STUB_CALLS.with(|calls| calls.get())
}

#[cfg(test)]
impl Drop for ScoreStub {
    fn drop(&mut self) {
        SCORE_STUB.with(|stub| *stub.borrow_mut() = None);
    }
}

/// Pure: a candidate's soft score from its review rounds' labels (the last
/// scored round's) and whether the review approved. An approval label never
/// scores a review that did not approve (trial 8 follow-up, 2026-11-10): an
/// escalated APPROVE of an escalated REQUEST_CHANGES that no final adjudicator
/// confirmed is a disagreement, so it scores UNCERTAIN and cannot land.
fn review_run_score(labels: &[String], approved: bool) -> Option<f64> {
    match al::reviewer_score_from_labels(labels.iter().map(String::as_str)) {
        Some(score) if !approved && score >= al::REVIEW_SCORE_APPROVE => {
            Some(al::REVIEW_SCORE_UNCERTAIN)
        }
        Some(score) => Some(score),
        None => approved.then_some(al::REVIEW_SCORE_APPROVE),
    }
}

/// ONE reviewer round on the candidate, read as a soft score. It uses the
/// existing reviewer pick (the cheapest reviewer that clears the floor) with
/// the salvage-kind prompt, which has no uncertain-escalation, no
/// weak-evidence second opinion and no EBC re-check: those are gates, and
/// nothing here gates.
async fn score_candidate(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card: &cards::Card,
    current: &Current,
    acceptance: &CandidateAcceptance,
    auto_land_allowed: bool,
    calling_session_id: Option<&str>,
) -> Scored {
    #[cfg(test)]
    {
        if let Some((score, findings)) = SCORE_STUB.with(|stub| stub.borrow().clone()) {
            SCORE_STUB_CALLS.with(|calls| calls.set(calls.get() + 1));
            // A stubbed UNCERTAIN's findings count as host-checked when they
            // carry the host's mark, as the real ones do.
            let findings_checked = score == Some(al::REVIEW_SCORE_UNCERTAIN)
                && !findings.is_empty()
                && findings
                    .iter()
                    .all(|f| f.contains(crate::cost_router::review_gate::HOST_CHECK_MARK));
            return Scored {
                native_binding: None,
                score,
                findings,
                findings_checked,
            };
        }
    }
    let verified_with = current
        .verification
        .as_ref()
        .map(|v| format!("; the worker's own passing check: `{}`", v.command))
        .unwrap_or_default();
    let verify_note = format!(
        "the deterministic acceptance filters could not verify this change ({}){verified_with}{}",
        acceptance.reasons.join("; "),
        if current.note.is_empty() {
            String::new()
        } else {
            format!("; {}", current.note)
        }
    );
    let kind = GoalReviewKind::Salvage {
        verify_note: &verify_note,
    };
    let _review_guard = ReviewInFlight::begin(
        &card.id,
        reviewer_gate_total_budget(&kind, &card.metadata_json),
    );
    // The shared reviewer entry point returns an erased future, so salvage
    // and verified-review callers share the same bounded type boundary.
    let run = review_goal_diff_with_cross_family_reviewer(
        pool,
        card,
        &current.dir,
        current.diff.clone(),
        &kind,
        calling_session_id,
        GoalReviewTarget {
            reviewed_head: Some(current.tip.as_str()),
            auto_lands_on_approval: auto_land_allowed,
            weak_evidence_note: None,
            ebc_second_opinion_note: None,
            // The score round's prompt stays as it was before 6a001b5ac.
            behavior_evidence_rule: false,
            owner_review: None,
        },
    )
    .await;
    let labels: Vec<String> = run
        .reviews
        .iter()
        .filter_map(|round| round.get("outcome").and_then(|v| v.as_str()))
        .map(str::to_string)
        .collect();
    let approved = matches!(run.outcome, ReviewerGateOutcome::Approved { .. });
    let score = review_run_score(&labels, approved);
    let mut findings = review_findings_for_worker(&run.findings);
    if findings.is_empty() {
        if let ReviewerGateOutcome::Refused { reason } = &run.outcome {
            findings = review_findings_for_worker(std::slice::from_ref(reason));
        }
    }
    // Step 2c (user ruling 2026-11-09): a final UNCERTAIN carries the deciding
    // reviewer's own host-checked findings instead of the bare outcome line,
    // so the worker's one repair round can address them.
    let mut findings_checked = false;
    if score == Some(al::REVIEW_SCORE_UNCERTAIN) {
        let checked = deciding_uncertain_findings(&run.reviews);
        if !checked.is_empty() {
            findings = review_findings_for_worker(&checked);
            findings_checked = true;
        }
    }
    // G1: the score this round came to. Its cost is on the `Review` lines of
    // the rounds themselves (`obtain_reviewer_round`), not repeated here.
    super::super::step_journal::record(
        super::super::step_journal::StepRecord::new(
            super::super::step_journal::StepType::Score,
            super::super::step_journal::score_outcome(approved, score),
        )
        .with_goal(&card.id)
        .with_session(calling_session_id)
        .with_role("review")
        .with_detail("cost_on_review_rounds")
        .with_score(score),
    );
    // The rounds go on the candidate log as before, so the replay reads the
    // reviewer's verdict for this head.
    // r53 (2026-11-10): the ladder's escalation records too, so a failed
    // escalation reads on the log instead of leaving only the first round.
    let refusal = match &run.outcome {
        ReviewerGateOutcome::Refused { reason } | ReviewerGateOutcome::Unreachable { reason } => {
            Some(reason.clone())
        }
        _ => None,
    };
    let record = serde_json::json!({
        "reviewed_head": current.tip,
        "reviews": run.reviews,
        "outcome": if approved { "approved" } else { "scored" },
        "refusal": refusal,
        "escalation": run.escalation,
        "escalation_failed": run
            .extras
            .get(crate::cost_router::review_gate::ESCALATION_FAILED_KEY),
        "escalations": run.extras.get("escalations"),
        "recorded_at": chrono::Utc::now().to_rfc3339(),
    });
    if let Some((head, update)) = candidate_log_update_for_review(&record) {
        record_candidate_log(pool, &card.id, None, Some(head.as_str()), update).await;
    }
    Scored {
        native_binding: approved.then_some(run.native_binding).flatten(),
        score,
        findings,
        findings_checked,
    }
}

// ── the issue critic (lane C) ───────────────────────────────────────────────

/// Run the issue-reconstruction critic on the current candidate and record it
/// as `issue_critic` on the candidate log. When it flags the candidate and an
/// escalated attempt is available, the score drops one band and the
/// requirements it found missing go on the acceptance record, which the
/// escalation brief reads; with no attempt left the finding is only logged.
/// Two model calls at most, three candidates per goal, none for a tip it
/// already examined.
async fn critique_candidate(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card: &cards::Card,
    current: &Current,
    acceptance: &mut CandidateAcceptance,
    auto_land_allowed: bool,
    calling_session_id: Option<&str>,
) {
    use super::super::issue_critic as ic;
    if !ic::enabled()
        || acceptance.tier() != LandingTier::Unverified
        || current.diff.trim().is_empty()
        || ic::already_examined(&card.metadata_json, &current.tip)
        || !permagent_eval::critic_replay::within_goal_cap(ic::examined_count(&card.metadata_json))
    {
        return;
    }
    let issue = goal_task_contract_text(&card.metadata_json)
        .unwrap_or_else(|| format!("{}\n\n{}", card.title, card.description));
    let accounting = super::super::reproduce_step::pick_accounting_parent(
        current.session.as_deref(),
        calling_session_id,
    );
    let Some(mut record) = ic::critique(
        &issue,
        &current.diff,
        accounting.as_deref(),
        &card.id,
        &current.dir,
    )
    .await
    else {
        return;
    };
    let attempt_left = escalation_available(pool, card, auto_land_allowed).await;
    if ic::apply_effect(acceptance, &mut record, attempt_left) {
        tracing::info!(
            target: "permagentd::brain",
            goal_id = %card.id,
            tip = %short(&current.tip),
            uncovered = record.uncovered.len(),
            "the issue critic found requirements the change does not cover: score lowered one \
             band and the next attempt is briefed"
        );
        record_acceptance(
            pool,
            &card.id,
            current.session.as_deref(),
            &current.tip,
            acceptance,
            &current.diff,
        )
        .await;
    }
    let mut update = serde_json::json!({ "tip": current.tip });
    update[ic::ISSUE_CRITIC_ENTRY_KEY] = record.to_value();
    record_candidate_log(
        pool,
        &card.id,
        current.session.as_deref(),
        Some(current.tip.as_str()),
        update,
    )
    .await;
}

// ── the plan ────────────────────────────────────────────────────────────────

/// Whether one more (escalated) attempt can still be made for the goal:
/// headless, an escalation worker configured, never escalated before, and the
/// goal's budget, wall and dispatch allowance all have room.
async fn escalation_available(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card: &cards::Card,
    auto_land_allowed: bool,
) -> bool {
    if !auto_land_allowed {
        return false;
    }
    let meta = &card.metadata_json;
    if crate::cost_router::worker_escalation::escalation_worker().is_none() {
        return false;
    }
    if meta
        .get(crate::cost_router::worker_escalation::WORKER_ESCALATED_METADATA_KEY)
        .is_some_and(|v| !v.is_null())
    {
        return false;
    }
    if meta
        .get(al::ACCEPTANCE_ESCALATION_METADATA_KEY)
        .is_some_and(|v| !v.is_null())
    {
        return false;
    }
    redispatch_room(pool, card).await.is_ok()
}

/// A stable gate label plus the original refusal, for repair cost analysis.
#[derive(Debug, Clone)]
pub(super) struct RedispatchRefusal {
    pub(super) gate: &'static str,
    pub(super) reason: String,
}

impl RedispatchRefusal {
    fn new(gate: &'static str, reason: String) -> Self {
        Self { gate, reason }
    }
}

/// Whether the goal's budgets leave room for one more automatic dispatch.
pub(super) async fn redispatch_room(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card: &cards::Card,
) -> Result<(), String> {
    redispatch_room_diagnostic(pool, card)
        .await
        .map_err(|refusal| refusal.reason)
}

/// The same admission decision with its gate preserved, without parsing a
/// human-readable refusal or changing the order in which guards run.
pub(super) async fn redispatch_room_diagnostic(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card: &cards::Card,
) -> Result<(), RedispatchRefusal> {
    let meta = &card.metadata_json;
    let Some(config) = headless_dispatch_policy_config() else {
        return Err(RedispatchRefusal::new(
            "headless_policy_missing",
            "no headless dispatch policy is installed".to_string(),
        ));
    };
    match goal_transition::check_budget(pool, meta).await {
        Ok(Some(exhausted)) => {
            return Err(RedispatchRefusal::new(
                exhausted.gate_label(),
                format!("the goal budget is exhausted: {}", exhausted.describe()),
            ));
        }
        Ok(None) => {}
        Err(e) => {
            return Err(RedispatchRefusal::new(
                "budget_read_failed",
                format!("the budget could not be read ({e})"),
            ));
        }
    }
    if let Some(refusal) = wall_budget_exhausted_refusal(meta) {
        return Err(RedispatchRefusal::new(
            "wall_budget_refused",
            format!(
                "the wall budget refuses another attempt: {}",
                refusal.reason
            ),
        ));
    }
    continuation_wall_room(meta, chrono::Utc::now())
        .map_err(|reason| RedispatchRefusal::new("continuation_wall_room", reason))?;
    headless_dispatch_allowance_with_spare(
        meta,
        &headless_dispatch_budget_for(&config.coordinator_session_id),
    )
    .map_err(|reason| RedispatchRefusal::new("dispatch_allowance", reason))
}

/// A checkout that holds `session`'s tip: its own worktree when it still
/// exists, else `fallback` (any worktree of the repository reads the commit).
async fn dir_for_tip(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card: &cards::Card,
    session: Option<&str>,
    fallback: &std::path::Path,
) -> std::path::PathBuf {
    if let Some(sid) = session {
        if let Ok(Some((_baseline, worktree))) =
            resolve_own_attempt_worktree(pool, card, Some(sid)).await
        {
            let path = std::path::PathBuf::from(worktree);
            if path.is_dir() {
                return path;
            }
        }
    }
    fallback.to_path_buf()
}

/// Whether `dir`'s `HEAD` is exactly `tip` (both resolved to full SHAs).
async fn head_matches_tip(dir: &std::path::Path, tip: &str) -> bool {
    let head = git_in_worktree(dir, &["rev-parse", "HEAD"]).await.ok();
    let want = git_in_worktree(dir, &["rev-parse", tip]).await.ok();
    match (head, want) {
        (Some(h), Some(w)) => h == w,
        _ => false,
    }
}

/// An owned, invocation-local checkout. Dropping it unregisters the worktree
/// before removing its temporary parent, including on early return/cancellation.
/// Never prune other worktrees or reuse a checkout another selector can mutate.
struct SelectorScratch {
    repo_root: std::path::PathBuf,
    dir: std::path::PathBuf,
    _temp: tempfile::TempDir,
}

impl Drop for SelectorScratch {
    fn drop(&mut self) {
        remove_selector_scratch(&self.repo_root, &self.dir);
    }
}

/// Drop cannot await: remove only this owned worktree, then TempDir removes any
/// leftover files. In particular, do not run repository-wide `worktree prune`.
fn remove_selector_scratch(repo_root: &std::path::Path, dest: &std::path::Path) {
    let result = std::process::Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["worktree", "remove", "--force"])
        .arg(dest)
        .stdin(std::process::Stdio::null())
        .output();
    if !result.as_ref().is_ok_and(|out| out.status.success()) && dest.exists() {
        tracing::warn!(
            target: "permagentd::brain",
            path = %dest.display(),
            "selector: could not unregister scratch worktree; temporary files will be removed"
        );
    }
}

/// Materialise the exact candidate commit outside the goal worktree (Astra
/// review 2026-10-07). Even a matching HEAD can have dirty files, and a
/// reproducer can write files, so execution never borrows a live checkout.
async fn dir_bound_to_tip(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card: &cards::Card,
    session: Option<&str>,
    tip: &str,
    fallback: &std::path::Path,
) -> Option<(SelectorScratch, String)> {
    let dir = dir_for_tip(pool, card, session, fallback).await;
    let sha = git_in_worktree(
        &dir,
        &["rev-parse", "--verify", &format!("{tip}^{{commit}}")],
    )
    .await
    .ok()?;
    let repo_root = git_in_worktree(&dir, &["rev-parse", "--show-toplevel"])
        .await
        .map(std::path::PathBuf::from)
        .ok()?;
    // A caller can configure TMPDIR inside a checkout. Refuse that location
    // before creating anything visible to a goal/trunk status check.
    let temp_root = std::env::temp_dir();
    if git_in_worktree(&temp_root, &["rev-parse", "--show-toplevel"])
        .await
        .is_ok()
    {
        tracing::warn!(
            target: "permagentd::brain",
            goal_id = %card.id,
            "selector: temporary directory is inside a repository; skipping bound checkout"
        );
        return None;
    }
    let temp = tempfile::Builder::new()
        .prefix("permagent-selector-")
        .tempdir_in(&temp_root)
        .ok()?;
    let scratch = SelectorScratch {
        repo_root,
        dir: temp.path().join("checkout"),
        _temp: temp,
    };
    let dest = scratch.dir.to_string_lossy().into_owned();
    if let Err(why) = git_in_worktree(
        &scratch.repo_root,
        &["worktree", "add", "--detach", &dest, &sha],
    )
    .await
    {
        tracing::warn!(
            target: "permagentd::brain",
            goal_id = %card.id,
            tip = %short(&sha),
            "selector: detached checkout failed; refusing to rank on an unbound tree: {why}"
        );
        return None;
    }
    if !head_matches_tip(&scratch.dir, &sha).await {
        return None;
    }
    tracing::info!(
        target: "permagentd::brain",
        goal_id = %card.id,
        tip = %short(&sha),
        path = %scratch.dir.display(),
        "selector: materialised a detached checkout for candidate execution"
    );
    Some((scratch, sha))
}

// ── best of N: the selector (lane N, DAG X ruling 16) ───────────────────────

/// When the issue exceeds this size the pairwise prompt is clipped, after a
/// log line records the full length (Astra review 2026-10-07).
const PAIRWISE_ISSUE_PROMPT_MAX_CHARS: usize = 200_000;

/// Longest diff the pairwise reviewer is shown, per candidate (chars).
const PAIRWISE_DIFF_MAX_CHARS: usize = 14_000;

const PAIRWISE_SYSTEM_PROMPT: &str = "You compare two candidate changes that each claim to fix \
the same reported software issue. At most one of them may be right. First reason step by step, \
briefly: what exactly the issue requires (the expected behaviour, its edge cases, and how the \
project's maintainers would most likely test the fix), then check each candidate against that, \
including where in the code it makes the change. Prefer the change that produces the expected \
behaviour where the maintainers would test it; then the one that does not break neighbouring \
behaviour; then the smaller and clearer one. Do not prefer a change for being longer or for \
appearing first or second. End your reply with one final line of strict JSON and nothing after \
it: {\"winner\": \"A\" or \"B\" or \"tie\", \"confidence\": a number from 0 to 1, \
\"reason\": \"one or two sentences\"}.";

/// Pure: only the source hunks of a unified diff (test, doc and changelog
/// files dropped), so the comparison is about the fix itself.
fn source_hunks_only(diff: &str) -> String {
    let is_noise = |path: &str| {
        let lower = path.to_ascii_lowercase();
        lower.starts_with("tests/")
            || lower.starts_with("testing/")
            || lower.contains("/tests/")
            || lower.starts_with("doc/")
            || lower.starts_with("docs/")
            || lower.ends_with(".rst")
            || lower.ends_with(".md")
            || lower.contains("changelog")
            || lower.starts_with("changes")
            || lower
                .rsplit('/')
                .next()
                .is_some_and(|f| f.starts_with("test_"))
    };
    let mut out = String::new();
    let mut keep = true;
    for line in diff.split_inclusive('\n') {
        if let Some(rest) = line.strip_prefix("diff --git a/") {
            let path = rest.split_whitespace().next().unwrap_or("");
            keep = !is_noise(path);
        }
        if keep {
            out.push_str(line);
        }
    }
    if out.trim().is_empty() {
        diff.to_string()
    } else {
        out
    }
}

fn clip_for_prompt(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut clipped: String = text.chars().take(max).collect();
    clipped.push_str("\n[... cut ...]");
    clipped
}

fn issue_for_pairwise(card: &cards::Card) -> String {
    let issue = goal_task_contract_text(&card.metadata_json)
        .unwrap_or_else(|| format!("{}\n\n{}", card.title, card.description));
    let chars = issue.chars().count();
    if chars > PAIRWISE_ISSUE_PROMPT_MAX_CHARS {
        tracing::info!(
            target: "permagentd::brain",
            goal_id = %card.id,
            issue_chars = chars,
            kept = PAIRWISE_ISSUE_PROMPT_MAX_CHARS,
            "pairwise review: issue text truncated for the prompt (full text is on the card)"
        );
        clip_for_prompt(&issue, PAIRWISE_ISSUE_PROMPT_MAX_CHARS)
    } else {
        issue
    }
}

/// Pure: the pairwise reviewer's prompt for the issue and two diffs.
fn pairwise_prompt(issue: &str, diff_a: &str, diff_b: &str) -> String {
    format!(
        "ISSUE:\n{}\n\nCANDIDATE A (diff):\n{}\n\nCANDIDATE B (diff):\n{}\n",
        issue,
        clip_for_prompt(&source_hunks_only(diff_a), PAIRWISE_DIFF_MAX_CHARS),
        clip_for_prompt(&source_hunks_only(diff_b), PAIRWISE_DIFF_MAX_CHARS),
    )
}

#[cfg(test)]
thread_local! {
    static PAIRWISE_STUB: std::cell::RefCell<
        Option<std::collections::VecDeque<Option<sel::PairwiseReply>>>,
    > = const { std::cell::RefCell::new(None) };
}

/// Test-only: answer the pairwise reviewer calls, in order, with `replies`
/// (`None` is an unusable reply) on this thread until the guard drops (no
/// model is called).
#[cfg(test)]
pub(super) struct PairwiseStub;

#[cfg(test)]
pub(super) fn stub_pairwise_replies(replies: Vec<Option<sel::PairwiseReply>>) -> PairwiseStub {
    PAIRWISE_STUB.with(|stub| *stub.borrow_mut() = Some(replies.into()));
    PairwiseStub
}

#[cfg(test)]
impl Drop for PairwiseStub {
    fn drop(&mut self) {
        PAIRWISE_STUB.with(|stub| *stub.borrow_mut() = None);
    }
}

/// One pairwise reviewer call: the configured reviewer role's model is shown
/// the issue and both diffs and asked which better fixes it. `None`: no
/// reviewer model is configured, the call failed, or the reply was not the
/// strict JSON asked for (an unusable reply is no verdict, never a tie).
async fn pairwise_reply(
    card: &cards::Card,
    accounting_parent: Option<&str>,
    dir: &std::path::Path,
    diff_a: &str,
    diff_b: &str,
) -> Option<sel::PairwiseReply> {
    #[cfg(test)]
    {
        let stubbed = PAIRWISE_STUB.with(|stub| {
            stub.borrow_mut()
                .as_mut()
                .map(|queue| queue.pop_front().flatten())
        });
        if let Some(reply) = stubbed {
            return reply;
        }
    }
    let role = crate::cost_router::role_model(crate::cost_router::WorkflowRole::Review)?;
    let issue = issue_for_pairwise(card);
    let prompt = pairwise_prompt(&issue, diff_a, diff_b);
    match super::super::reproduce_step::call_model(
        &role,
        PAIRWISE_SYSTEM_PROMPT,
        &prompt,
        accounting_parent,
        &card.id,
        dir,
    )
    .await
    {
        Ok(generation) => sel::parse_pairwise_reply(&generation.text),
        Err(why) => {
            tracing::warn!(
                target: "permagentd::brain",
                goal_id = %card.id,
                "the pairwise reviewer call failed: {why}"
            );
            None
        }
    }
}

/// One tied candidate: its log position, checkout and diff.
struct TiedView {
    index: usize,
    dir: std::path::PathBuf,
    diff: String,
    /// The commit cross-reproducer / pairwise execution is bound to.
    measured_sha: String,
    /// Kept alive through selection, cleaned before the caller can land.
    _scratch: SelectorScratch,
}

/// What the selector chose, and for `agreement` the reviewer score the winner
/// takes from an identical patch (`index` of the scored sibling, its score).
struct SelectorOutcome {
    selection: sel::Selection,
    agreed: Option<(usize, f64)>,
}

/// Break a tie at the top of the landing order (lane N). `landing` is parallel
/// to `candidates`; on a selection the tied candidates it did not choose are
/// taken out of `landing` (see [`sel::exclude_unselected`]), so the unchanged
/// landing rule then lands the chosen one. Every fact the selector read, and
/// the rule that decided, goes on the candidate log so the replay can score
/// the selector offline: `diff_signature` and `cross_reproducer` on each tied
/// entry, `pairwise` on the first-shown one, `selector` on the chosen one.
///
/// Rules, in order: agreement of the normalised diffs; the goal's validated
/// reproducer run at each tied tip (bound to that tip's SHA); pairwise review
/// over every distinct normalised patch (round-robin pairs), each comparison
/// asked twice with the order swapped. Nothing selects: the old rule decides.
/// The caller gives the winner reviewer evidence of its own
/// ([`give_winner_reviewer_evidence`]) before the landing rule runs.
async fn apply_selector(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card: &cards::Card,
    current: &Current,
    candidates: &[al::LogCandidate],
    landing: &mut [al::LandingCandidate],
    calling_session_id: Option<&str>,
) -> Option<SelectorOutcome> {
    let tied = sel::tied_at_top(landing);
    if tied.len() < 2 {
        return None;
    }
    let context = goal_diff_context(pool, card, &current.dir, false).await;
    let mut views: Vec<TiedView> = Vec::new();
    for &index in &tied {
        let entry = &candidates[index];
        let session = if entry.tip == current.tip {
            current.session.as_deref()
        } else {
            entry.session.as_deref()
        };
        let Some((scratch, measured_sha)) =
            dir_bound_to_tip(pool, card, session, &entry.tip, &current.dir).await
        else {
            continue;
        };
        let dir = scratch.dir.clone();
        let Some((diff, _source)) = measure_goal_diff_at(
            &dir,
            &measured_sha,
            context.trunk_tip.as_deref(),
            context.baseline.as_deref(),
        )
        .await
        else {
            continue;
        };
        views.push(TiedView {
            index,
            dir,
            diff,
            measured_sha,
            _scratch: scratch,
        });
    }
    if views.len() < 2 {
        return None;
    }
    let log = |index: usize, update: serde_json::Value| {
        let entry = &candidates[index];
        let (session, tip) = (entry.session.clone(), entry.tip.clone());
        async move {
            record_candidate_log(
                pool,
                &card.id,
                session.as_deref(),
                Some(tip.as_str()),
                update,
            )
            .await;
        }
    };

    // (a) agreement of the normalised diffs.
    let mut facts = vec![sel::SelectorFacts::default(); landing.len()];
    for view in &views {
        facts[view.index].diff_signature = sel::diff_signature(&view.diff);
        if let Some(signature) = &facts[view.index].diff_signature {
            log(
                view.index,
                serde_json::json!({ "diff_signature": signature }),
            )
            .await;
        }
    }
    let mut selection = sel::select_among_ties(landing, &facts, &[]);

    // (b) the goal's validated reproducer, run at each tied tip.
    if selection.is_none() {
        for view in &views {
            let passes = super::super::reproduce_step::passes_at(&card.id, &view.dir, None).await;
            facts[view.index].reproducer_passes = passes;
            if let Some(passes) = passes {
                log(
                    view.index,
                    serde_json::json!({
                        "cross_reproducer": passes,
                        "cross_reproducer_sha": view.measured_sha,
                    }),
                )
                .await;
            }
        }
        selection = sel::select_among_ties(landing, &facts, &[]);
    }

    // (c) pairwise review over distinct normalised patches (round-robin pairs),
    // each comparison asked twice with the order swapped.
    if selection.is_none() {
        let unique: Vec<usize> = {
            let tied_idx: Vec<usize> = views.iter().map(|v| v.index).collect();
            sel::dedupe_indices_by_signature(&tied_idx, &facts)
        };
        let mut records: Vec<sel::PairwiseRecord> = Vec::new();
        for ai in 0..unique.len() {
            for bi in (ai + 1)..unique.len() {
                let first = views
                    .iter()
                    .find(|v| v.index == unique[ai])
                    .expect("unique index is a view");
                let second = views
                    .iter()
                    .find(|v| v.index == unique[bi])
                    .expect("unique index is a view");
                let logged = card
                    .metadata_json
                    .get("candidate_log")
                    .and_then(|v| v.as_array())
                    .and_then(|entries| {
                        entries.iter().rev().find(|e| {
                            e.get("tip").and_then(|t| t.as_str())
                                == Some(candidates[first.index].tip.as_str())
                        })
                    })
                    .and_then(|e| e.get("pairwise"))
                    .and_then(sel::PairwiseLog::from_value)
                    .filter(|logged| logged.with == candidates[second.index].tip);
                let record = match logged {
                    Some(logged) => Some(sel::PairwiseRecord {
                        a: first.index,
                        b: second.index,
                        first: logged.first,
                        swapped: logged.swapped,
                    }),
                    None => {
                        let accounting = super::super::reproduce_step::pick_accounting_parent(
                            current.session.as_deref(),
                            calling_session_id,
                        );
                        let one = pairwise_reply(
                            card,
                            accounting.as_deref(),
                            &first.dir,
                            &first.diff,
                            &second.diff,
                        )
                        .await;
                        let swapped = pairwise_reply(
                            card,
                            accounting.as_deref(),
                            &first.dir,
                            &second.diff,
                            &first.diff,
                        )
                        .await;
                        if one.is_none() && swapped.is_none() {
                            None
                        } else {
                            let logged = sel::PairwiseLog {
                                with: candidates[second.index].tip.clone(),
                                first: one.as_ref().map(|r| r.winner),
                                swapped: swapped.as_ref().map(|r| r.winner),
                                confidence: [&one, &swapped]
                                    .iter()
                                    .filter_map(|r| r.as_ref().map(|r| r.confidence))
                                    .collect(),
                                reasons: [&one, &swapped]
                                    .iter()
                                    .filter_map(|r| r.as_ref().map(|r| r.reason.clone()))
                                    .collect(),
                            };
                            log(
                                first.index,
                                serde_json::json!({ "pairwise": logged.to_value() }),
                            )
                            .await;
                            Some(sel::PairwiseRecord {
                                a: first.index,
                                b: second.index,
                                first: logged.first,
                                swapped: logged.swapped,
                            })
                        }
                    }
                };
                if let Some(record) = record {
                    records.push(record);
                }
            }
        }
        if !records.is_empty() {
            selection = sel::select_among_ties(landing, &facts, &records);
        }
    }

    let selected = selection?;
    log(
        selected.index,
        serde_json::json!({ "selector": selected.rule.key() }),
    )
    .await;
    bo::note_selector(selected.rule.key());
    tracing::info!(
        target: "permagentd::brain",
        goal_id = %card.id,
        rule = selected.rule.key(),
        tip = %short(&candidates[selected.index].tip),
        "best-of: the selector broke a tie between {} candidates",
        views.len()
    );
    // Agreement means a reviewer may already have scored this very patch on a
    // sibling: read that BEFORE the unselected tied candidates leave the set.
    let agreed = (selected.rule == sel::SelectorRule::Agreement)
        .then(|| sel::agreement_score(landing, &facts, selected.index))
        .flatten();
    sel::exclude_unselected(landing, selected);
    Some(SelectorOutcome {
        selection: selected,
        agreed,
    })
}

/// User ruling 2026-10-19 (coordinator ruling 2026-10-20): an `Unverified` candidate
/// never lands without a reviewer score, and the selector's winner is no
/// exception. After the selector chose, the winner carries reviewer evidence
/// of its own before the (unchanged) landing rule runs:
///
/// * `agreement`: a reviewer scored an identical patch on a sibling, so the
///   winner takes the best of those scores and that round's findings
///   (`score_source: agreement:<sibling tip>` on its log entry); no reviewer
///   call is made.
/// * otherwise, when the winner has no score (agreement with no scored
///   sibling, `cross_reproducer`, `pairwise_review`): ONE real reviewer round
///   on the winner's tip ([`score_candidate`], `score_source: winner_review`).
///   The pairwise verdict is logged but is not a score. The round can fail
///   like any other (no reviewer, spend gate, every round errored); the winner
///   then stays unscored and the landing rule withholds it.
///
/// A `Pass` winner lands on the filters alone and a winner that already has a
/// score keeps it. The winner's acceptance on `candidates` and its score on
/// `landing` are updated in place, and its log entry is written.
#[allow(clippy::too_many_arguments)]
async fn give_winner_reviewer_evidence(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card: &cards::Card,
    current: &Current,
    candidates: &mut [al::LogCandidate],
    landing: &mut [al::LandingCandidate],
    outcome: &SelectorOutcome,
    auto_land_allowed: bool,
    calling_session_id: Option<&str>,
) {
    let winner = outcome.selection.index;
    let Some(entry) = candidates.get(winner).cloned() else {
        return;
    };
    let Some(mut acceptance) = entry.acceptance.clone() else {
        return;
    };
    if acceptance.tier() != LandingTier::Unverified {
        return;
    }
    let session = if entry.tip == current.tip {
        current.session.as_deref()
    } else {
        entry.session.as_deref()
    };
    let source = if let Some((sibling, score)) = outcome.agreed {
        let Some(sibling) = candidates.get(sibling) else {
            return;
        };
        acceptance.score = Some(score);
        acceptance.findings = sibling
            .acceptance
            .as_ref()
            .map(|a| a.findings.clone())
            .unwrap_or_default();
        acceptance.findings_checked = sibling
            .acceptance
            .as_ref()
            .is_some_and(|a| a.findings_checked);
        format!("agreement:{}", sibling.tip)
    } else if acceptance.score.is_none() {
        // A checkout and diff for the winner's tip, as the earlier-tip judging
        // builds them (`plan_landing` step 2); the current tip is already one.
        let owned;
        let view: &Current = if entry.tip == current.tip {
            current
        } else {
            let context = goal_diff_context(pool, card, &current.dir, false).await;
            let dir = dir_for_tip(pool, card, entry.session.as_deref(), &current.dir).await;
            let Some((diff, _source)) = measure_goal_diff_at(
                &dir,
                &entry.tip,
                context.trunk_tip.as_deref(),
                context.baseline.as_deref(),
            )
            .await
            else {
                tracing::warn!(
                    target: "permagentd::brain",
                    goal_id = %card.id,
                    tip = %short(&entry.tip),
                    "best-of: the selector's winner could not be measured for its reviewer \
                     round; it stays unscored"
                );
                return;
            };
            owned = Current {
                session: entry.session.clone(),
                tip: entry.tip.clone(),
                dir,
                diff,
                verification: None,
                note: String::new(),
            };
            &owned
        };
        let scored = score_candidate(
            pool,
            card,
            view,
            &acceptance,
            auto_land_allowed,
            calling_session_id,
        )
        .await;
        acceptance.score = scored.score;
        acceptance.findings = scored.findings;
        acceptance.findings_checked = scored.findings_checked;
        tracing::info!(
            target: "permagentd::brain",
            goal_id = %card.id,
            tip = %short(&entry.tip),
            rule = outcome.selection.rule.key(),
            score = ?acceptance.score,
            "best-of: the selector's winner was reviewed"
        );
        "winner_review".to_string()
    } else {
        return;
    };
    // The tip was already judged and counted (step 1 or 2 of `plan_landing`),
    // and its entry already carries `diff_lines`: only the record changes.
    let mut update = serde_json::json!({ "tip": entry.tip, "score_source": source });
    update[ACCEPTANCE_ENTRY_KEY] = acceptance.to_value();
    record_candidate_log(pool, &card.id, session, Some(entry.tip.as_str()), update).await;
    landing[winner].score = acceptance.score;
    candidates[winner].acceptance = Some(acceptance);
}

/// A best-of partner's tip, judged by the filters (lane N).
pub(super) struct PartnerTip {
    pub(super) tip: String,
    pub(super) baseline: String,
    pub(super) dir: std::path::PathBuf,
    pub(super) tier: LandingTier,
}

/// Judge the partner attempt's tip once it has ended, to learn whether it is
/// an outright acceptance (`Pass`). Nothing is recorded on the candidate log
/// (the goal's own landing judges and counts the tip when it lands), and the
/// goal-level reproducer record is not touched: the reproducer is run AT this
/// tip ([`reproduce_step::passes_at`]) and its result stands in as the
/// evidence. `None`: no tip, no diff, or no checkout to read.
pub(super) async fn judge_partner_tip(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card_id: &str,
    session: &str,
) -> Option<PartnerTip> {
    let card = fresh_card(pool, card_id).await?;
    let (baseline, worktree) = resolve_own_attempt_worktree(pool, &card, Some(session))
        .await
        .ok()
        .flatten()?;
    let dir = std::path::PathBuf::from(worktree);
    if !matches!(commits_ahead_of_baseline(&dir, &baseline).await, Ok(n) if n > 0) {
        return None;
    }
    let tip = git_in_worktree(&dir, &["rev-parse", "HEAD"])
        .await
        .ok()?
        .trim()
        .to_string();
    let context = goal_diff_context(pool, &card, &dir, false).await;
    let (diff, _source) = measure_goal_diff_at(
        &dir,
        &tip,
        context.trunk_tip.as_deref(),
        context.baseline.as_deref().or(Some(baseline.as_str())),
    )
    .await?;
    if diff.trim().is_empty() {
        return None;
    }
    let (scratch, measured_tip) = dir_bound_to_tip(pool, &card, Some(session), &tip, &dir).await?;
    if measured_tip.trim() != tip.trim() {
        return None;
    }
    let evidence = match super::super::reproduce_step::passes_at(card_id, &scratch.dir, None).await
    {
        Some(true) => filter::ReproducerEvidence::Validated {
            passes_after: true,
            detail: "the goal's validated reproducer passes at this tip".to_string(),
        },
        Some(false) => filter::ReproducerEvidence::NotValidated(
            "the generated reproducer still fails at this tip (a model-written expectation, \
             not conclusive)"
                .to_string(),
        ),
        None => filter::ReproducerEvidence::Absent,
    };
    let verdict = evaluate_candidate(
        pool,
        &card,
        &diff,
        Some(scratch.dir.as_path()),
        Some(session),
        &tip,
        false,
        None,
        Some(dir.as_path()),
        Some(evidence),
    )
    .await;
    Some(PartnerTip {
        tier: CandidateAcceptance::from_verdict(&verdict).tier(),
        tip,
        baseline,
        dir,
    })
}

/// Decide the goal's landing over every candidate it has.
async fn plan_landing(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card_id: &str,
    current: &Current,
    auto_land_allowed: bool,
    calling_session_id: Option<&str>,
) -> Plan {
    let mut native_binding = None;
    let missing = || Plan::Failed {
        acceptance: CandidateAcceptance {
            outcome: Some(LandingTier::Fail),
            reasons: vec!["the goal card could not be read".to_string()],
            ..CandidateAcceptance::default()
        },
    };
    let Some(card) = fresh_card(pool, card_id).await else {
        return missing();
    };

    // A worker can finish, stall or exhaust its turn budget without ever
    // invoking verify. Finish the bounded reproducer step on the committed
    // candidate before reading acceptance evidence; do not certify dirty or
    // mismatched checkouts. The runner binds evidence before and after use.
    if head_matches_tip(&current.dir, &current.tip).await
        && git_in_worktree(&current.dir, &["diff", "--quiet", "HEAD", "--"])
            .await
            .is_ok()
        && super::super::developer::issue_observable::reproducer_candidate_hash(&current.dir)
            .is_some()
    {
        let task = goal_task_contract_text(&card.metadata_json)
            .unwrap_or_else(|| format!("{}\n\n{}", card.title, card.description));
        super::super::developer::verify::finalize_reproducer_evidence(card_id, &task, &current.dir)
            .await;
        let identity =
            super::super::developer::issue_observable::reproducer_candidate_hash(&current.dir);
        let record = super::super::developer::issue_observable::issue_reproducer_for_candidate(
            card_id,
            identity.as_deref(),
        );
        if let Some(record) = record {
            record_candidate_log(
                pool,
                card_id,
                current.session.as_deref(),
                Some(&current.tip),
                serde_json::json!({ "reproducer": record, "reproducer_tip": current.tip }),
            )
            .await;
        }
    }

    // 1. The candidate that just ended.
    let verdict = evaluate_candidate(
        pool,
        &card,
        &current.diff,
        Some(current.dir.as_path()),
        current.session.as_deref(),
        &current.tip,
        true,
        current
            .verification
            .as_ref()
            .and_then(|v| v.record.as_ref()),
        Some(current.dir.as_path()),
        None,
    )
    .await;
    let mut acceptance = CandidateAcceptance::from_verdict(&verdict);
    record_acceptance(
        pool,
        card_id,
        current.session.as_deref(),
        &current.tip,
        &acceptance,
        &current.diff,
    )
    .await;
    record_change_consumers(
        pool,
        card_id,
        current.session.as_deref(),
        &current.tip,
        &current.dir,
        &current.diff,
    )
    .await;

    // 1b. Lane N: the goal's best-of partner attempt. An outright acceptance
    // lands at once and the partner is stopped; otherwise the landing waits
    // for the partner's tip, which step 2 then judges like any earlier tip.
    if bo::partner_running(card_id) {
        if acceptance.tier() == LandingTier::Pass {
            bo::mark_accepted(card_id, Attempt::Primary);
            bo::kill_partner(card_id);
            tracing::info!(
                target: "permagentd::brain",
                goal_id = %card_id,
                tip = %short(&current.tip),
                "best-of: this attempt passed every filter; the partner attempt is stopped"
            );
        } else {
            tracing::info!(
                target: "permagentd::brain",
                goal_id = %card_id,
                "best-of: waiting for the partner attempt before landing"
            );
            if bo::wait_for_partner(card_id).await == bo::PartnerWait::TimedOut {
                tracing::warn!(
                    target: "permagentd::brain",
                    goal_id = %card_id,
                    "best-of: the partner attempt did not finish in time; landing without it"
                );
                bo::kill_partner(card_id);
            }
        }
    }

    // 2. Earlier attempt tips that were never filtered (newest first, bounded).
    let card = fresh_card(pool, card_id).await.unwrap_or(card);
    let mut extra = 0usize;
    let context = goal_diff_context(pool, &card, &current.dir, false).await;
    for entry in al::candidates_from_log(&card.metadata_json)
        .into_iter()
        .rev()
    {
        if entry.tip == current.tip || entry.acceptance.is_some() || entry.standing_rank == 0 {
            continue;
        }
        if extra >= al::ACCEPTANCE_MAX_EXTRA_CANDIDATES {
            break;
        }
        extra += 1;
        let dir = dir_for_tip(pool, &card, entry.session.as_deref(), &current.dir).await;
        let Some((diff, _source)) = measure_goal_diff_at(
            &dir,
            &entry.tip,
            context.trunk_tip.as_deref(),
            context.baseline.as_deref(),
        )
        .await
        else {
            continue;
        };
        let own = resolve_own_attempt_worktree(pool, &card, entry.session.as_deref())
            .await
            .ok()
            .flatten()
            .map(|(_, worktree)| std::path::PathBuf::from(worktree))
            .filter(|path| path.is_dir());
        let verdict = evaluate_candidate(
            pool,
            &card,
            &diff,
            own.as_deref(),
            entry.session.as_deref(),
            &entry.tip,
            false,
            None,
            Some(dir.as_path()),
            None,
        )
        .await;
        record_acceptance(
            pool,
            card_id,
            entry.session.as_deref(),
            &entry.tip,
            &CandidateAcceptance::from_verdict(&verdict),
            &diff,
        )
        .await;
        record_change_consumers(
            pool,
            card_id,
            entry.session.as_deref(),
            &entry.tip,
            &dir,
            &diff,
        )
        .await;
    }

    // 3. ONE reviewer round, as a score, when no candidate passed outright.
    let card = fresh_card(pool, card_id).await.unwrap_or(card);
    let any_pass = al::candidates_from_log(&card.metadata_json)
        .iter()
        .any(|c| {
            c.tip != current.tip
                && c.acceptance.as_ref().map(|a| a.tier()) == Some(LandingTier::Pass)
        });
    // User ruling 2026-10-19: an `Unverified` candidate never lands without a
    // reviewer score round, in every pipeline mode (single-owner included)
    // and whatever the size of the change. There is no trivial-change
    // exemption: the old one skipped review for "no product source OR at
    // most `TRIVIAL_MAX_LINES` changed lines", and a line count is not
    // evidence. With no score the landing rule withholds the candidate.
    if acceptance.tier() == LandingTier::Unverified && !any_pass {
        let scored = score_candidate(
            pool,
            &card,
            current,
            &acceptance,
            auto_land_allowed,
            calling_session_id,
        )
        .await;
        native_binding = scored.native_binding;
        acceptance.score = scored.score;
        acceptance.findings = scored.findings;
        acceptance.findings_checked = scored.findings_checked;
        record_acceptance(
            pool,
            card_id,
            current.session.as_deref(),
            &current.tip,
            &acceptance,
            &current.diff,
        )
        .await;
        // Lane C: the issue critic, when it is on. Never a veto: it lowers
        // the score one band and briefs the next attempt only when one is
        // left, and is otherwise only logged. Not part of single-owner.
        if let Some(fresh) = fresh_card(pool, card_id)
            .await
            .filter(|_| !single_owner_mode())
        {
            critique_candidate(
                pool,
                &fresh,
                current,
                &mut acceptance,
                auto_land_allowed,
                calling_session_id,
            )
            .await;
        }
    }

    // G5b-1 (default off): the first post-attempt decision boundary. The
    // candidate's tip is recorded, its diff measured, its filters have run and
    // any earlier tips were judged; nothing has landed, been sent back,
    // escalated or redispatched (the landing rule below is pure and the callers
    // act on the plan afterwards). With `PERMAGENT_CHECKPOINT_CAPTURE` unset
    // this is one environment read.
    checkpoint_wiring::capture_at_boundary(
        pool,
        card_id,
        checkpoint_wiring::BoundaryFacts {
            boundary: checkpoint_wiring::Boundary::PlanLanding,
            session: current.session.as_deref(),
            tip: &current.tip,
            dir: current.dir.as_path(),
            diff: &current.diff,
            acceptance: Some(&acceptance),
        },
    )
    .await;

    // 4. The landing rule over every candidate.
    let card = fresh_card(pool, card_id).await.unwrap_or(card);
    let mut candidates = al::candidates_from_log(&card.metadata_json);
    let current_position = candidates.iter().position(|c| c.tip == current.tip);
    match current_position {
        Some(index) => candidates[index].acceptance = Some(acceptance.clone()),
        None => {
            let attempt = candidates.len() as u32 + 1;
            candidates.push(al::LogCandidate {
                session: current.session.clone(),
                tip: current.tip.clone(),
                attempt,
                standing_rank: 0,
                diff_lines: sel::diff_changed_lines(&current.diff),
                acceptance: Some(acceptance.clone()),
            });
        }
    }
    let mut landing = al::landing_candidates(&candidates);
    // Lane N: with best-of-2, break a tie at the top of the landing order
    // before the (unchanged) rule runs.
    let outcome = if !best_of_blocked_by_pipeline() && bo::best_of() >= 2 {
        apply_selector(
            pool,
            &card,
            current,
            &candidates,
            &mut landing,
            calling_session_id,
        )
        .await
    } else {
        None
    };
    // The winner must carry reviewer evidence of its own, or the landing rule
    // below withholds it (an unscored `Unverified` candidate never lands).
    if let Some(outcome) = &outcome {
        give_winner_reviewer_evidence(
            pool,
            &card,
            current,
            &mut candidates,
            &mut landing,
            outcome,
            auto_land_allowed,
            calling_session_id,
        )
        .await;
    }
    let selector_rule = outcome.map(|o| o.selection.rule.key());
    // Lane R3: when no best-of rule chose, the smaller normalised diff may
    // have (`selector=minimal_diff` on the receipt and the landing record).
    let rule_for = |index: usize| -> Option<&'static str> {
        selector_rule.or_else(|| {
            al::minimal_diff_decided(&landing, index).then(|| {
                bo::note_selector(al::SELECTOR_MINIMAL_DIFF);
                al::SELECTOR_MINIMAL_DIFF
            })
        })
    };
    let escalate =
        !single_owner_mode() && escalation_available(pool, &card, auto_land_allowed).await;
    let pick = |index: usize| -> Option<(al::LogCandidate, CandidateAcceptance)> {
        let entry = candidates.get(index)?.clone();
        let acceptance = entry.acceptance.clone()?;
        Some((entry, acceptance))
    };
    match al::acceptance_landing_decision_with_policy(&landing, escalate, landing_policy()) {
        LandingDecision::Land { index, basis } => match pick(index) {
            Some((entry, acceptance)) => {
                let dir = if entry.tip == current.tip {
                    current.dir.clone()
                } else {
                    dir_for_tip(pool, &card, entry.session.as_deref(), &current.dir).await
                };
                Plan::Land {
                    chosen: Chosen {
                        native_binding: (entry.tip == current.tip)
                            .then(|| native_binding.clone())
                            .flatten(),
                        tip: entry.tip,
                        session: entry.session,
                        dir,
                        acceptance,
                        selector: rule_for(index),
                    },
                    basis,
                }
            }
            None => Plan::Failed { acceptance },
        },
        LandingDecision::Escalate { index } => match pick(index) {
            Some((entry, acceptance)) => {
                let dir = if entry.tip == current.tip {
                    current.dir.clone()
                } else {
                    dir_for_tip(pool, &card, entry.session.as_deref(), &current.dir).await
                };
                Plan::Escalate {
                    chosen: Chosen {
                        native_binding: (entry.tip == current.tip)
                            .then(|| native_binding.clone())
                            .flatten(),
                        tip: entry.tip,
                        session: entry.session,
                        dir,
                        acceptance,
                        selector: rule_for(index),
                    },
                }
            }
            None => Plan::Failed { acceptance },
        },
        LandingDecision::Withhold { index, reason } => match pick(index) {
            Some((entry, acceptance)) => {
                let dir = if entry.tip == current.tip {
                    current.dir.clone()
                } else {
                    dir_for_tip(pool, &card, entry.session.as_deref(), &current.dir).await
                };
                Plan::Withheld {
                    chosen: Chosen {
                        native_binding: (entry.tip == current.tip)
                            .then(|| native_binding.clone())
                            .flatten(),
                        tip: entry.tip,
                        session: entry.session,
                        dir,
                        acceptance,
                        selector: rule_for(index),
                    },
                    why: reason,
                }
            }
            None => Plan::Failed { acceptance },
        },
        LandingDecision::Hold => Plan::Failed { acceptance },
    }
}

/// Settle every completed single-owner attempt, including a stalled worker's
/// checkpoint. Do not enter hold/review/continuation recovery on this path.
///
/// Once per attempt (trial 6, GS-1, 2026-11-09): under a per-card guard, a
/// goal that already left the attempt (Ready, Failed, ...) or whose current
/// worker session was already settled ([`single_owner::SETTLED_SESSION_KEY`])
/// returns at once, so a second caller never judges the same tip again.
pub(super) async fn settle_single_owner_attempt(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card: &cards::Card,
    auto_land_allowed: bool,
) -> Result<(), String> {
    let Some(_settling) = single_owner::SettleGuard::begin(&card.id) else {
        tracing::info!(
            target: "permagentd::brain",
            goal_id = %card.id,
            "single_owner: another settlement of this goal is running; not settling it twice"
        );
        return Ok(());
    };
    let Some(session) = single_owner::claim_settlement(pool, &card.id).await? else {
        return Ok(());
    };
    let settled = settle_claimed_single_owner_attempt(pool, card, auto_land_allowed).await;
    if settled.is_err() {
        single_owner::release_settlement(pool, &card.id, &session).await;
    }
    settled
}

/// [`settle_single_owner_attempt`]'s body, once the attempt is claimed.
async fn settle_claimed_single_owner_attempt(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card: &cards::Card,
    auto_land_allowed: bool,
) -> Result<(), String> {
    refresh_goal_evidence_for_review(pool, &card.id).await;
    let fresh = cards::get_card(pool, &card.id)
        .await?
        .ok_or("goal disappeared")?;
    let (baseline, worktree) = resolve_goal_baseline_and_worktree(pool, &fresh.metadata_json)
        .await?
        .ok_or("single_owner: attempt worktree/baseline unavailable")?;
    let dir = std::path::PathBuf::from(worktree);
    let tip = git_in_worktree(&dir, &["rev-parse", "HEAD"]).await?;
    let context = goal_diff_context(pool, &fresh, &dir, false).await;
    let base = match context.trunk_tip.as_deref() {
        Some(trunk) => git_in_worktree(&dir, &["merge-base", trunk, &tip]).await?,
        None => context.baseline.clone().unwrap_or(baseline),
    };
    // Unlike measure_goal_diff_at, preserve an observed empty diff and
    // distinguish it from a git/checkout error. Only the former escalates.
    let diff = review_diff_excluding_artefacts(&dir, &format!("{base}..{tip}")).await?;
    if al::changed_paths_from_diff(&diff).is_empty() {
        // G5b-1 (default off): an observed empty candidate diff returns before
        // `plan_landing`, so this boundary has its own capture call.
        checkpoint_wiring::capture_at_boundary(
            pool,
            &fresh.id,
            checkpoint_wiring::BoundaryFacts {
                boundary: checkpoint_wiring::Boundary::SingleOwnerNoDiff,
                session: fresh
                    .metadata_json
                    .get("worker_session_id")
                    .and_then(serde_json::Value::as_str),
                tip: &tip,
                dir: dir.as_path(),
                diff: &diff,
                acceptance: None,
            },
        )
        .await;
        let mut facts: Vec<String> =
            vec!["The completed attempt produced no candidate diff against the goal base.".into()];
        // 2026-11-09: a worker that found the goal already met says so
        // (`NO_CHANGE_NEEDED`); the review ladder verifies the claim. Without
        // the claim (or in a benchmark run) this is the no-diff failure as
        // before.
        let mut failure = single_owner::Failure::NoDiff;
        match verify_no_change_claim(pool, &fresh, &dir, &tip, auto_land_allowed).await {
            NoChangeSettle::NotClaimed => {}
            NoChangeSettle::NotVerified { lines, concrete } => {
                // A claim the reviewer rejected by naming what is missing is as
                // concrete as a REQUEST_CHANGES on a change: it gets the same
                // one review repair round (step 2), whose brief carries the
                // findings. Without findings it stays the no-diff failure.
                if concrete && single_owner::repair_available(&fresh.metadata_json) {
                    failure = single_owner::Failure::ReviewRequestedChanges;
                }
                facts.extend(lines);
            }
            NoChangeSettle::Verified {
                record,
                trunk,
                native_binding,
            } => {
                return complete_verified_no_change(
                    pool,
                    &fresh,
                    &tip,
                    &trunk,
                    record,
                    auto_land_allowed,
                    native_binding.as_ref(),
                )
                .await;
            }
        }
        return single_owner::fail_attempt(pool, &fresh, failure, &facts).await;
    }
    let coordinator =
        headless_dispatch_policy_config().map(|config| config.coordinator_session_id.clone());
    let current = Current {
        session: fresh
            .metadata_json
            .get("worker_session_id")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string),
        tip,
        verification: goal_review_verification(pool, &fresh, &dir).await,
        dir,
        diff,
        note: String::new(),
    };
    let plan = plan_landing(
        pool,
        &fresh.id,
        &current,
        auto_land_allowed,
        coordinator.as_deref(),
    )
    .await;
    if let Plan::Failed { acceptance } = &plan {
        return single_owner::fail_attempt(
            pool,
            &fresh,
            single_owner::Failure::FailedChecks,
            &single_owner::execution_facts(acceptance),
        )
        .await;
    }
    if let Plan::Withheld { chosen, why } = &plan {
        // Step 2: a concrete REQUEST_CHANGES gets the review repair round here
        // too. This is the path every settled single-owner attempt takes
        // (trial 4, GS-1 2026-11-09: five checkable findings were filed as
        // `unverified_not_landable` and the round never ran).
        let reason = al::withheld_reason(&chosen.acceptance, *why);
        let (failure, facts) =
            single_owner::withheld_failure(&chosen.acceptance, *why, &fresh.metadata_json, &reason);
        return single_owner::fail_attempt(pool, &fresh, failure, &facts).await;
    }
    goal_transition::advance_goal_checked(
        pool,
        &fresh.id,
        GoalAction::Review,
        decisions::ACTOR_SYSTEM,
        None,
        TransitionEffects {
            metadata_patch: serde_json::Map::from_iter([(
                "completed_at".into(),
                serde_json::json!(chrono::Utc::now().to_rfc3339()),
            )]),
            ..Default::default()
        },
    )
    .await
    .map_err(String::from)?;
    let (decision, reviewed) = mint_approve_review_decision(
        pool,
        &fresh.id,
        &fresh.project_id,
        &fresh,
        coordinator.as_deref().filter(|_| auto_land_allowed),
    )
    .await?;
    if let Plan::Land { chosen, basis } = plan {
        if auto_land_allowed {
            land_from_review(
                pool,
                &decision.id,
                &reviewed,
                &current,
                &chosen,
                basis,
                auto_land_allowed,
                coordinator.as_deref(),
            )
            .await;
        }
    }
    Ok(())
}

// ── no-change verification (2026-11-09) ─────────────────────────────────────
//
// Growth trials GS-2 1-5: when the goal was already met in the code, the
// worker three times correctly made no change and the goal was reported as a
// failure (`no_candidate_diff`); once it made a cosmetic edit to have something
// to submit. A single-owner worker that finds every part of its goal already
// met now makes no edit and ends with `NO_CHANGE_NEEDED: <evidence>`. On an
// empty diff that claim goes to the same review ladder as a change: the
// reviewer is shown the goal, the claim and the harness's excerpts of the lines
// it cites, may ask for checks (`EVIDENCE_NEEDED`, run on a checkout of the
// head), and only an explicit APPROVE from the final reviewer completes the
// goal, as `verified_no_change`, with nothing landed. Anything else is the
// no-diff failure, with the reviewer's findings in the retry brief. Product
// runs only ([`no_change_verification_active`]).

/// Whether a no-change claim is verified in this process: headless auto-land
/// is on (`auto_land`; only then does the harness settle a goal by itself) and
/// this is a product run, not benchmark protocol or benchmark submission
/// ([`al::no_change_verification_for`]). The worker brief carries the
/// no-change rule exactly when this holds.
pub(super) fn no_change_verification_active(auto_land: bool) -> bool {
    auto_land
        && al::no_change_verification_for(
            al::benchmark_protocol(),
            landing_policy().unattended_best_effort,
            al::no_change_verification_switch().as_deref(),
        )
}

/// What the no-change path decided for an attempt with an empty diff.
#[allow(clippy::large_enum_variant)]
enum NoChangeSettle {
    /// No claim (or verification is off): the ordinary no-diff failure.
    NotClaimed,
    /// A claim that was not verified; the lines join the failure's facts, so
    /// the retry brief says what the reviewer found missing. `concrete`: the
    /// reviewer named supported findings, which earns the review repair round.
    NotVerified { lines: Vec<String>, concrete: bool },
    /// The final reviewer APPROVEd the claim. `record` goes on the card;
    /// `trunk` is the trunk head the attempt's head is already part of.
    Verified {
        native_binding: Option<crate::goal_candidates::NativeReviewBinding>,
        record: serde_json::Value,
        trunk: String,
    },
}

/// Most stored assistant messages read back for the worker's final text.
const NO_CHANGE_FINAL_MESSAGE_ROWS: i64 = 20;

/// Most characters of the reviewer's `BEGIN_NO_CHANGE_CLAIM` body.
const NO_CHANGE_CLAIM_BODY_MAX_CHARS: usize = 14_000;

/// Longest refusal reason quoted in the retry brief.
const NO_CHANGE_REASON_MAX_CHARS: usize = 600;

/// Pure: the text items of one stored message (`content_json`), joined;
/// `None` when it has no text.
fn message_text(content_json: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(content_json).ok()?;
    let text = value
        .as_array()?
        .iter()
        .filter(|item| item.get("type").and_then(|t| t.as_str()) == Some("text"))
        .filter_map(|item| item.get("text").and_then(|t| t.as_str()))
        .collect::<Vec<_>>()
        .join("\n");
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// The worker's final message for the attempt that just ended: the last
/// assistant text of its session, else the attempt evidence's
/// `worker_summary` (an external engine's closing summary). The claim it may
/// carry only triggers a review; the reviewer's APPROVE is the proof.
async fn worker_final_message(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card: &cards::Card,
) -> Option<String> {
    if let Some(session) = card
        .metadata_json
        .get("worker_session_id")
        .and_then(|v| v.as_str())
    {
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT content_json FROM messages WHERE session_id = ? AND role = 'assistant' \
             ORDER BY id DESC LIMIT ?",
        )
        .bind(session)
        .bind(NO_CHANGE_FINAL_MESSAGE_ROWS)
        .fetch_all(pool)
        .await
        .unwrap_or_default();
        if let Some(text) = rows.iter().find_map(|row| message_text(row)) {
            return Some(text);
        }
    }
    card.metadata_json
        .pointer("/dispatch_evidence/worker_summary")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// A file's content at `commit`, read from git (never the working tree), or
/// `None` when it does not exist there or git fails.
async fn file_at_commit(dir: &std::path::Path, commit: &str, path: &str) -> Option<String> {
    let mut command = tokio::process::Command::new("git");
    command
        .arg("-C")
        .arg(dir)
        .arg("show")
        .arg(format!("{commit}:{path}"))
        .kill_on_drop(true);
    let output = tokio::time::timeout(std::time::Duration::from_secs(20), command.output())
        .await
        .ok()?
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// The `BEGIN_NO_CHANGE_CLAIM` body: the claim, that the diff is empty, and
/// the harness's own excerpt of each cited line, read from `tip`.
async fn no_change_claim_body(
    dir: &std::path::Path,
    tip: &str,
    claim: &single_owner::NoChangeClaim,
) -> String {
    let mut body = format!(
        "The author's final message ends with this claim (the author's words, a claim to \
         test):\n{} {}\n\nThe diff is empty: the author made no edits, and the reviewed commit \
         {} is the goal's base.\n\nThe lines the claim cites, read by the harness from the \
         reviewed commit:",
        single_owner::NO_CHANGE_MARKER,
        claim.evidence,
        short(tip)
    );
    for citation in &claim.citations {
        let excerpt = match single_owner::repo_relative_citation_path(&citation.path, dir) {
            Some(path) => {
                let content = file_at_commit(dir, tip, &path).await;
                single_owner::citation_excerpt(
                    &single_owner::Citation {
                        path,
                        ..citation.clone()
                    },
                    content.as_deref(),
                )
            }
            None => format!("--- {}: outside the repository; not read", citation.label()),
        };
        if body.chars().count() + excerpt.chars().count() > NO_CHANGE_CLAIM_BODY_MAX_CHARS {
            body.push_str("\n(further citations not shown: the excerpt budget is spent)");
            break;
        }
        body.push('\n');
        body.push_str(&excerpt);
    }
    body
}

/// What a no-change review concluded.
struct NoChangeVerdict {
    native_binding: Option<crate::goal_candidates::NativeReviewBinding>,
    approved: bool,
    /// `provider/model` of the deciding reviewer, when one answered.
    reviewer: Option<String>,
    /// The approving reviewer's CHECKED line, or why it was not approved.
    detail: String,
    /// Supported findings for the worker (empty on approval).
    findings: Vec<String>,
    /// Every reviewer round's record, with the evidence round's checks.
    reviews: Vec<serde_json::Value>,
}

/// The review ladder on a no-change claim ([`GoalReviewKind::NoChange`]): the
/// same reviewer pick, escalations, evidence round and budget as a change's
/// review, over the empty diff at `tip`.
async fn review_no_change_claim(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card: &cards::Card,
    dir: &std::path::Path,
    tip: &str,
    claim_body: &str,
    calling_session_id: Option<&str>,
) -> NoChangeVerdict {
    #[cfg(test)]
    {
        if let Some((score, findings)) = SCORE_STUB.with(|stub| stub.borrow().clone()) {
            SCORE_STUB_CALLS.with(|calls| calls.set(calls.get() + 1));
            let approved = score == Some(al::REVIEW_SCORE_APPROVE);
            let outcome = match score {
                Some(s) if s >= al::REVIEW_SCORE_APPROVE => "approved",
                Some(s) if s >= al::REVIEW_SCORE_UNCERTAIN => "uncertain",
                Some(_) => "request_changes",
                None => "errored",
            };
            let detail = if approved {
                "stub: every part of the goal is met at the cited lines".to_string()
            } else {
                format!("stub reviewer: {outcome}")
            };
            return NoChangeVerdict {
                native_binding: None,
                approved,
                reviewer: Some("stub/reviewer".to_string()),
                detail: detail.clone(),
                findings: if approved {
                    Vec::new()
                } else {
                    review_findings_for_worker(&findings)
                },
                reviews: vec![serde_json::json!({
                    "round": 1,
                    "reviewer": "stub/reviewer",
                    "outcome": outcome,
                    "reason": detail,
                })],
            };
        }
    }
    let kind = GoalReviewKind::NoChange { claim: claim_body };
    let _review_guard = ReviewInFlight::begin(
        &card.id,
        reviewer_gate_total_budget(&kind, &card.metadata_json),
    );
    let run = review_goal_diff_with_cross_family_reviewer(
        pool,
        card,
        dir,
        String::new(),
        &kind,
        calling_session_id,
        GoalReviewTarget {
            reviewed_head: Some(tip),
            // An approval completes the goal with no human in the loop.
            auto_lands_on_approval: true,
            weak_evidence_note: None,
            ebc_second_opinion_note: None,
            behavior_evidence_rule: false,
            owner_review: None,
        },
    )
    .await;
    let last_reviewer = run
        .reviews
        .last()
        .and_then(|round| round.get("reviewer"))
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let (approved, reviewer, detail) = match &run.outcome {
        ReviewerGateOutcome::Approved {
            checked,
            reviewer_provider,
            reviewer_model,
        } => (
            true,
            Some(format!("{reviewer_provider}/{reviewer_model}")),
            checked.clone(),
        ),
        ReviewerGateOutcome::Refused { reason }
        | ReviewerGateOutcome::Unreachable { reason }
        | ReviewerGateOutcome::DiffTooLarge { reason } => (false, last_reviewer, reason.clone()),
    };
    let mut findings = review_findings_for_worker(&run.findings);
    if findings.is_empty() {
        findings = review_findings_for_worker(&deciding_uncertain_findings(&run.reviews));
    }
    NoChangeVerdict {
        native_binding: approved.then_some(run.native_binding).flatten(),
        approved,
        reviewer,
        detail,
        findings: if approved { Vec::new() } else { findings },
        reviews: run.reviews,
    }
}

/// Keep a no-change review that did not confirm the claim on the card (not
/// a basis: the goal takes the no-diff failure path).
async fn record_no_change_review(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card_id: &str,
    record: serde_json::Value,
) {
    if let Err(e) = cards::merge_card_metadata(
        pool,
        card_id,
        serde_json::json!({ al::NO_CHANGE_REVIEW_METADATA_KEY: record }),
        false,
    )
    .await
    {
        tracing::warn!(
            target: "permagentd::brain",
            goal_id = %card_id,
            "could not record the no-change review: {e}"
        );
    }
}

/// The no-change path for an attempt whose candidate diff is empty: find the
/// worker's `NO_CHANGE_NEEDED` claim and have the review ladder verify it.
/// Nothing may land on this path, so the claim is only reviewed when the
/// attempt's head is already on the trunk and its worktree is clean.
async fn verify_no_change_claim(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card: &cards::Card,
    dir: &std::path::Path,
    tip: &str,
    auto_land_allowed: bool,
) -> NoChangeSettle {
    if !no_change_verification_active(auto_land_allowed) {
        return NoChangeSettle::NotClaimed;
    }
    let Some(message) = worker_final_message(pool, card).await else {
        return NoChangeSettle::NotClaimed;
    };
    let Some(claim) = single_owner::parse_no_change_claim(&message) else {
        return NoChangeSettle::NotClaimed;
    };
    const CLAIMED: &str = "The worker said no change was needed (NO_CHANGE_NEEDED)";
    let citations: Vec<String> = claim
        .citations
        .iter()
        .map(single_owner::Citation::label)
        .collect();
    let not_reviewed = |why: String| {
        serde_json::json!({
            "outcome": "not_reviewed",
            "reason": why,
            "claim": claim.evidence,
            "citations": citations,
            "reviewed_head": tip,
            "recorded_at": chrono::Utc::now().to_rfc3339(),
        })
    };
    if claim.citations.is_empty() {
        let why = format!(
            "{CLAIMED}, but cited no file:line evidence, so the claim was not reviewed: cite the \
             file:line that meets each part of the goal, or implement what is missing"
        );
        record_no_change_review(pool, &card.id, not_reviewed(why.clone())).await;
        return NoChangeSettle::NotVerified {
            lines: vec![why],
            concrete: false,
        };
    }
    let trunk = match commits_unlanded_at_trunk(pool, card, dir).await {
        Ok((0, trunk)) => trunk,
        Ok((unlanded, _)) => {
            let why = format!(
                "{CLAIMED}, but its branch holds {unlanded} commit(s) the trunk does not have, so \
                 it was not reviewed as a no-change completion"
            );
            record_no_change_review(pool, &card.id, not_reviewed(why.clone())).await;
            return NoChangeSettle::NotVerified {
                lines: vec![why],
                concrete: false,
            };
        }
        Err(e) => {
            let why = format!(
                "{CLAIMED}, but the trunk could not be read to confirm that nothing would land \
                 ({e}), so the claim was not reviewed"
            );
            record_no_change_review(pool, &card.id, not_reviewed(why.clone())).await;
            return NoChangeSettle::NotVerified {
                lines: vec![why],
                concrete: false,
            };
        }
    };
    let clean = git_in_worktree(dir, &["status", "--porcelain"])
        .await
        .is_ok_and(|status| without_generated_artefact_entries(&status).is_empty());
    if !clean {
        let why = format!(
            "{CLAIMED}, but its worktree holds uncommitted changes, so the claim was not reviewed"
        );
        record_no_change_review(pool, &card.id, not_reviewed(why.clone())).await;
        return NoChangeSettle::NotVerified {
            lines: vec![why],
            concrete: false,
        };
    }
    let body = no_change_claim_body(dir, tip, &claim).await;
    let coordinator =
        headless_dispatch_policy_config().map(|config| config.coordinator_session_id.clone());
    let verdict = review_no_change_claim(pool, card, dir, tip, &body, coordinator.as_deref()).await;
    let mut record = serde_json::json!({
        "outcome": if verdict.approved { "approved" } else { "not_confirmed" },
        "reviewer": verdict.reviewer,
        "claim": claim.evidence,
        "citations": citations,
        "reviewed_head": tip,
        "trunk_head": trunk,
        "reviews": verdict.reviews,
        "recorded_at": chrono::Utc::now().to_rfc3339(),
    });
    if verdict.approved {
        record["basis"] = serde_json::json!(al::VERIFIED_NO_CHANGE_BASIS);
        record["checked"] = serde_json::json!(verdict.detail);
        tracing::info!(
            target: "permagentd::brain",
            goal_id = %card.id,
            reviewer = %verdict.reviewer.as_deref().unwrap_or("unknown"),
            head = %short(tip),
            "no-change claim verified: the final reviewer approved; the goal completes with \
             nothing landed"
        );
        return NoChangeSettle::Verified {
            record,
            trunk,
            native_binding: verdict.native_binding,
        };
    }
    record["reason"] = serde_json::json!(verdict.detail);
    record["findings"] = serde_json::json!(verdict.findings);
    record_no_change_review(pool, &card.id, record).await;
    tracing::info!(
        target: "permagentd::brain",
        goal_id = %card.id,
        reviewer = %verdict.reviewer.as_deref().unwrap_or("none"),
        findings = verdict.findings.len(),
        "no-change claim not confirmed by the review: the no-diff failure path"
    );
    let reason: String = verdict
        .detail
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(NO_CHANGE_REASON_MAX_CHARS)
        .collect();
    let mut lines = vec![format!(
        "{CLAIMED}, but the independent reviewer did not confirm the goal is already met: \
         {reason}"
    )];
    lines.extend(
        verdict
            .findings
            .iter()
            .map(|finding| format!("- {finding}")),
    );
    NoChangeSettle::NotVerified {
        lines,
        concrete: !verdict.findings.is_empty(),
    }
}

/// Complete a goal whose no-change claim the final reviewer APPROVEd: Review
/// with the `verified_no_change` record, the approval decision, a `pass`
/// verdict with that basis, and the ordinary approval. The approval lands
/// nothing: the `already_satisfied` receipt, bound to this worker session, the
/// unchanged head and the trunk head, is the landing step's existing
/// no-change completion, and it re-checks those bindings first. Nothing here
/// merges.
async fn complete_verified_no_change(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card: &cards::Card,
    tip: &str,
    trunk: &str,
    record: serde_json::Value,
    auto_land_allowed: bool,
    native_binding: Option<&crate::goal_candidates::NativeReviewBinding>,
) -> Result<(), String> {
    require_native_acceptance_binding(pool, &card.id, tip, native_binding).await?;
    let coordinator =
        headless_dispatch_policy_config().map(|config| config.coordinator_session_id.clone());
    let now = chrono::Utc::now().to_rfc3339();
    let reviewer = record
        .get("reviewer")
        .and_then(|v| v.as_str())
        .unwrap_or("the final reviewer")
        .to_string();
    let receipt = serde_json::json!({
        "note": format!(
            "verified: no change needed - {reviewer} confirmed the goal is already met at {}; \
             nothing was landed for this goal",
            short(tip)
        ),
        "trunk_head": trunk,
        "head": tip,
        "worker_session_id": card.metadata_json.get("worker_session_id"),
        "scope": [],
        "basis": al::VERIFIED_NO_CHANGE_BASIS,
        "recorded_at": now,
    });
    let mut transition = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|error| error.to_string())?;
    let transitioned = goal_transition::advance_goal_checked_in_tx(
        &mut transition,
        &card.id,
        GoalAction::Review,
        decisions::ACTOR_SYSTEM,
        None,
        TransitionEffects {
            expected_attempt: native_binding.map(|binding| binding.expected.clone()),
            metadata_patch: serde_json::Map::from_iter([
                ("completed_at".to_string(), serde_json::json!(now)),
                (al::VERIFIED_NO_CHANGE_METADATA_KEY.to_string(), record),
                (
                    crate::cost_router::hold_done::ALREADY_SATISFIED_METADATA_KEY.to_string(),
                    receipt,
                ),
            ]),
            ..Default::default()
        },
    )
    .await
    .map_err(String::from)?;
    let renewed_binding = if let Some(binding) = native_binding {
        let mut renewed = binding.clone();
        renewed.expected = crate::goal_candidates::refresh_expected_after_transition_tx(
            &mut transition,
            &binding.expected,
            &transitioned,
        )
        .await
        .map_err(|error| error.to_string())?;
        Some(renewed)
    } else {
        None
    };
    transition
        .commit()
        .await
        .map_err(|error| error.to_string())?;
    let (decision, reviewed) = mint_approve_review_decision(
        pool,
        &card.id,
        &card.project_id,
        card,
        coordinator.as_deref().filter(|_| auto_land_allowed),
    )
    .await?;
    if let Err(e) = cards::set_goal_verdict_and_program_receipts(
        pool,
        &card.id,
        serde_json::json!({
            "status": "pass",
            "source": "verified_no_change",
            "basis": al::VERIFIED_NO_CHANGE_BASIS,
            "recorded_at": chrono::Utc::now().to_rfc3339(),
        }),
        None,
    )
    .await
    {
        tracing::warn!(
            target: "permagentd::brain",
            goal_id = %card.id,
            "verified no-change: could not record the verdict ({e}); the approve_review \
             decision stays open"
        );
        return Ok(());
    }
    finish_headless_auto_land(
        pool,
        &decision.id,
        &reviewed,
        auto_land_allowed,
        coordinator.as_deref(),
        renewed_binding.as_ref(),
    )
    .await;
    Ok(())
}

// ── acting on the plan ──────────────────────────────────────────────────────

/// The basis on the card and on the chosen candidate's log entry, before the
/// landing is attempted (the end-of-run summary names it).
async fn record_landing_basis(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card_id: &str,
    chosen: &Chosen,
    basis: LandingBasis,
) {
    let mut acceptance = chosen.acceptance.clone();
    acceptance.basis = Some(basis.label());
    record_candidate_log(
        pool,
        card_id,
        chosen.session.as_deref(),
        Some(chosen.tip.as_str()),
        serde_json::json!({
            "tip": chosen.tip,
            ACCEPTANCE_ENTRY_KEY: acceptance.to_value(),
        }),
    )
    .await;
    let record = serde_json::json!({
        "basis": basis.label(),
        "key": basis.key(),
        "score": chosen.acceptance.score,
        "tip": chosen.tip,
        "reasons": chosen.acceptance.reasons,
        // Lane N: `selector=<rule>` of the landing receipt; null when the
        // ordinary landing order chose the tip.
        "selector": chosen.selector,
        "recorded_at": chrono::Utc::now().to_rfc3339(),
    });
    if let Err(e) = cards::merge_card_metadata(
        pool,
        card_id,
        serde_json::json!({ ACCEPTANCE_LANDING_METADATA_KEY: record }),
        false,
    )
    .await
    {
        tracing::warn!(
            target: "permagentd::brain",
            goal_id = %card_id,
            "could not record the landing basis: {e}"
        );
    }
}

/// Point the goal's evidence at `chosen` when it is not the tip the card
/// already names, so landing lands that commit.
async fn point_evidence_at(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card: &cards::Card,
    current: &Current,
    chosen: &Chosen,
) -> Result<(), String> {
    // b31 (astropy-14995, sphinx-8269): the chosen tip is the one just judged,
    // but the card's evidence may still name no head and no commits (a stalled
    // attempt wrote none). Landing reads that as "no commits past the baseline"
    // and asks for a fresh verify the environment cannot run, so the evidence
    // is re-pointed whenever it does not already name the chosen commit.
    let recorded = fresh_card(pool, &card.id).await.and_then(|fresh| {
        let evidence = fresh.metadata_json.get("dispatch_evidence")?;
        let head = evidence
            .get("head_commit")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())?
            .to_string();
        let has_commits = evidence
            .get("commits")
            .and_then(|v| v.as_array())
            .is_some_and(|commits| !commits.is_empty());
        has_commits.then_some(head)
    });
    let same_tip = chosen.tip == current.tip;
    if same_tip && recorded.as_deref() == Some(chosen.tip.as_str()) {
        return Ok(());
    }
    let target = GoalBranchTip {
        sha: chosen.tip.clone(),
        actual_tip: chosen.tip.clone(),
        recorded: recorded.or_else(|| Some(current.tip.clone())),
        dir: chosen.dir.clone(),
        skipped_checkpoints: Vec::new(),
        selected_session: chosen.session.clone(),
    };
    let synced = sync_goal_evidence_to_tip(pool, card, &target).await;
    // The judged tip is the card's own tip: a failed re-point there leaves the
    // evidence as it was (as it always did) and the landing step decides.
    if same_tip {
        if let Err(e) = &synced {
            tracing::warn!(
                target: "permagentd::brain",
                goal_id = %card.id,
                tip = %short(&chosen.tip),
                "could not fill in the goal's evidence for the judged tip: {e}"
            );
        }
        return Ok(());
    }
    synced
}

/// Stored filter scores are evidence, never native review authority. A live
/// approval must match this exact selected candidate before any landing receipt
/// or decision is changed; historical/filter-only native candidates fail closed.
async fn require_native_acceptance_binding(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    goal_id: &str,
    selected_head: &str,
    binding: Option<&crate::goal_candidates::NativeReviewBinding>,
) -> Result<(), String> {
    if let Some(binding) = binding {
        if binding.lineage.candidate.goal_id != goal_id
            || binding.lineage.candidate.head != selected_head
        {
            return Err(
                "native acceptance review binding does not match the selected candidate".into(),
            );
        }
        return crate::goal_candidates::revalidate_review_binding(pool, binding)
            .await
            .map(|_| ())
            .map_err(|error| error.to_string());
    }
    let native: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM goal_execution_bindings WHERE goal_id=? AND authority='native'",
    )
    .bind(goal_id)
    .fetch_one(pool)
    .await
    .map_err(|error| error.to_string())?;
    if native == 0 {
        return Ok(());
    }
    if matches!(
        crate::goal_candidates::resolve_candidate(pool, goal_id).await,
        Ok(crate::goal_candidates::LineageResolution::NoGit)
    ) {
        return Ok(());
    }
    Err("native acceptance landing requires a live Approved review binding for the selected candidate; stored or deterministic filter evidence cannot authorize it".into())
}

/// Land the chosen candidate through the existing landing path (Review stage).
#[allow(clippy::too_many_arguments)]
async fn land_from_review(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    decision_id: &str,
    card: &cards::Card,
    current: &Current,
    chosen: &Chosen,
    basis: LandingBasis,
    auto_land_allowed: bool,
    calling_session_id: Option<&str>,
) {
    if let Err(reason) = require_native_acceptance_binding(
        pool,
        &card.id,
        &chosen.tip,
        chosen.native_binding.as_ref(),
    )
    .await
    {
        tracing::warn!(goal_id = %card.id, %reason, "acceptance landing withheld before mutation");
        return;
    }
    // A goal in the execution journal with no native binding lands only on a
    // genuine filter Pass. On any other basis nothing is mutated (no basis
    // record, no evidence re-point, no "pass" verdict the owner could later
    // approve on): it stays in Review for the owner, with the reason noted.
    // A failed lookup withholds too.
    if !matches!(basis, LandingBasis::FilterPass) {
        let tracked_non_native =
            match crate::goal_candidates::execution_binding_authority(pool, &card.id).await {
                Ok(authority) => authority.is_some_and(|authority| authority != "native"),
                Err(_) => true,
            };
        if tracked_non_native {
            let reason = format!(
                "the acceptance filter chose this candidate on a {} basis, not a filter Pass; a \
                 goal with no native review binding lands only on a filter Pass, so it stays in \
                 Review for the owner",
                basis.label()
            );
            tracing::warn!(
                goal_id = %card.id,
                %reason,
                "acceptance landing withheld before mutation"
            );
            crate::goal_candidates::record_owner_review_required(
                pool,
                &card.id,
                "acceptance_filter",
                decision_id,
                &reason,
            )
            .await;
            return;
        }
    }
    // The filter's grant to land, for a genuine filter Pass only.
    let filter_pass = matches!(basis, LandingBasis::FilterPass)
        .then(crate::decisions_effects::FilterPassLanding::granted_by_the_acceptance_filter);
    record_landing_basis(pool, &card.id, chosen, basis).await;
    if let Err(why) = point_evidence_at(pool, card, current, chosen).await {
        let reason = format!(
            "the acceptance filter chose candidate {} but the goal could not be pointed at it: \
             {why}",
            short(&chosen.tip)
        );
        park_refused_auto_land(pool, decision_id, card, auto_land_allowed, &reason).await;
        return;
    }
    if let Err(e) = cards::set_goal_verdict_and_program_receipts(
        pool,
        &card.id,
        serde_json::json!({
            "status": "pass",
            "source": "headless_auto_acceptance_filter",
            "basis": basis.label(),
            "recorded_at": chrono::Utc::now().to_rfc3339(),
        }),
        None,
    )
    .await
    {
        tracing::warn!(
            target: "permagentd::brain",
            goal_id = %card.id,
            "headless Auto: could not record the acceptance receipt for goal '{}' ({e}) — \
             leaving the approve_review decision open",
            card.title
        );
        return;
    }
    tracing::info!(
        target: "permagentd::brain",
        goal_id = %card.id,
        basis = %basis.label(),
        tip = %short(&chosen.tip),
        "headless Auto: landing goal '{}' by the acceptance filter",
        card.title
    );
    finish_headless_auto_land_with(
        pool,
        decision_id,
        card,
        auto_land_allowed,
        calling_session_id,
        chosen.native_binding.as_ref(),
        filter_pass,
    )
    .await;
}

/// Ask for the goal's one escalated attempt from Review: the flag the
/// worker-escalation decision reads, then the ordinary send-back (which
/// carries the lines as information in the next brief).
pub(super) async fn escalate_from_review(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    decision_id: &str,
    card_id: &str,
    lines: &[String],
) -> Result<u64, String> {
    request_escalated_attempt(
        pool,
        decision_id,
        card_id,
        lines,
        al::ACCEPTANCE_ESCALATION_LOW_SCORE,
        SendBackCause::AcceptanceEscalation,
    )
    .await
}

/// X6a: ask for the goal's one escalated attempt because the candidate FAILED
/// a filter. A second same-model Fail parked the goal (the send-back gate
/// allows one), so a filter Fail never reached the escalation worker; the
/// flag now says `fail` and the send-back keeps the failing facts in `lines`.
pub(super) async fn escalate_after_filter_fail(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    decision_id: &str,
    card_id: &str,
    lines: &[String],
) -> Result<u64, String> {
    request_escalated_attempt(
        pool,
        decision_id,
        card_id,
        lines,
        al::ACCEPTANCE_ESCALATION_FAIL,
        SendBackCause::AcceptanceFail,
    )
    .await
}

/// Set the escalation flag to `why`, send the goal back, and clear the flag
/// again when the send-back is refused.
async fn request_escalated_attempt(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    decision_id: &str,
    card_id: &str,
    lines: &[String],
    why: &str,
    cause: SendBackCause,
) -> Result<u64, String> {
    cards::merge_card_metadata(
        pool,
        card_id,
        serde_json::json!({ ACCEPTANCE_ESCALATION_METADATA_KEY: why }),
        false,
    )
    .await?;
    let sent = send_goal_back_with_review_findings(
        pool,
        decision_id,
        card_id,
        lines,
        headless_max_redispatch_from_env(),
        cause,
    )
    .await;
    // G1: the request for the goal's one escalated attempt and whether the
    // send-back accepted it (`why` is `low_score` or `fail`). The dispatch that
    // later runs it journals its own `Escalate` line, naming the model.
    super::super::step_journal::record(
        super::super::step_journal::StepRecord::new(
            super::super::step_journal::StepType::Escalate,
            if sent.is_ok() {
                super::super::step_journal::StepOutcome::Triggered
            } else {
                super::super::step_journal::StepOutcome::NotTriggered
            },
        )
        .with_goal(card_id)
        .with_role("acceptance_escalation")
        .with_detail(why),
    );
    if sent.is_err() {
        let _ = cards::merge_card_metadata(
            pool,
            card_id,
            serde_json::json!({ ACCEPTANCE_ESCALATION_METADATA_KEY: null }),
            false,
        )
        .await;
    }
    sent
}

/// Worker-done path: the goal is in Review with `approve_review` open.
/// Returns `true` when the filter handled the goal (landed, sent back or
/// parked it) and `false` when it could not read the candidate at all, in
/// which case the caller takes the legacy path.
pub(super) async fn settle_by_filter(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    decision_id: &str,
    card: &cards::Card,
    auto_land_allowed: bool,
    calling_session_id: Option<&str>,
) -> bool {
    if !auto_land_allowed {
        return false;
    }
    // The deterministic write-scope check stays: it protects sibling goals
    // from a stranded rebase, reads only git, and is not a reviewer's opinion.
    if let Some(violations) = write_scope_violation(pool, card).await {
        settle_verified_goal_review(
            pool,
            decision_id,
            card,
            auto_land_allowed,
            calling_session_id,
            AutoLandReview::ChangesRequested {
                // A write-scope violation is a host refusal, not a prior
                // reviewer approval whose native authority can be reused.
                binding: None,
                reason: write_scope_violation_reason(&violations),
                findings: vec![write_scope_violation_finding(
                    &super::super::write_scope::declared_write_scope(&card.metadata_json)
                        .ok()
                        .flatten()
                        .unwrap_or_default(),
                    &violations,
                )],
                cause: SendBackCause::WriteScope,
            },
            headless_max_redispatch_from_env(),
        )
        .await;
        return true;
    }
    let Some(tip) = refresh_goal_evidence_for_review(pool, &card.id).await else {
        return false;
    };
    let Some(fresh) = fresh_card(pool, &card.id).await else {
        return false;
    };
    let context = goal_diff_context(pool, &fresh, &tip.dir, false).await;
    let Some((diff, _source)) = measure_goal_diff_at(
        &tip.dir,
        &tip.sha,
        context.trunk_tip.as_deref(),
        context.baseline.as_deref(),
    )
    .await
    else {
        return false;
    };
    let session_dir = fresh
        .metadata_json
        .pointer("/dispatch_evidence/worktree_path")
        .and_then(|v| v.as_str())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| tip.dir.clone());
    let verification = goal_review_verification(pool, &fresh, &session_dir).await;
    let current = Current {
        session: fresh
            .metadata_json
            .get("worker_session_id")
            .and_then(|v| v.as_str())
            .map(str::to_string),
        tip: tip.sha.clone(),
        dir: tip.dir.clone(),
        diff,
        verification,
        note: String::new(),
    };
    match plan_landing(
        pool,
        &card.id,
        &current,
        auto_land_allowed,
        calling_session_id,
    )
    .await
    {
        Plan::Land { chosen, basis } => {
            land_from_review(
                pool,
                decision_id,
                &fresh,
                &current,
                &chosen,
                basis,
                auto_land_allowed,
                calling_session_id,
            )
            .await;
        }
        Plan::Escalate { chosen } => {
            let lines = al::escalation_brief(&chosen.acceptance);
            match escalate_from_review(pool, decision_id, &card.id, &lines).await {
                Ok(round) => {
                    tracing::info!(
                        target: "permagentd::brain",
                        goal_id = %card.id,
                        round,
                        "headless Auto: goal '{}' scored below the landing bar while \
                         unverified: its one escalated attempt is requested",
                        card.title
                    );
                }
                Err(why) => {
                    // User ruling 2026-10-19: below the bar and no escalated attempt
                    // after all: it never lands as a best effort, it parks.
                    let reason = format!(
                        "{} (the escalated attempt could not be requested: {why})",
                        al::withheld_reason(&chosen.acceptance, WithholdReason::ReviewedBelowBar)
                    );
                    park_refused_auto_land(pool, decision_id, &fresh, auto_land_allowed, &reason)
                        .await;
                }
            }
        }
        // User ruling 2026-10-19: an `Unverified` candidate that may not land. Not
        // reviewed: park with the exact reason (reviewing again would meet the
        // same refusal). Reviewed below the bar with no escalation left: send
        // it back with the reason and the reviewer's findings, parking when no
        // attempt remains. Never a best-effort landing.
        Plan::Withheld { chosen, why } => {
            let reason = al::withheld_reason(&chosen.acceptance, why);
            if single_owner_mode() {
                // Step 2: a concrete REQUEST_CHANGES gets the review repair round.
                let (failure, facts) = single_owner::withheld_failure(
                    &chosen.acceptance,
                    why,
                    &fresh.metadata_json,
                    &reason,
                );
                match single_owner::fail_attempt(pool, &fresh, failure, &facts).await {
                    Ok(()) => {
                        let _ = decisions::supersede_decision(pool, decision_id, &reason).await;
                    }
                    Err(error) => {
                        park_refused_auto_land(
                            pool,
                            decision_id,
                            &fresh,
                            auto_land_allowed,
                            &format!("{reason} ({error})"),
                        )
                        .await;
                    }
                }
                return true;
            }
            match why {
                WithholdReason::NotReviewed => {
                    park_refused_auto_land(pool, decision_id, &fresh, auto_land_allowed, &reason)
                        .await;
                }
                WithholdReason::ReviewedBelowBar => {
                    let mut lines = vec![reason.clone()];
                    lines.extend(
                        chosen
                            .acceptance
                            .findings
                            .iter()
                            .map(|finding| format!("Reviewer finding: {finding}")),
                    );
                    match send_goal_back_with_review_findings(
                        pool,
                        decision_id,
                        &card.id,
                        &lines,
                        headless_max_redispatch_from_env(),
                        SendBackCause::ReviewFindings,
                    )
                    .await
                    {
                        Ok(round) => {
                            tracing::info!(
                                target: "permagentd::brain",
                                goal_id = %card.id,
                                round,
                                "headless Auto: goal '{}' is unverified and scored below the \
                                 landing bar with no escalation left: sent back, not landed",
                                card.title
                            );
                        }
                        Err(error) => {
                            park_refused_auto_land(
                                pool,
                                decision_id,
                                &fresh,
                                auto_land_allowed,
                                &format!("{reason} (no attempt remains to fix it: {error})"),
                            )
                            .await;
                        }
                    }
                }
            }
        }
        Plan::Failed { acceptance } => {
            let lines = al::failing_facts_brief(&acceptance);
            if single_owner_mode() {
                match single_owner::fail_attempt(
                    pool,
                    &fresh,
                    single_owner::Failure::FailedChecks,
                    &single_owner::execution_facts(&acceptance),
                )
                .await
                {
                    Ok(()) => {
                        let _ = decisions::supersede_decision(pool, decision_id, &lines.join("; "))
                            .await;
                    }
                    Err(error) => {
                        park_refused_auto_land(
                            pool,
                            decision_id,
                            &fresh,
                            auto_land_allowed,
                            &error,
                        )
                        .await;
                    }
                }
                return true;
            }
            // X6a: a second same-model Fail parks the goal, so when the
            // escalated attempt is still available the Fail asks for it
            // (the brief then carries the failing facts to the stronger
            // worker). A refused request falls back to the plain send-back.
            let mut sent = Err("the escalated attempt is not available".to_string());
            if escalation_available(pool, &fresh, auto_land_allowed).await {
                sent = escalate_after_filter_fail(pool, decision_id, &card.id, &lines).await;
                if let Err(why) = &sent {
                    tracing::warn!(
                        target: "permagentd::brain",
                        goal_id = %card.id,
                        "the escalated attempt could not be requested for the filter Fail \
                         ({why}); sending the goal back to the same worker"
                    );
                }
            }
            if sent.is_err() {
                sent = send_goal_back_with_review_findings(
                    pool,
                    decision_id,
                    &card.id,
                    &lines,
                    headless_max_redispatch_from_env(),
                    SendBackCause::AcceptanceFail,
                )
                .await;
            }
            match sent {
                Ok(round) => {
                    tracing::info!(
                        target: "permagentd::brain",
                        goal_id = %card.id,
                        round,
                        "headless Auto: goal '{}' failed the acceptance filter and was sent back \
                         with the failing facts",
                        card.title
                    );
                }
                Err(why) => {
                    let reason = format!(
                        "the acceptance filter failed this candidate and no attempt remains to \
                         fix it ({why}): {}",
                        acceptance.reasons.join("; ")
                    );
                    park_refused_auto_land(pool, decision_id, &fresh, auto_land_allowed, &reason)
                        .await;
                }
            }
        }
    }
    true
}

/// Salvage path (a stopped attempt's committed work that could not be
/// verified automatically): the goal is still InProgress. Filter the tip; a
/// `Pass` or an `Unverified` scored at the bar lands through the same
/// stamped-approval route an unverified salvage always used; a low-scored
/// `Unverified` asks for the escalated attempt; a `Fail` is requeued with the
/// failing facts, or parked when nothing remains.
pub(super) async fn salvage_by_filter(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card: &cards::Card,
    ahead: u64,
    verify_note: &str,
    worktree_path: &std::path::Path,
    baseline: &str,
    calling_session_id: Option<&str>,
) -> SalvageOutcome {
    let (dir, sha) = match refresh_goal_evidence_for_review(pool, &card.id).await {
        Some(tip) if tip.dir.is_dir() => (tip.dir, tip.sha),
        _ => (
            worktree_path.to_path_buf(),
            git_in_worktree(worktree_path, &["rev-parse", "HEAD"])
                .await
                .map(|s| s.trim().to_string())
                .unwrap_or_else(|_| "HEAD".to_string()),
        ),
    };
    salvage_by_filter_at(
        pool,
        card,
        ahead,
        verify_note,
        dir,
        sha,
        None,
        baseline,
        calling_session_id,
    )
    .await
}

/// [`salvage_by_filter`] on an explicit tip. `session` is the attempt that
/// made `sha` (default: the card's current worker session), so the candidate
/// log and the history-read attribution name the attempt that produced the
/// tip, not the one that merely ended last.
#[allow(clippy::too_many_arguments)]
async fn salvage_by_filter_at(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card: &cards::Card,
    ahead: u64,
    verify_note: &str,
    dir: std::path::PathBuf,
    sha: String,
    session: Option<String>,
    baseline: &str,
    calling_session_id: Option<&str>,
) -> SalvageOutcome {
    let fresh = fresh_card(pool, &card.id)
        .await
        .unwrap_or_else(|| card.clone());
    // Trial 6 (GS-1, 2026-11-09): in the single-owner pipeline an attempt is
    // settled once. A run-end or park path that re-plans over a tip whose
    // attempt was already settled would pay for a second review of the same
    // commit and, on its withheld branch, park a goal waiting for its repair
    // round.
    if single_owner_mode() {
        let attempt = session.clone().or_else(|| {
            fresh
                .metadata_json
                .get("worker_session_id")
                .and_then(|v| v.as_str())
                .map(str::to_string)
        });
        if let Some(attempt) = attempt
            .as_deref()
            .filter(|attempt| single_owner::attempt_settled(&fresh.metadata_json, attempt))
        {
            let note = format!(
                "single_owner: attempt {attempt} was already settled; its tip {} is not judged \
                 again ({verify_note})",
                short(&sha)
            );
            tracing::info!(target: "permagentd::brain", goal_id = %card.id, "{note}");
            return SalvageOutcome::NotSalvaged { note };
        }
    }
    let context = goal_diff_context(pool, &fresh, &dir, false).await;
    let Some((diff, _source)) = measure_goal_diff_at(
        &dir,
        &sha,
        context.trunk_tip.as_deref(),
        context.baseline.as_deref().or(Some(baseline)),
    )
    .await
    else {
        let note = format!(
            "{ahead} commit(s) past baseline could not be filtered ({verify_note}): no change \
             against trunk could be measured"
        );
        record_salvage_receipt(pool, &card.id, "salvage_filter_unmeasured", &note).await;
        return SalvageOutcome::NotSalvaged { note };
    };
    let current = Current {
        session: session.or_else(|| {
            fresh
                .metadata_json
                .get("worker_session_id")
                .and_then(|v| v.as_str())
                .map(str::to_string)
        }),
        tip: sha.clone(),
        dir,
        diff,
        verification: None,
        note: format!("no automated check could run against it ({verify_note})"),
    };
    match plan_landing(pool, &card.id, &current, true, calling_session_id).await {
        Plan::Land { chosen, basis } => {
            land_salvage_plan(
                pool,
                &fresh,
                ahead,
                verify_note,
                &current,
                &chosen,
                basis,
                calling_session_id,
            )
            .await
        }
        Plan::Escalate { chosen } => {
            let lines = review_findings_for_worker(&al::escalation_brief(&chosen.acceptance));
            let meta = &fresh.metadata_json;
            let queued = goal_transition::requeue_goal_with_meta(
                pool,
                &card.id,
                decisions::ACTOR_SYSTEM,
                current_attempt_count(meta),
                "the acceptance filter could not verify the candidate and a reviewer scored it \
                 below the landing bar: one escalated attempt requested",
                &[
                    (
                        al::ACCEPTANCE_ESCALATION_METADATA_KEY,
                        serde_json::json!(al::ACCEPTANCE_ESCALATION_LOW_SCORE),
                    ),
                    (REVIEW_FINDINGS_METADATA_KEY, serde_json::json!(lines)),
                ],
                false,
            )
            .await;
            match queued {
                Ok(()) => SalvageOutcome::Salvaged {
                    note: format!(
                        "salvaged {ahead} commit(s): unverified and scored below the landing \
                         bar, so the goal's one escalated attempt was requested"
                    ),
                },
                Err(e) => {
                    // User ruling 2026-10-19: below the bar and no escalated attempt
                    // after all: it never lands as a best effort.
                    let note = format!(
                        "{} (the escalated attempt could not be requested: {e})",
                        al::withheld_reason(&chosen.acceptance, WithholdReason::ReviewedBelowBar)
                    );
                    record_salvage_receipt(pool, &card.id, "salvage_unverified_withheld", &note)
                        .await;
                    SalvageOutcome::NotSalvaged { note }
                }
            }
        }
        // User ruling 2026-10-19: an `Unverified` salvage that may not land. Reviewed
        // below the bar: requeued with the reason and findings while an attempt
        // remains. Not reviewed, or nothing remains: not salvaged, with the
        // exact reason recorded.
        Plan::Withheld { chosen, why } => {
            let reason = al::withheld_reason(&chosen.acceptance, why);
            if single_owner_mode() {
                // Step 2: a concrete REQUEST_CHANGES gets the review repair round.
                let (failure, facts) = single_owner::withheld_failure(
                    &chosen.acceptance,
                    why,
                    &fresh.metadata_json,
                    &reason,
                );
                return match single_owner::fail_attempt(pool, &fresh, failure, &facts).await {
                    Ok(()) => SalvageOutcome::Salvaged { note: reason },
                    Err(note) => SalvageOutcome::NotSalvaged {
                        note: format!("{reason} ({note})"),
                    },
                };
            }
            let room = match why {
                WithholdReason::ReviewedBelowBar => redispatch_room(pool, &fresh).await,
                WithholdReason::NotReviewed => Err("no reviewer score round could run".to_string()),
            };
            if room.is_ok() {
                let mut brief = vec![reason.clone()];
                brief.extend(
                    chosen
                        .acceptance
                        .findings
                        .iter()
                        .map(|finding| format!("Reviewer finding: {finding}")),
                );
                let lines = review_findings_for_worker(&brief);
                let queued = goal_transition::requeue_goal_with_meta(
                    pool,
                    &card.id,
                    decisions::ACTOR_SYSTEM,
                    current_attempt_count(&fresh.metadata_json),
                    &reason,
                    &[(REVIEW_FINDINGS_METADATA_KEY, serde_json::json!(lines))],
                    false,
                )
                .await;
                if queued.is_ok() {
                    return SalvageOutcome::Salvaged {
                        note: format!(
                            "salvaged {ahead} commit(s) without landing them: {reason}; the goal \
                             was requeued with the reviewer's findings"
                        ),
                    };
                }
            }
            let note = format!("{reason} ({ahead} commit(s) not landed)");
            record_salvage_receipt(pool, &card.id, "salvage_unverified_withheld", &note).await;
            SalvageOutcome::NotSalvaged { note }
        }
        Plan::Failed { acceptance } => {
            let reasons = acceptance.reasons.join("; ");
            if single_owner_mode() {
                return match single_owner::fail_attempt(
                    pool,
                    &fresh,
                    single_owner::Failure::FailedChecks,
                    &single_owner::execution_facts(&acceptance),
                )
                .await
                {
                    Ok(()) => SalvageOutcome::Salvaged { note: reasons },
                    Err(note) => SalvageOutcome::NotSalvaged { note },
                };
            }
            let lines = review_findings_for_worker(&al::failing_facts_brief(&acceptance));
            let room = redispatch_room(pool, &fresh).await;
            match room {
                Ok(()) => {
                    // X6a: the requeued attempt is the stronger worker's when
                    // the goal's one escalated attempt is still available.
                    let mut patch = vec![(REVIEW_FINDINGS_METADATA_KEY, serde_json::json!(lines))];
                    if escalation_available(pool, &fresh, true).await {
                        patch.push((
                            al::ACCEPTANCE_ESCALATION_METADATA_KEY,
                            serde_json::json!(al::ACCEPTANCE_ESCALATION_FAIL),
                        ));
                    }
                    let queued = goal_transition::requeue_goal_with_meta(
                        pool,
                        &card.id,
                        decisions::ACTOR_SYSTEM,
                        current_attempt_count(&fresh.metadata_json),
                        &format!("the acceptance filter failed this candidate: {reasons}"),
                        &patch,
                        false,
                    )
                    .await;
                    match queued {
                        Ok(()) => SalvageOutcome::Salvaged {
                            note: format!(
                                "salvaged {ahead} commit(s): the acceptance filter failed them \
                                 ({reasons}); the goal was requeued with the failing facts"
                            ),
                        },
                        Err(e) => {
                            let note = format!(
                                "the acceptance filter failed {ahead} commit(s) ({reasons}) and \
                                 the goal could not be requeued: {e}"
                            );
                            record_salvage_receipt(pool, &card.id, "salvage_filter_failed", &note)
                                .await;
                            SalvageOutcome::NotSalvaged { note }
                        }
                    }
                }
                Err(why) => {
                    let note = format!(
                        "the acceptance filter failed {ahead} commit(s) ({reasons}) and no \
                         attempt remains ({why})"
                    );
                    record_salvage_receipt(pool, &card.id, "salvage_filter_failed", &note).await;
                    SalvageOutcome::NotSalvaged { note }
                }
            }
        }
    }
}

// ── filter first (U1 / U2, b19) ─────────────────────────────────────────────

/// The best existing attempt tip that carries a diff and has not been judged.
struct UnjudgedTip {
    tip: String,
    session: String,
    dir: std::path::PathBuf,
    baseline: String,
    ahead: u64,
}

/// The goal's best recorded attempt tip when it carries a diff against the
/// baseline and the acceptance filter has not judged it yet. `None`: no tip,
/// no diff (nothing to judge: the caller continues as it always did), or
/// already judged (its result is on the candidate log, the receipt counts it,
/// and judging it again would only re-run the baseline command).
async fn unjudged_best_tip(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card: &cards::Card,
) -> Option<UnjudgedTip> {
    let tips = attempt_tips_from_meta(&card.metadata_json);
    let best = best_attempt_tip(&tips)?.clone();
    let judged = al::candidates_from_log(&card.metadata_json)
        .iter()
        .any(|c| c.tip == best.commit && c.acceptance.is_some());
    if judged {
        return None;
    }
    let evidence = |key: &str| {
        card.metadata_json
            .pointer(&format!("/dispatch_evidence/{key}"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let (baseline, worktree) = match resolve_goal_baseline_and_worktree(pool, &card.metadata_json)
        .await
        .ok()
        .flatten()
    {
        Some(found) => found,
        None => (evidence("baseline_commit")?, evidence("worktree_path")?),
    };
    let fallback = std::path::PathBuf::from(worktree);
    let mut dir = dir_for_tip(pool, card, Some(best.session_id.as_str()), &fallback).await;
    if !dir.is_dir() {
        // The attempt's worktree is gone: any checkout of the repository
        // reads the commit, and the project's own root is one.
        dir = crate::projects::get_project(pool, &card.project_id)
            .await
            .ok()
            .flatten()
            .and_then(|project| project.root_path)
            .map(std::path::PathBuf::from)
            .filter(|path| path.is_dir())?;
    }
    let context = goal_diff_context(pool, card, &dir, false).await;
    let (diff, _source) = measure_goal_diff_at(
        &dir,
        &best.commit,
        context.trunk_tip.as_deref(),
        context.baseline.as_deref().or(Some(baseline.as_str())),
    )
    .await?;
    if diff.trim().is_empty() {
        return None;
    }
    let ahead = git_in_worktree(
        &dir,
        &[
            "rev-list",
            "--count",
            &format!("{baseline}..{}", best.commit),
        ],
    )
    .await
    .ok()
    .and_then(|n| n.trim().parse::<u64>().ok())
    .unwrap_or(1);
    Some(UnjudgedTip {
        tip: best.commit,
        session: best.session_id,
        dir,
        baseline,
        ahead,
    })
}

/// The landing policy of this process.
///
/// - User ruling 2026-11-08 ("never push work that it isn't confident about"):
///   every product landing, interactive or headless, uses
///   [`al::LandingPolicy::confident`]: a filter pass or an explicit APPROVE
///   from the final reviewer, nothing else.
/// - User ruling 2026-10-22 ("benchmark/headless only"), now limited to
///   benchmark submission: the legacy unattended rule (an UNCERTAIN score, a
///   penalised approval or best effort lands) applies only when BOTH an
///   installed headless dispatch policy has auto-land on AND the eval driver
///   set [`al::UNATTENDED_BEST_EFFORT_ENV`] to `1`. Its landings are graded
///   submissions, and each records its basis, so the confident subset is
///   reported separately.
fn landing_policy() -> al::LandingPolicy {
    let headless_auto_land = headless_dispatch_policy_config().is_some_and(|c| c.auto_land);
    let env_on = std::env::var(al::UNATTENDED_BEST_EFFORT_ENV)
        .map(|v| v.trim() == "1")
        .unwrap_or(false);
    let bar = std::env::var(al::UNVERIFIED_LAND_SCORE_ENV)
        .ok()
        .and_then(|v| v.trim().parse::<f64>().ok());
    landing_policy_for(headless_auto_land, env_on, bar)
}

/// Pure: [`landing_policy`] from its inputs. The landing bar override only
/// applies under the headless auto-land policy; on a product run it may raise
/// the confident bar but never lower it.
fn landing_policy_for(
    headless_auto_land: bool,
    env_on: bool,
    bar: Option<f64>,
) -> al::LandingPolicy {
    if headless_auto_land && env_on {
        let policy = al::LandingPolicy::unattended();
        return match bar {
            Some(score) => policy.with_unverified_land_score(score),
            None => policy,
        };
    }
    let policy = al::LandingPolicy::confident();
    match bar {
        Some(score) if headless_auto_land && score > policy.unverified_land_score => {
            policy.with_unverified_land_score(score)
        }
        _ => policy,
    }
}

/// A run-end salvage may revisit a candidate whose worker already moved the
/// goal to Review. Reuse its guarded approval path instead of attempting the
/// invalid Review -> Review transition used for an in-progress salvage.
#[allow(clippy::too_many_arguments)]
async fn land_salvage_plan(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card: &cards::Card,
    ahead: u64,
    verify_note: &str,
    current: &Current,
    chosen: &Chosen,
    basis: LandingBasis,
    calling_session_id: Option<&str>,
) -> SalvageOutcome {
    if let Err(note) = require_native_acceptance_binding(
        pool,
        &card.id,
        &chosen.tip,
        chosen.native_binding.as_ref(),
    )
    .await
    {
        return SalvageOutcome::NotSalvaged { note };
    }
    if matches!(
        goal_state_for_card(pool, &card.id).await,
        Ok(GoalState::Review)
    ) {
        let decision =
            match decisions::find_open_decision_for_goal(pool, &card.id, "approve_review").await {
                Ok(Some(decision)) => decision,
                Ok(None) => {
                    return SalvageOutcome::NotSalvaged {
                        note: "the goal is in Review without an open approval decision".to_string(),
                    }
                }
                Err(note) => {
                    return SalvageOutcome::NotSalvaged {
                        note: note.to_string(),
                    }
                }
            };
        land_from_review(
            pool,
            &decision.id,
            card,
            current,
            chosen,
            basis,
            true,
            calling_session_id,
        )
        .await;
        let landed = matches!(
            goal_state_for_card(pool, &card.id).await,
            Ok(GoalState::Complete)
        ) && fresh_card(pool, &card.id).await.is_some_and(|updated| {
            updated
                .metadata_json
                .pointer("/dispatch_evidence/landing/outcome")
                .and_then(serde_json::Value::as_str)
                == Some("landed")
        });
        let note = if landed {
            "the acceptance filter's selected candidate was landed from Review"
        } else {
            "the acceptance filter selected a candidate, but the guarded Review landing did not reach the trunk"
        }.to_string();
        record_salvage_receipt(
            pool,
            &card.id,
            if landed {
                "salvaged_from_review_by_filter"
            } else {
                "salvage_land_refused"
            },
            &note,
        )
        .await;
        return if landed {
            SalvageOutcome::Salvaged { note }
        } else {
            SalvageOutcome::NotSalvaged { note }
        };
    }
    record_landing_basis(pool, &card.id, chosen, basis).await;
    if let Err(why) = point_evidence_at(pool, card, current, chosen).await {
        let note = format!(
            "the acceptance filter chose candidate {} but the goal could not be pointed \
         at it: {why}",
            short(&chosen.tip)
        );
        record_salvage_receipt(pool, &card.id, "salvage_filter_repoint_failed", &note).await;
        return SalvageOutcome::NotSalvaged { note };
    }
    let label = basis.label();
    land_salvage_approved_by_reviewer(
        pool,
        card,
        ahead,
        verify_note,
        SalvageReviewerApproval {
            native_binding: chosen.native_binding.as_ref(),
            checked: "the deterministic acceptance filter decided; no reviewer gate",
            reviewer_provider: "acceptance_filter",
            reviewer_model: &label,
        },
        calling_session_id,
    )
    .await
}

/// Whether [`filter_best_tip_first`] has a tip to judge.
pub(super) async fn has_unjudged_best_tip(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card: &cards::Card,
) -> bool {
    unjudged_best_tip(pool, card).await.is_some()
}

/// U1 / U2 (b19 pytest-7432, pytest-7982): in `filters` mode the goal's best
/// existing tip goes to the acceptance filter BEFORE any same-model
/// continuation or terminal failure. The old order spent a continuation on a
/// correct, committed one-line fix because the repo under test could not
/// verify itself, the continuation and the next attempt committed nothing, the
/// zero-progress streak and the dispatch allowance ran out, and the goal
/// `failed` with `acceptance mode=filters pass=0 unverified=0 fail=0`: the
/// filter never saw the candidate the hidden tests accept.
///
/// Judges the best recorded attempt tip exactly as a stalled attempt's
/// salvage does ([`salvage_by_filter`]): lands it, asks for the one escalated
/// attempt, or re-dispatches it with the failing facts when it fails and an
/// attempt remains. `None` when there is nothing to judge (legacy mode, no
/// tip, no diff, an already judged tip): the caller continues as before.
/// `Some(outcome)` when the filter ran; a `Salvaged` outcome means it took the
/// goal over, `NotSalvaged` that it could not land it (the caller's own
/// failure path then follows, with the judgement on the receipt).
pub(super) async fn filter_best_tip_first(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card: &cards::Card,
    why: &str,
    calling_session_id: Option<&str>,
) -> Option<SalvageOutcome> {
    if !al::filters_mode() || !headless_dispatch_policy_config().is_some_and(|c| c.auto_land) {
        return None;
    }
    let best = unjudged_best_tip(pool, card).await?;
    tracing::info!(
        target: "permagentd::brain",
        goal_id = %card.id,
        tip = %short(&best.tip),
        "acceptance filter first ({why}): judging the best attempt tip {} before any \
         continuation or failure",
        short(&best.tip)
    );
    // Landing acts on the card's evidence: make it name this tip.
    let recorded = card
        .metadata_json
        .pointer("/dispatch_evidence/head_commit")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    if recorded.as_deref() != Some(best.tip.as_str()) {
        let target = GoalBranchTip {
            sha: best.tip.clone(),
            actual_tip: best.tip.clone(),
            recorded,
            dir: best.dir.clone(),
            skipped_checkpoints: Vec::new(),
            selected_session: Some(best.session.clone()),
        };
        if let Err(e) = sync_goal_evidence_to_tip(pool, card, &target).await {
            tracing::warn!(
                target: "permagentd::brain",
                goal_id = %card.id,
                "could not point the goal's evidence at its best tip before filtering: {e}"
            );
        }
    }
    let fresh = fresh_card(pool, &card.id)
        .await
        .unwrap_or_else(|| card.clone());
    let note = format!("no verified pass bound to it; the acceptance filter decides ({why})");
    Some(
        salvage_by_filter_at(
            pool,
            &fresh,
            best.ahead,
            &note,
            best.dir,
            best.tip,
            Some(best.session),
            &best.baseline,
            calling_session_id,
        )
        .await,
    )
}

#[cfg(test)]
mod tests {

    #[test]
    fn pairwise_diffs_keep_only_source_hunks() {
        let diff = "diff --git a/src/x.py b/src/x.py\n+fix\ndiff --git a/tests/test_x.py b/tests/test_x.py\n+test\ndiff --git a/CHANGES b/CHANGES\n+note\n";
        let kept = source_hunks_only(diff);
        assert!(kept.contains("+fix"));
        assert!(!kept.contains("+test"));
        assert!(!kept.contains("+note"));
        let only_tests = "diff --git a/tests/t.py b/tests/t.py\n+t\n";
        assert_eq!(source_hunks_only(only_tests), only_tests);
    }
    use super::*;

    /// User ruling 2026-10-22: the unattended best-effort landing is on only for a
    /// headless auto-land process the eval driver flagged; the interactive
    /// app (no headless policy) and an unflagged headless run keep the veto.
    /// Since 2026-11-08 every other run is held to the confident policy.
    #[test]
    fn unattended_best_effort_needs_headless_auto_land_and_the_eval_flag() {
        assert!(landing_policy_for(true, true, None).unattended_best_effort);
        assert!(!landing_policy_for(false, true, None).unattended_best_effort);
        assert!(!landing_policy_for(true, false, None).unattended_best_effort);
        assert!(!landing_policy_for(false, false, None).unattended_best_effort);
        // The bar override is a headless-only knob and never lowers below a
        // sane value; interactive sessions ignore it entirely.
        assert_eq!(
            landing_policy_for(true, false, Some(1.5)).unverified_land_score,
            1.5
        );
        assert_eq!(
            landing_policy_for(true, true, Some(0.9)).unverified_land_score,
            0.9
        );
        assert_eq!(
            landing_policy_for(false, false, Some(1.5)).unverified_land_score,
            al::CONFIDENT_REVIEW_SCORE
        );
        assert_eq!(
            landing_policy_for(true, true, Some(f64::NAN)).unverified_land_score,
            al::ACCEPTANCE_UNVERIFIED_LAND_SCORE
        );
    }

    /// User ruling 2026-11-08: product runs (interactive, or headless without
    /// the eval flag) land only on a filter pass or an explicit APPROVE, never
    /// a penalised candidate or best effort, and no override lowers that bar.
    #[test]
    fn product_runs_are_held_to_the_confident_policy() {
        for (headless, env_on) in [(false, false), (false, true), (true, false)] {
            let policy = landing_policy_for(headless, env_on, None);
            assert_eq!(
                policy,
                al::LandingPolicy::confident(),
                "{headless} {env_on}"
            );
            assert!(!policy.unattended_best_effort && !policy.land_penalised);
        }
        assert_eq!(
            landing_policy_for(true, false, Some(0.5)).unverified_land_score,
            al::CONFIDENT_REVIEW_SCORE,
            "an override cannot lower the confident bar"
        );
        assert_eq!(
            landing_policy_for(true, true, None),
            al::LandingPolicy::unattended()
        );
    }

    #[tokio::test]
    #[serial_test::serial(receipts_global_registry, headless_dispatch_policy)]
    async fn unverified_fallback_score_refusal_is_journaled_before_provider_selection() {
        let root = tempfile::tempdir().unwrap();
        let root_text = root.path().to_str().unwrap().to_string();
        let _env = env_lock::lock_env([("PERMAGENT_PATH_ROOT", Some(root_text.as_str()))]);

        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        crate::session::spectral_schema::init_spectral_db(&pool)
            .await
            .unwrap();
        let project_id = crate::projects::PERSONAL_PROJECT_ID.to_string();
        cards::seed_goal_columns(&pool, &project_id).await.unwrap();
        let ready = cards::get_goal_column(&pool, &project_id, "ready")
            .await
            .unwrap()
            .unwrap();

        let missing_session_id = uuid::Uuid::new_v4().to_string();
        let task_contract = "Fix the acceptance marker. Acceptance Criteria:\n- marker is present";
        let metadata = serde_json::json!({
            TASK_CONTRACT_METADATA_KEY: {"text": task_contract},
            "acceptance_criteria": ["marker is present"],
            "worker_session_id": missing_session_id,
        });
        let card = cards::create_card(
            &pool,
            cards::CreateCard {
                project_id,
                title: "Fix the acceptance marker".to_string(),
                description: Some(task_contract.to_string()),
                card_type: Some("goal".to_string()),
                column_id: Some(ready.id),
                created_by: None,
                metadata_json: Some(metadata),
            },
        )
        .await
        .unwrap();

        let tip = "0123456789abcdef0123456789abcdef01234567".to_string();
        let current = Current {
            session: None,
            tip: tip.clone(),
            dir: root.path().to_path_buf(),
            diff: "diff --git a/marker b/marker\n+fixed\n".to_string(),
            verification: None,
            note: "no deterministic pass evidence".to_string(),
        };
        let acceptance = CandidateAcceptance {
            outcome: Some(LandingTier::Unverified),
            reasons: vec!["acceptance filters were inconclusive".to_string()],
            ..CandidateAcceptance::default()
        };

        crate::receipts::begin_run();
        struct EndRun;
        impl Drop for EndRun {
            fn drop(&mut self) {
                crate::receipts::end_run();
            }
        }
        let _end_run = EndRun;
        let scored = score_candidate(&pool, &card, &current, &acceptance, false, None).await;
        assert_eq!(
            scored.score, None,
            "the missing native original binding must refuse the review before provider selection"
        );
        assert_eq!(
            scored.findings,
            vec!["No native original goal binding".to_string()],
            "native lineage admission must fail before reviewer provider discovery"
        );
        assert!(
            scored.native_binding.is_none(),
            "refused review cannot mint landing authority"
        );

        let updated = cards::get_card(&pool, &card.id).await.unwrap().unwrap();
        let decisions = updated.metadata_json["candidate_log"][0]["decisions"]
            .as_array()
            .expect("score_candidate should append the review decision");
        assert!(
            decisions
                .iter()
                .any(|decision| { decision["head"] == tip && decision["outcome"] == "scored" }),
            "fallback score should retain the reviewed head and scored outcome: {decisions:?}"
        );

        let journal_text =
            std::fs::read_to_string(crate::agents::platform_extensions::step_journal::log_path())
                .unwrap();
        let rows: Vec<serde_json::Value> = journal_text
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert!(
            rows.iter().any(|row| {
                row["goal_id"] == card.id
                    && row["step"] == "score"
                    && row["outcome"]["behavior"] == "no_verdict"
            }),
            "actual fallback score step must be journaled: {rows:?}"
        );
    }

    /// A tracked goal with no native binding, chosen on a best-effort basis,
    /// is withheld before anything is written: no "pass" verdict (so the
    /// owner's pre-check does not see one), no evidence re-point.
    #[tokio::test]
    async fn a_best_effort_basis_on_a_tracked_goal_writes_no_pass_verdict() {
        use super::super::tests::{setup_goal_in_state, test_pool};
        let pool = test_pool().await;
        let card = setup_goal_in_state(&pool, "review", 1).await;
        sqlx::query(
            "INSERT INTO goal_execution_bindings(goal_id,project_id,authority) \
             VALUES(?,?,'legacy_unverified')",
        )
        .bind(&card.id)
        .bind(&card.project_id)
        .execute(&pool)
        .await
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let tip = "0123456789abcdef0123456789abcdef01234567".to_string();
        let current = Current {
            session: None,
            tip: tip.clone(),
            dir: dir.path().to_path_buf(),
            diff: "diff --git a/a b/a\n+change".into(),
            verification: None,
            note: String::new(),
        };
        let chosen = Chosen {
            native_binding: None,
            tip: tip.clone(),
            session: None,
            dir: dir.path().to_path_buf(),
            acceptance: CandidateAcceptance {
                outcome: Some(LandingTier::Unverified),
                ..CandidateAcceptance::default()
            },
            selector: None,
        };
        let before = cards::get_card(&pool, &card.id).await.unwrap().unwrap();

        land_from_review(
            &pool,
            "decision-1",
            &card,
            &current,
            &chosen,
            LandingBasis::UnverifiedBestEffort,
            true,
            None,
        )
        .await;

        let after = cards::get_card(&pool, &card.id).await.unwrap().unwrap();
        assert_eq!(after.column_id, before.column_id);
        assert_eq!(
            after.metadata_json.get("dispatch_evidence"),
            before.metadata_json.get("dispatch_evidence")
        );
        let status = crate::decisions_effects::approve_review_verification_status(&pool, &card.id)
            .await
            .unwrap();
        assert_ne!(status, "pass");
        let note = &after.metadata_json[crate::goal_candidates::OWNER_REVIEW_REQUIRED_METADATA_KEY];
        assert_eq!(note["source"], "acceptance_filter", "{note}");
    }

    #[tokio::test]
    async fn native_filter_only_landing_refuses_before_receipt_or_decision_mutation() {
        use super::super::tests::{setup_goal_in_state, test_pool};
        let pool = test_pool().await;
        let card = setup_goal_in_state(&pool, "review", 1).await;
        sqlx::query("INSERT INTO goal_execution_bindings(goal_id,project_id,authority,root_status) VALUES(?,?,'native','resolved')")
            .bind(&card.id).bind(&card.project_id).execute(&pool).await.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let tip = "0123456789abcdef0123456789abcdef01234567".to_string();
        let current = Current {
            session: None,
            tip: tip.clone(),
            dir: dir.path().to_path_buf(),
            diff: "diff --git a/a b/a\n+change".into(),
            verification: None,
            note: String::new(),
        };
        let chosen = Chosen {
            native_binding: None,
            tip: tip.clone(),
            session: None,
            dir: dir.path().to_path_buf(),
            acceptance: CandidateAcceptance {
                outcome: Some(LandingTier::Pass),
                score: Some(al::REVIEW_SCORE_APPROVE),
                ..CandidateAcceptance::default()
            },
            selector: None,
        };
        let before = cards::get_card(&pool, &card.id).await.unwrap().unwrap();
        let decisions_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM decisions")
            .fetch_one(&pool)
            .await
            .unwrap();
        land_from_review(
            &pool,
            "not-an-authority",
            &card,
            &current,
            &chosen,
            LandingBasis::UnverifiedBestEffort,
            true,
            None,
        )
        .await;
        let outcome = land_salvage_plan(
            &pool,
            &card,
            1,
            "stored approval",
            &current,
            &chosen,
            LandingBasis::UnverifiedBestEffort,
            None,
        )
        .await;
        assert!(matches!(outcome, SalvageOutcome::NotSalvaged { ref note }
            if note.contains("live Approved review binding")));
        assert!(complete_verified_no_change(
            &pool,
            &card,
            &tip,
            &tip,
            serde_json::json!({"reviewer":"stored/approval"}),
            true,
            None
        )
        .await
        .is_err());
        let after = cards::get_card(&pool, &card.id).await.unwrap().unwrap();
        assert_eq!(after.column_id, before.column_id);
        assert_eq!(after.metadata_json, before.metadata_json);
        let decisions_after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM decisions")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(decisions_after, decisions_before);
    }

    async fn filtered_salvage_review_fixture(approval_session: Option<&str>) {
        use super::super::tests::{
            git_v1, setup_goal_in_state, test_pool, v1_repo_with_finished_goal_branch,
            v1_stamp_dispatch_evidence, v2_review_decision,
        };
        let run_id = "filtered-review-salvage";
        let (repo, head) = v1_repo_with_finished_goal_branch(run_id);
        let original = git_v1(repo.path(), &["rev-parse", "HEAD"]);
        let pool = test_pool().await;
        sqlx::query("UPDATE projects SET root_path = ? WHERE id = ?")
            .bind(repo.path().to_str().unwrap())
            .bind(crate::projects::PERSONAL_PROJECT_ID)
            .execute(&pool)
            .await
            .unwrap();
        let card = setup_goal_in_state(&pool, "review", 1).await;
        v1_stamp_dispatch_evidence(&pool, &card.id, run_id, &head).await;
        if let Some(session) = approval_session {
            v2_review_decision(&pool, &card.id, Some(session)).await;
        }
        if approval_session == Some("different-coordinator") {
            // A stale success receipt must not turn a refused approval into success.
            let mut evidence = cards::get_card(&pool, &card.id)
                .await
                .unwrap()
                .unwrap()
                .metadata_json["dispatch_evidence"]
                .clone();
            evidence["landing"] = serde_json::json!({"outcome": "landed"});
            cards::set_goal_dispatch_evidence(&pool, &card.id, evidence)
                .await
                .unwrap();
        }
        let card = cards::get_card(&pool, &card.id).await.unwrap().unwrap();
        let current = Current {
            session: None,
            tip: head.clone(),
            dir: repo.path().to_path_buf(),
            diff: "diff --git a/work.txt b/work.txt\n+the goal's work\n".into(),
            verification: None,
            note: "no deterministic pass".into(),
        };
        let chosen = Chosen {
            native_binding: None,
            tip: head.clone(),
            session: None,
            dir: repo.path().to_path_buf(),
            acceptance: CandidateAcceptance {
                outcome: Some(LandingTier::Unverified),
                ..CandidateAcceptance::default()
            },
            selector: None,
        };
        let outcome = land_salvage_plan(
            &pool,
            &card,
            1,
            "no automatic check",
            &current,
            &chosen,
            LandingBasis::UnverifiedBestEffort,
            Some("coordinator"),
        )
        .await;
        let expected_land = approval_session == Some("coordinator");
        assert_eq!(
            matches!(outcome, SalvageOutcome::Salvaged { .. }),
            expected_land,
            "{outcome:?}"
        );
        assert_eq!(
            git_v1(repo.path(), &["rev-parse", "HEAD"]),
            if expected_land { head } else { original }
        );
        assert_eq!(
            goal_state_for_card(&pool, &card.id).await.unwrap(),
            if expected_land {
                GoalState::Complete
            } else {
                GoalState::Review
            }
        );
        if expected_land {
            let updated = cards::get_card(&pool, &card.id).await.unwrap().unwrap();
            assert_eq!(
                updated
                    .metadata_json
                    .pointer("/dispatch_evidence/verdict/source")
                    .and_then(serde_json::Value::as_str),
                Some("headless_auto_acceptance_filter")
            );
            assert!(updated
                .metadata_json
                .get(goal_transition::UNVERIFIED_REVIEWER_APPROVAL_METADATA_KEY)
                .is_none());
            assert!(
                decisions::find_open_decision_for_goal(&pool, &card.id, "approve_review")
                    .await
                    .unwrap()
                    .is_none()
            );
        }
    }

    #[tokio::test]
    async fn filtered_salvage_lands_candidate_already_in_review() {
        filtered_salvage_review_fixture(Some("coordinator")).await;
    }

    #[tokio::test]
    async fn filtered_salvage_review_preserves_session_proof_guard() {
        filtered_salvage_review_fixture(Some("different-coordinator")).await;
    }

    #[tokio::test]
    async fn filtered_salvage_review_without_open_decision_stays_unlanded() {
        filtered_salvage_review_fixture(None).await;
    }

    #[test]
    fn x4_short_is_total() {
        assert_eq!(short("abcdef1234"), "abcdef1");
        assert_eq!(short("abc"), "abc");
    }

    /// Step 2c: only the deciding (last) UNCERTAIN round's host-checked
    /// findings count.
    #[test]
    fn step2c_deciding_uncertain_findings_come_from_the_last_uncertain_round() {
        let key = super::super::UNCERTAIN_FINDINGS_KEY;
        let reviews = vec![
            serde_json::json!({"round": 1, "outcome": "uncertain", key: ["[SPEC] a:1: early (x) [host check: ok]"]}),
            serde_json::json!({"round": 2, "outcome": "errored"}),
            serde_json::json!({"round": 3, "outcome": "uncertain", key: ["[CORRECTNESS] b:2: late (y) [host check: ok]"]}),
        ];
        assert_eq!(
            deciding_uncertain_findings(&reviews),
            vec!["[CORRECTNESS] b:2: late (y) [host check: ok]".to_string()]
        );
        // The strongest reviewer named nothing checkable: no repair round.
        let mut silent = reviews.clone();
        silent[2] = serde_json::json!({"round": 3, "outcome": "uncertain"});
        assert!(deciding_uncertain_findings(&silent).is_empty());
        assert!(deciding_uncertain_findings(&[]).is_empty());
        let approved = vec![serde_json::json!({"outcome": "approved"})];
        assert!(deciding_uncertain_findings(&approved).is_empty());
    }

    /// Trial 8 follow-up (2026-11-10): an escalated APPROVE that disputes an
    /// escalated REQUEST_CHANGES, with no final adjudicator, leaves the last
    /// scored label an approval on a review that did not approve. It scores
    /// UNCERTAIN, never the landing score.
    #[test]
    fn an_approval_label_never_scores_a_review_that_did_not_approve() {
        let labels = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let disputed = labels(&["request_changes", "approved"]);
        assert_eq!(
            review_run_score(&disputed, false),
            Some(al::REVIEW_SCORE_UNCERTAIN)
        );
        let adjudicated = labels(&["request_changes", "approved", "approved"]);
        assert_eq!(
            review_run_score(&adjudicated, true),
            Some(al::REVIEW_SCORE_APPROVE)
        );
        let unanswered = labels(&["request_changes", "approved", "errored"]);
        assert_eq!(
            review_run_score(&unanswered, false),
            Some(al::REVIEW_SCORE_UNCERTAIN)
        );
        // Everything else scores as before.
        let agreed = labels(&["request_changes", "request_changes"]);
        assert_eq!(
            review_run_score(&agreed, false),
            Some(al::REVIEW_SCORE_REQUEST_CHANGES)
        );
        let unsure = labels(&["uncertain", "errored"]);
        assert_eq!(
            review_run_score(&unsure, false),
            Some(al::REVIEW_SCORE_UNCERTAIN)
        );
        assert_eq!(review_run_score(&labels(&["errored"]), false), None);
        assert_eq!(review_run_score(&[], true), Some(al::REVIEW_SCORE_APPROVE));
    }

    /// The worker's final text is read from a stored message's text items;
    /// thinking and tool calls are not its message.
    #[test]
    fn no_change_final_message_text_is_the_text_items_only() {
        let row = serde_json::json!([
            {"type": "thinking", "thinking": "NO_CHANGE_NEEDED: hidden", "signature": ""},
            {"type": "text", "text": "Checked.\nNO_CHANGE_NEEDED: src/a.rs:1"},
            {"type": "toolRequest", "id": "1", "toolCall": {"status": "success"}},
        ])
        .to_string();
        assert_eq!(
            message_text(&row).as_deref(),
            Some("Checked.\nNO_CHANGE_NEEDED: src/a.rs:1")
        );
        let tool_only = serde_json::json!([{"type": "toolRequest", "id": "1"}]).to_string();
        assert_eq!(message_text(&tool_only), None);
        assert_eq!(message_text("not json"), None);
        assert_eq!(message_text("[{\"type\":\"text\",\"text\":\"  \"}]"), None);
    }
}
