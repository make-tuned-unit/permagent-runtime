//! Lane N (DAG X, ruling 16): the best-of partner attempt, from start to end.
//!
//! A child of `orchestrator`, like `acceptance_wiring`, so it can use the
//! checkpoint, tip-recording and completion machinery that module keeps
//! private. Reached only from `dispatch_goal_fn`, and only with
//! `PERMAGENT_BEST_OF=2` in a headless filters-mode run
//! ([`bo::wants_partner`]); with the default of 1 nothing here runs.
//!
//! The partner is a second worker of the SAME goal card. The card keeps its one
//! claim, execution receipt and state: the primary attempt is still the one the
//! card names as `worker_session_id`, and the primary's completion tracker is
//! still the only thing that moves the card, except in one case (below). The
//! partner:
//!
//! 1. charges the goal's headless dispatch allowance one unit
//!    ([`goal_transition::claim_extra_headless_dispatch`]) and refuses to
//!    start without one; its session joins `worker_session_ids`, so the
//!    goal's token budget counts its spend, and it shares the dispatching
//!    turn's durable budget task (the task copy keeps `budget_task_id`);
//! 2. runs in a fresh worktree off the same seed with the same brief, and
//!    never sees the primary's transcript or tip;
//! 3. when it ends, checkpoints and records its tip on the candidate log
//!    exactly like any attempt ([`record_attempt_tip`]); the primary's
//!    `plan_landing` is waiting for it and judges the tip with the filters.
//!    When the primary has already left the goal in Ready (nothing is
//!    waiting), the partner's end judges the tips itself (lane S);
//! 4. ends the goal itself only in the one case of an OUTRIGHT acceptance
//!    while the primary is still running: its tip passes every filter. Then
//!    the primary is stopped (process group / cancellation token) and its
//!    tracker steps aside; the partner becomes the goal's attempt and settles
//!    it through the ordinary completion handler, so the landing is the
//!    unchanged filters-mode one. The mirror case, the primary accepted
//!    first, is `plan_landing` stopping the partner.

use super::*;

use crate::agents::platform_extensions::acceptance_landing as al;
use crate::agents::platform_extensions::best_of_attempts::{
    self as bo, Attempt, BEST_OF_PARTNER_LOG_KEY, BEST_OF_PARTNER_METADATA_KEY,
};

/// Reserve the goal's partner and start it in the background. Called by
/// `dispatch_goal_fn` once the primary attempt's claim is final; the partner's
/// worker spawn (which can prepare a whole environment) never delays the
/// dispatch's return. `budget` is the headless allowance the partner is
/// charged to.
#[allow(clippy::too_many_arguments)]
pub(super) fn start_partner(
    pool: sqlx::Pool<sqlx::Sqlite>,
    card_id: String,
    project_id: String,
    engine: Box<dyn goal_engine::GoalEngine>,
    task: goal_engine::GoalTask,
    primary_session: String,
    auto_land: bool,
    budget: goal_transition::HeadlessDispatchBudget,
) {
    // Reserved before the spawn so a primary that ends first still knows a
    // partner is coming and waits for it.
    bo::reserve_partner(&card_id, task.timeout);
    tokio::spawn(async move {
        run_partner(
            pool,
            card_id,
            project_id,
            engine,
            task,
            primary_session,
            auto_land,
            budget,
        )
        .await;
    });
}

#[allow(clippy::too_many_arguments)]
async fn run_partner(
    pool: sqlx::Pool<sqlx::Sqlite>,
    card_id: String,
    project_id: String,
    engine: Box<dyn goal_engine::GoalEngine>,
    task: goal_engine::GoalTask,
    primary_session: String,
    auto_land: bool,
    budget: goal_transition::HeadlessDispatchBudget,
) {
    if let Err(why) = claim_allowance(&pool, &card_id, &primary_session, &budget).await {
        tracing::info!(
            target: "permagentd::brain",
            goal_id = %card_id,
            "best-of: no partner attempt for this goal: {why}"
        );
        bo::finish_partner(&card_id);
        return;
    }
    if goal_cancelled_by_user(&card_id) {
        refund_allowance(&pool, &card_id, &budget).await;
        bo::finish_partner(&card_id);
        return;
    }
    // `PERMAGENT_BEST_OF_SEQUENTIAL=1`: start only after the primary attempt
    // has ended, so the two attempts never compete for the machine (bo2-a,
    // 2026-10-31: concurrent attempts ran much longer and their union solved
    // fewer tasks than one single attempt).
    if sequential_partners() {
        wait_for_primary_end(&pool, &card_id, &primary_session, task.timeout).await;
        if goal_cancelled_by_user(&card_id) {
            refund_allowance(&pool, &card_id, &budget).await;
            bo::finish_partner(&card_id);
            return;
        }
    }
    let work = match engine.spawn(task).await {
        Ok(work) => work,
        Err(why) => {
            tracing::warn!(
                target: "permagentd::brain",
                goal_id = %card_id,
                "best-of: the partner attempt could not start ({why}); its allowance is refunded"
            );
            refund_allowance(&pool, &card_id, &budget).await;
            bo::finish_partner(&card_id);
            return;
        }
    };
    let goal_engine::DispatchedWork {
        run_id: session_id,
        join,
        kill,
        served_model,
        ..
    } = work;
    record_served_model(
        &pool,
        &card_id,
        &session_id,
        served_model.as_ref(),
        "partner",
    )
    .await;
    bo::attach_partner(&card_id, &session_id, kill);
    bo::note_attempt();
    // A cancel that arrived while the worker was starting.
    if goal_cancelled_by_user(&card_id) {
        bo::kill_partner(&card_id);
    }
    register_partner(&pool, &card_id, &primary_session, &session_id).await;
    tracing::info!(
        target: "permagentd::brain",
        goal_id = %card_id,
        session = %session_id,
        "best-of: partner attempt started beside session {primary_session}"
    );
    let outcome = match join.await {
        Ok(outcome) => outcome,
        Err(e) => goal_engine::GoalOutcome::Failed(format!("Partner worker task panicked: {e}")),
    };
    settle_partner(
        &pool,
        &card_id,
        &project_id,
        &session_id,
        auto_land,
        outcome,
    )
    .await;
}

/// Charge the goal's headless dispatch allowance one unit for the partner and
/// leave the partner's marker on the card. Refused when the goal is no longer
/// running or the allowance has none to spare (the goal then runs as a single
/// attempt).
async fn claim_allowance(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card_id: &str,
    primary_session: &str,
    budget: &goal_transition::HeadlessDispatchBudget,
) -> Result<(), String> {
    let card = cards::get_card(pool, card_id)
        .await?
        .ok_or_else(|| "the goal card is gone".to_string())?;
    let column = cards::get_column(pool, &card.column_id).await?;
    if column.as_ref().and_then(|c| c.state_binding.as_deref()) != Some("in_progress") {
        return Err("the goal is no longer running".to_string());
    }
    for _ in 0..3 {
        let mut claimed: Result<(), String> = Ok(());
        let written = persist_card_meta(pool, card_id, |meta| {
            claimed = goal_transition::claim_extra_headless_dispatch(meta, budget);
            if claimed.is_ok() {
                meta.insert(
                    BEST_OF_PARTNER_METADATA_KEY.to_string(),
                    serde_json::json!({
                        "best_of": bo::best_of(),
                        "primary_session_id": primary_session,
                        "requested_at": chrono::Utc::now().to_rfc3339(),
                    }),
                );
            }
        })
        .await;
        match written {
            Ok(()) => return claimed,
            Err(e) if e.contains("retry required") => continue,
            Err(e) => return Err(e),
        }
    }
    Err("the goal's metadata kept changing".to_string())
}

/// Give the partner's allowance unit back (its worker never started).
async fn refund_allowance(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card_id: &str,
    budget: &goal_transition::HeadlessDispatchBudget,
) {
    for _ in 0..3 {
        let written = persist_card_meta(pool, card_id, |meta| {
            goal_transition::refund_extra_headless_dispatch(meta, budget);
            meta.remove(BEST_OF_PARTNER_METADATA_KEY);
        })
        .await;
        match written {
            Err(e) if e.contains("retry required") => continue,
            _ => return,
        }
    }
}

/// Record the partner's session on the card: in `worker_session_ids` (the
/// goal's token budget and the worktree sweep both read it), in the partner
/// marker, and as a candidate-log entry of its own. The primary's entry is
/// created first so it stays attempt 1: "the earlier attempt" is a tie-break
/// in the landing order and in the selector.
async fn register_partner(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card_id: &str,
    primary_session: &str,
    session_id: &str,
) {
    record_candidate_log(
        pool,
        card_id,
        Some(primary_session),
        None,
        serde_json::json!({ "best_of_primary": true }),
    )
    .await;
    record_candidate_log(
        pool,
        card_id,
        Some(session_id),
        None,
        serde_json::json!({ BEST_OF_PARTNER_LOG_KEY: true }),
    )
    .await;
    for _ in 0..3 {
        let written = persist_card_meta(pool, card_id, |meta| {
            let mut ids: Vec<String> = meta
                .get("worker_session_ids")
                .and_then(|v| v.as_array())
                .map(|ids| {
                    ids.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            if !ids.iter().any(|id| id == session_id) {
                ids.push(session_id.to_string());
            }
            meta.insert("worker_session_ids".to_string(), serde_json::json!(ids));
            if let Some(marker) = meta
                .get_mut(BEST_OF_PARTNER_METADATA_KEY)
                .and_then(|v| v.as_object_mut())
            {
                marker.insert(
                    "partner_session_id".to_string(),
                    serde_json::json!(session_id),
                );
                marker.insert(
                    "dispatched_at".to_string(),
                    serde_json::json!(chrono::Utc::now().to_rfc3339()),
                );
            }
        })
        .await;
        match written {
            Err(e) if e.contains("retry required") => continue,
            Err(e) => {
                tracing::warn!(
                    target: "permagentd::brain",
                    goal_id = %card_id,
                    "best-of: could not record the partner's session on the goal: {e}"
                );
                return;
            }
            Ok(()) => return,
        }
    }
}

/// The partner's worker has exited: checkpoint and record its tip, say how it
/// ended, and either hand the goal an outright acceptance or let the primary's
/// landing (which is waiting for this) judge the tip.
async fn settle_partner(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card_id: &str,
    project_id: &str,
    session_id: &str,
    auto_land: bool,
    outcome: goal_engine::GoalOutcome,
) {
    // The user cancelled the goal, or the primary was accepted outright and
    // stopped this attempt: the other side settles the goal.
    if goal_cancelled_by_user(card_id) || bo::accepted_by(card_id) == Some(Attempt::Primary) {
        bo::finish_partner(card_id);
        return;
    }
    let reason = checkpoint_reason_for_outcome(&outcome);
    let checkpoint =
        checkpoint_uncommitted_worker_changes(pool, card_id, Some(session_id), reason).await;
    record_attempt_tip(pool, card_id, session_id, &checkpoint).await;
    record_partner_end(pool, card_id, session_id, reason).await;

    // Only an outright acceptance while the primary still runs ends the goal
    // here. When the primary has already ended, its landing is waiting for
    // this attempt and judges the tip itself.
    if !(auto_land && al::filters_mode() && goal_worker_is_live(card_id)) {
        bo::finish_partner(card_id);
        // Lane S (b28): the primary can have left the goal in Ready (a
        // continuation, an environment hold, a spent allowance) while this
        // attempt was still running, so no landing is waiting for it. Then
        // nobody else would ever judge this tip: do it now, as the primary's
        // own landing would have.
        if auto_land
            && al::filters_mode()
            && !goal_completion_in_flight(card_id)
            && matches!(
                goal_state_for_card(pool, card_id).await,
                Ok(GoalState::Ready)
            )
        {
            if let Ok(Some(card)) = cards::get_card(pool, card_id).await {
                let coordinator = headless_dispatch_policy_config()
                    .map(|config| config.coordinator_session_id.clone());
                if let Some(note) = Box::pin(settle_unlanded_tips_of_ready_goal(
                    pool,
                    &card,
                    "the best-of partner ended after the primary left the goal in Ready",
                    coordinator.as_deref(),
                ))
                .await
                {
                    tracing::info!(
                        target: "permagentd::brain",
                        goal_id = %card_id,
                        "best-of: the partner's tip was judged after the primary had left the \
                         goal in Ready: {note}"
                    );
                }
            }
        }
        return;
    }
    let Some(tip) = acceptance_wiring::judge_partner_tip(pool, card_id, session_id).await else {
        bo::finish_partner(card_id);
        return;
    };
    if tip.tier != al::LandingTier::Pass {
        bo::finish_partner(card_id);
        return;
    }
    accept_partner(pool, card_id, project_id, session_id, auto_land, tip).await;
}

/// How the partner attempt ended, among the goal's attempts. The goal's
/// `last_attempt_end` is the primary's and is left alone.
async fn record_partner_end(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card_id: &str,
    session_id: &str,
    reason: &str,
) {
    let entry = serde_json::json!({
        "session_id": session_id,
        "reason": reason,
        "recorded_at": chrono::Utc::now().to_rfc3339(),
    });
    for _ in 0..3 {
        let written = persist_card_meta(pool, card_id, |meta| {
            let mut ends = meta
                .get(ATTEMPT_ENDS_METADATA_KEY)
                .and_then(serde_json::Value::as_array)
                .cloned()
                .unwrap_or_default();
            ends.retain(|e| e.get("session_id").and_then(|s| s.as_str()) != Some(session_id));
            ends.push(entry.clone());
            let excess = ends.len().saturating_sub(MAX_RECORDED_ATTEMPT_ENDS);
            ends.drain(..excess);
            meta.insert(
                ATTEMPT_ENDS_METADATA_KEY.to_string(),
                serde_json::Value::Array(ends),
            );
        })
        .await;
        match written {
            Err(e) if e.contains("retry required") => continue,
            _ => return,
        }
    }
}

/// The partner's tip passed every filter while the primary was still working:
/// stop the primary and settle the goal on the partner's work. The partner
/// becomes the goal's attempt (`worker_session_id`, `dispatch_evidence`), then
/// the ordinary completion handler runs: the goal moves to Review and the
/// filters-mode landing judges and lands the tip. The primary's tracker sees
/// the acceptance mark and does not settle the goal itself.
async fn accept_partner(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card_id: &str,
    project_id: &str,
    session_id: &str,
    auto_land: bool,
    tip: acceptance_wiring::PartnerTip,
) {
    tracing::info!(
        target: "permagentd::brain",
        goal_id = %card_id,
        tip = %tip.tip.get(..7).unwrap_or(&tip.tip),
        "best-of: the partner attempt passed every filter while the primary was still running; \
         the primary is stopped and the goal settles on the partner's work"
    );
    bo::mark_accepted(card_id, Attempt::Partner);
    stop_goal_worker_keeping_entry(card_id);
    // The landing must not wait for the attempt that is running it.
    bo::finish_partner(card_id);
    let evidence = goal_engine::collect_evidence(&tip.dir, &tip.baseline, String::new()).await;
    let repointed: Result<(), String> = async {
        cards::merge_card_metadata(
            pool,
            card_id,
            serde_json::json!({ "worker_session_id": session_id }),
            false,
        )
        .await?;
        let value = serde_json::to_value(&evidence).map_err(|e| e.to_string())?;
        cards::set_goal_dispatch_evidence(pool, card_id, value).await
    }
    .await;
    let _completion_claim = CompletionInFlight::begin(card_id);
    if let Err(why) = repointed {
        // The primary is stopped and its tracker has stepped aside, so the
        // goal must still be settled: as an attempt that ended unfinished.
        // That ladder judges the best recorded tip first, and the partner's
        // tip (recorded above) is on it.
        tracing::warn!(
            target: "permagentd::brain",
            goal_id = %card_id,
            "best-of: could not make the partner the goal's attempt ({why}); settling the goal \
             as an unfinished attempt"
        );
        let unfinished = goal_engine::STALLED_FAILURE.to_string();
        if let Err(e) =
            handle_goal_completion(pool, card_id, project_id, Err(unfinished), auto_land).await
        {
            tracing::error!(
                target: "permagentd::brain",
                goal_id = %card_id,
                "best-of: the goal could not be settled after the partner's acceptance: {e}"
            );
        }
        return;
    }
    if let Err(e) = handle_goal_completion(pool, card_id, project_id, Ok(()), auto_land).await {
        tracing::error!(
            target: "permagentd::brain",
            goal_id = %card_id,
            "best-of: could not settle the goal on the partner's work: {e}"
        );
    }
}

/// `PERMAGENT_BEST_OF_SEQUENTIAL=1` (default off): the partner attempt waits for
/// the primary attempt to end before it starts.
pub(super) const BEST_OF_SEQUENTIAL_ENV: &str = "PERMAGENT_BEST_OF_SEQUENTIAL";

fn sequential_partners() -> bool {
    std::env::var(BEST_OF_SEQUENTIAL_ENV)
        .ok()
        .as_deref()
        .map(str::trim)
        == Some("1")
}

/// Poll the goal card until its `attempt_ends` names `primary_session`, or
/// `max_wait` passes (then the partner starts anyway).
async fn wait_for_primary_end(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card_id: &str,
    primary_session: &str,
    max_wait: std::time::Duration,
) {
    let deadline = std::time::Instant::now() + max_wait;
    loop {
        let ended = match cards::get_card(pool, card_id).await {
            Ok(Some(card)) => card
                .metadata_json
                .get("attempt_ends")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|ends| {
                    ends.iter().any(|e| {
                        e.get("session_id").and_then(serde_json::Value::as_str)
                            == Some(primary_session)
                    })
                }),
            _ => false,
        };
        if ended || goal_cancelled_by_user(card_id) || std::time::Instant::now() >= deadline {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    }
}
