//! Decision Inbox routes.
//!
//! Endpoints (registration in routes/mod.rs is the coordinator's commit):
//!   GET  /api/decisions               — top 10 open items ranked + summary envelope;
//!                                       `?all=1` returns ALL open items (Lane L4
//!                                       "+M more" overflow contract)
//!   POST /api/decisions/{id}/answer   — answer a decision and execute the gated effect
//!   GET  /api/decisions/history       — resolved decisions + audit join, cursor pagination
//!
//! Actor attribution (S5): HTTP answers are attributed to 'jesse'. The
//! authenticated master/device principal is recorded separately in the audit
//! row, since paired devices act as the user. Henry answers Tier-1 in-process
//! as 'henry-policy'; timers use 'system'. Tier-2 with any other actor → 403.

use crate::middleware::approval::{face_id_required, owner_approved, OwnerPresence};
use crate::middleware::auth::AuthPrincipal;
use crate::routes::errors::ErrorResponse;
use crate::state::AppState;
use axum::{
    extract::{Extension, Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{delete, get, post},
    Json, Router,
};
use permagent::decisions::{self, AnswerError, DecisionAnswer};
use permagent::decisions_effects::{reject_ends_goal, AnsweredEffect};
use permagent::goal_state::GoalAction;
use permagent::goal_transition::{self, GuardError, TransitionEffects};
use permagent::permission::permission_confirmation::PrincipalType;
use permagent::permission::{Permission, PermissionConfirmation};
use permagent::sqlx::{Pool, Sqlite};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

// ── Request / response types ────────────────────────────────────────────────

/// Default number of open items returned without `?all=1` (Lane L4 shows the
/// top 10 and a "+M more" overflow computed from `summary.total_pending`).
const DEFAULT_INBOX_LIMIT: usize = 10;

#[derive(Deserialize)]
pub struct InboxQuery {
    /// `?all=1` (or `true`) returns every open decision instead of the top 10.
    all: Option<String>,
}

impl InboxQuery {
    fn wants_all(&self) -> bool {
        matches!(self.all.as_deref(), Some("1") | Some("true"))
    }
}

/// One open decision as the inbox lists it: the item itself plus what an
/// owner Approve of it would do.
#[derive(Serialize)]
struct InboxItemView {
    #[serde(flatten)]
    item: decisions::OpenDecisionItem,
    /// True only for an open `approve_review` of a NATIVE goal: an owner
    /// Approve starts the independent review (202) instead of answering.
    #[serde(rename = "approveStartsReview")]
    approve_starts_review: bool,
}

/// Whether an owner Approve of `decision` would start an independent review:
/// the same test the answer route applies. A failed lookup reads as `false`
/// (the plain wording); the answer route decides for real either way.
#[cfg(test)]
async fn approve_starts_review(pool: &Pool<Sqlite>, decision: &decisions::Decision) -> bool {
    if decision.kind != "approve_review" || decision.status != "open" {
        return false;
    }
    let Some(goal_id) = decision.goal_id.as_deref() else {
        return false;
    };
    match permagent::native_owner_review::is_native_goal(pool, goal_id).await {
        Ok(native) => native,
        Err(error) => {
            tracing::warn!(decision_id = %decision.id, %error, "native-goal lookup failed");
            false
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct InboxResponse {
    items: Vec<InboxItemView>,
    summary: decisions::InboxSummary,
    /// Goals parked `needs_human_attention` — the bucket that makes the flag
    /// mean what it says (wave-1 item 1: previously it only hid the goal).
    attention_goals: Vec<decisions::AttentionGoal>,
    /// Option A: the latest independent review job of each open native
    /// `approve_review` that has one, so a reloaded client restores a
    /// running or finished review on its card (keyed by `decisionId`).
    owner_reviews: Vec<permagent::native_owner_review::OwnerReviewView>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnswerRequest {
    answer: String,
    note: Option<String>,
    choice_id: Option<String>,
    input_text: Option<String>,
    /// The owner agreed that this `reject` cancels the goal, or declines the
    /// security fix, for good. Without it such a reject is refused; on any
    /// other answer it changes nothing.
    end_goal: Option<bool>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AnswerResponse {
    pub(crate) decision: decisions::Decision,
    /// What the gated effect did (e.g. "goal advanced to complete"), if any.
    pub(crate) effect: Option<String>,
    /// Present when the decision was answered but the effect failed — or when
    /// the effect committed and a follow-on step (dependent promotion) failed
    /// (`effect` is then ALSO set). Either way the failure is recorded in the
    /// audit log.
    pub(crate) effect_error: Option<String>,
    /// Option A: the independent review an owner's Approve of a native goal
    /// started (or found already running). Present only then; the decision
    /// in this response is still OPEN, and the status is 202.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) review: Option<permagent::native_owner_review::OwnerReviewView>,
    /// `true` when the answer was refused with a reason and the decision is
    /// still OPEN (status 422). 409 stays for "already resolved / conflict".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) refused: Option<bool>,
    /// Why the answer was refused (with `refused`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) reason: Option<String>,
}

/// Why a plain `reject` that would cancel a goal is refused. Phone apps from
/// build 4146 on show it as it is; older ones only say "No confirmation. Check
/// Decisions on your Mac before trying again."
const ENDS_GOAL_REFUSAL: &str = "This goal is stuck, not finished. Saying no would cancel it for \
     good, so nothing was changed. Cancel it on your Mac, or update the phone app.";

/// The same for the review of a security fix, which a `reject` declines.
const DECLINES_FIX_REFUSAL: &str = "Saying no would decline this security fix for good, so \
     nothing was changed. Decline it on your Mac, or update the phone app.";

/// An answer refused with a reason; the decision is still open (422).
fn refused_answer(decision: decisions::Decision, reason: String) -> AnswerResponse {
    AnswerResponse {
        decision,
        effect: None,
        effect_error: None,
        review: None,
        refused: Some(true),
        reason: Some(reason),
    }
}

#[derive(Deserialize)]
pub struct HistoryQuery {
    limit: Option<i64>,
    before: Option<i64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct HistoryResponse {
    items: Vec<decisions::HistoryItem>,
    /// Cursor for the next page (pass as ?before=).
    next_before: Option<i64>,
}

/// Map an AnswerError to an HTTP status. Tier-2 with acted_by != 'jesse' must
/// surface as 403 (required by spec; unit-tested below).
fn status_for_answer_error(err: &AnswerError) -> StatusCode {
    match err {
        AnswerError::NotFound => StatusCode::NOT_FOUND,
        AnswerError::AlreadyResolved(_) => StatusCode::CONFLICT,
        AnswerError::Forbidden(_) => StatusCode::FORBIDDEN,
        AnswerError::SelfReference(_) => StatusCode::FORBIDDEN,
        AnswerError::Invalid(_) => StatusCode::BAD_REQUEST,
        AnswerError::Db(_) => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

fn scheduler_answer_error(error: permagent::scheduler::SchedulerError) -> (StatusCode, String) {
    let status = match &error {
        permagent::scheduler::SchedulerError::AnswerRefused(error) => {
            status_for_answer_error(error)
        }
        _ => StatusCode::CONFLICT,
    };
    (status, error.to_string())
}

// ── Handlers ────────────────────────────────────────────────────────────────

async fn list_decisions_handler(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<AuthPrincipal>,
    Query(query): Query<InboxQuery>,
) -> Result<impl axum::response::IntoResponse, (StatusCode, String)> {
    let pool = pool_of(&state).await?;
    // D29 TTL sweep: a spoken verdict older than 30 minutes stops being
    // offerable. The read path already refuses to surface one, so this is the
    // hygiene half — it keeps a stale "yes" from sitting in the row at all.
    // Failure-tolerant; it reads first and writes only when something expired.
    match decisions::expire_stale_staged_answers(&pool).await {
        Ok(n) if n > 0 => tracing::info!("expired {n} stale staged verdict(s)"),
        Ok(_) => {}
        Err(e) => tracing::warn!("Staged-verdict expiry failed (non-fatal): {}", e),
    }
    let mut items = decisions::list_open_decisions(&pool)
        .await
        .map_err(internal)?;
    // Curation (L3): the listing orders by the persisted `rank`. The pass
    // computes scores in memory and writes (one transaction) only when that
    // order is stale or a row is unranked, so a plain GET performs no write.
    // Failure-tolerant: a rerank error never blocks the inbox.
    match permagent::decision_inbox::curation::rerank_listed_decisions(&pool, &items).await {
        Ok(0) => {}
        Ok(_) => {
            items = decisions::list_open_decisions(&pool)
                .await
                .map_err(internal)?;
        }
        Err(e) => tracing::warn!("Decision rerank failed (non-fatal): {}", e),
    }
    // Hydrate only this owner's live preview. The persisted row is safe
    // for shared history, automation and the agent's own inbox tools.
    let total = items.len();
    let mut visible = Vec::with_capacity(total);
    for mut item in items {
        match crate::routes::voice::owner_preview(&state, &principal, &mut item.decision).await {
            Ok(true) => item.presentation = decisions::present_decision(&item.decision),
            Ok(false) => {}
            Err(StatusCode::CONFLICT) => {
                let _ = decisions::supersede_decision(
                    &pool,
                    &item.decision.id,
                    "Phone preview expired.",
                )
                .await;
                continue;
            }
            Err(_) => continue,
        }
        visible.push(item);
    }
    let mut items = visible;
    let mut summary = decisions::inbox_summary(&pool).await.map_err(internal)?;
    if items.len() != total {
        summary.total_pending = items.len() as i64;
        summary.oldest_pending_at = items.iter().map(|i| i.decision.created_at.clone()).min();
    }
    if !query.wants_all() {
        items.truncate(DEFAULT_INBOX_LIMIT);
    }
    let attention_goals = decisions::list_attention_goals(&pool)
        .await
        .map_err(internal)?;
    let mut owner_reviews = Vec::new();
    for item in items
        .iter()
        .filter(|item| item.decision.kind == "approve_review")
    {
        // One unreadable review must not take the whole inbox down.
        match owner_review_view(&pool, &item.decision.id).await {
            Ok(Some(view)) => owner_reviews.push(view),
            Ok(None) => {}
            Err((_, error)) => tracing::warn!(
                decision_id = %item.decision.id,
                %error,
                "owner review view failed (skipped)"
            ),
        }
    }
    let review_goal_ids: Vec<String> = items
        .iter()
        .filter(|item| item.decision.kind == "approve_review")
        .filter_map(|item| item.decision.goal_id.clone())
        .collect();
    let native_goals = permagent::native_owner_review::native_goal_ids(&pool, &review_goal_ids)
        .await
        .unwrap_or_default();
    let mut views = Vec::with_capacity(items.len());
    for item in items {
        let approve_starts_review = item.decision.kind == "approve_review"
            && item
                .decision
                .goal_id
                .as_deref()
                .is_some_and(|goal_id| native_goals.contains(goal_id));
        views.push(InboxItemView {
            item,
            approve_starts_review,
        });
    }
    let items = views;
    Ok((
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        Json(InboxResponse {
            items,
            summary,
            attention_goals,
            owner_reviews,
        }),
    ))
}

/// The latest independent review job of a decision, as clients show it.
async fn owner_review_view(
    pool: &Pool<Sqlite>,
    decision_id: &str,
) -> Result<Option<permagent::native_owner_review::OwnerReviewView>, (StatusCode, String)> {
    let Some(job) = permagent::native_owner_review::latest_job_for_decision(pool, decision_id)
        .await
        .map_err(internal)?
    else {
        return Ok(None);
    };
    permagent::native_owner_review::view(pool, &job)
        .await
        .map(Some)
        .map_err(internal)
}

/// `GET /api/decisions/{id}/review`: the decision's latest owner review job
/// (404 when it never had one). What a client polls or refetches on
/// `decision_review_changed`.
async fn owner_review_handler(
    State(state): State<Arc<AppState>>,
    Path(decision_id): Path<String>,
) -> Result<Json<permagent::native_owner_review::OwnerReviewView>, (StatusCode, String)> {
    let pool = pool_of(&state).await?;
    owner_review_view(&pool, &decision_id)
        .await?
        .map(Json)
        .ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                "this decision has no independent review".to_string(),
            )
        })
}

/// Option A: the owner's Approve of a NATIVE goal's open `approve_review`.
/// After the durable verifier pass, it starts the independent review of the
/// protected candidate (or returns the one already running) and does NOT
/// answer the decision: the goal lands, and the decision is answered, only if
/// the reviewer approves. A refusal (legacy candidate, unknown worker family,
/// review cap, trunk moved, no candidate, budget gate) is a 422 with
/// `{refused: true, reason, decision}` and leaves the decision open.
async fn start_owner_review(
    pool: &Pool<Sqlite>,
    pending: &decisions::Decision,
    goal_id: &str,
    answer: &DecisionAnswer,
    audit_principal: &str,
) -> Result<AnswerResponse, (StatusCode, String)> {
    use permagent::native_owner_review::{self as owner_review, RequestOutcome};
    let status = permagent::decisions_effects::approve_review_verification_status(pool, goal_id)
        .await
        .map_err(|e| internal(e.to_string()))?;
    if status != "pass" {
        return Ok(refused_answer(
            pending.clone(),
            format!(
                "verification is {status}; the goal remains in Review and the approval is \
                 still open"
            ),
        ));
    }
    let outcome = owner_review::request(pool, &pending.id, audit_principal, answer.note.as_deref())
        .await
        .map_err(internal)?;
    let (job, effect) = match outcome {
        RequestOutcome::Started(job) => {
            owner_review::spawn(pool.clone(), job.job_id.clone());
            (
                job,
                "independent review started; the goal lands only if the reviewer approves",
            )
        }
        RequestOutcome::AlreadyRunning(job) => {
            (job, "an independent review of this goal is already running")
        }
        RequestOutcome::Refused(reason) => return Ok(refused_answer(pending.clone(), reason)),
    };
    let review = owner_review::view(pool, &job).await.map_err(internal)?;
    Ok(AnswerResponse {
        decision: pending.clone(),
        effect: Some(effect.to_string()),
        effect_error: None,
        review: Some(review),
        refused: None,
        reason: None,
    })
}

async fn answer_decision_handler(
    State(state): State<Arc<AppState>>,
    Extension(principal): Extension<AuthPrincipal>,
    presence: Option<Extension<OwnerPresence>>,
    Path(decision_id): Path<String>,
    headers: axum::http::HeaderMap,
    Json(req): Json<AnswerRequest>,
) -> Result<Response, (StatusCode, String)> {
    let pool = pool_of(&state).await?;
    // The pending decision, when this reject would cancel its goal for good.
    let mut ends_goal = None;
    if req.answer == "reject" {
        if let Some(pending) = decisions::get_decision(&pool, &decision_id)
            .await
            .map_err(internal)?
        {
            if pending.status == "open"
                && reject_ends_goal(&pool, &pending).await.map_err(internal)?
            {
                ends_goal = Some(pending);
            }
        }
    }
    let agreed = req.end_goal == Some(true);
    let cancels = agreed && ends_goal.is_some();
    // Saying no never needs Face ID; cancelling a goal or declining a security
    // fix does. Checked before what follows, which can change the pending
    // decision.
    // A rejected review goes back to the working agent with what came with
    // it, so a note, a choice or typed text is an instruction.
    let only_refuses = req.answer == "reject"
        && !cancels
        && [&req.note, &req.choice_id, &req.input_text]
            .iter()
            .all(|text| text.as_deref().is_none_or(|t| t.trim().is_empty()));
    if !only_refuses && !owner_approved(Some(&principal), presence.as_ref()) {
        return Ok(face_id_required());
    }
    if let Some(pending) = ends_goal.filter(|_| !agreed) {
        let reason = if pending.kind == "approve_review" {
            DECLINES_FIX_REFUSAL
        } else {
            ENDS_GOAL_REFUSAL
        };
        let refused = refused_answer(pending, reason.to_string());
        return Ok((StatusCode::UNPROCESSABLE_ENTITY, Json(refused)).into_response());
    }
    // The identifier marks a client that presented the full scope, never
    // authorization. Bind the active proposal before committing an answer.
    let mut owner_action = false;
    if let Some(mut pending) = decisions::get_decision(&pool, &decision_id)
        .await
        .map_err(internal)?
    {
        match crate::routes::voice::owner_preview(&state, &principal, &mut pending).await {
            Ok(true)
                if req.answer == "approve"
                    && headers
                        .get("x-permagent-reviewed-decision")
                        .and_then(|v| v.to_str().ok())
                        != Some(decision_id.as_str()) =>
            {
                // Face ID would not satisfy this, so it is not `face_id_required`.
                return Ok(ErrorResponse::coded(
                    StatusCode::PRECONDITION_REQUIRED,
                    "review_required",
                    "Review the full request on your Mac or in an updated phone app.",
                )
                .into_response());
            }
            Err(StatusCode::CONFLICT) => {
                let _ =
                    decisions::supersede_decision(&pool, &decision_id, "Phone preview expired.")
                        .await;
                return Err((
                    StatusCode::CONFLICT,
                    "Request expired. Ask for a new preview.".into(),
                ));
            }
            Err(status) => {
                return Err((
                    status,
                    "Review this request on the originating phone or Mac.".into(),
                ))
            }
            Ok(admitted) => owner_action = admitted,
        }
    }
    // Once a reviewed phone action is admitted, the hub owns the answer and
    // the effect together. A lost HTTP response cannot abandon a committed tap.
    let answer_and_resolve = async move {
        // Stored with the answer, the consent to cancel comes only from the
        // check above. Sent as a `choiceId` it is dropped.
        let choice_id = if cancels {
            Some(decisions::END_GOAL_CONSENT.to_string())
        } else {
            req.choice_id
                .filter(|id| req.answer != "reject" || id != decisions::END_GOAL_CONSENT)
        };
        let answer = DecisionAnswer {
            answer: req.answer,
            note: req.note,
            choice_id,
            input_text: req.input_text,
        };

        // Paired devices act as the user, preserving the existing tier gate. Record
        // the admitting credential separately so the append-only audit can name a
        // revoked/compromised device after the fact.
        let audit_principal = match &principal {
            AuthPrincipal::Master => "master",
            AuthPrincipal::Device(id) => id,
        };
        let mut outcome = apply_jesse_answer(&state, &decision_id, answer, audit_principal).await?;
        // Only an authenticated app tap may release a staged mobile action.
        // The ordinary decision spine has just committed the person's answer.
        // Never interpret a proposal from the model as an executable payload.
        let d = &outcome.decision;
        if d.kind == "risk_gate"
            && d.status == "answered"
            && d.acted_by.as_deref() == Some(decisions::ACTOR_JESSE)
            && outcome.effect_error.is_none()
            && outcome.refused != Some(true)
        {
            let result = match d.payload["action_class"].as_str() {
                Some("voice_project_audit" | "voice_project_work") => {
                    Some(crate::routes::voice::resolve_audit(&state, d, &principal).await)
                }
                Some("voice_guard_fixes") => {
                    Some(crate::routes::voice::resolve_fixes(&state, d).await)
                }
                _ => None,
            };
            match result {
                Some(Ok(receipt)) => outcome.effect = Some(receipt),
                Some(Err(message)) => {
                    let pool = pool_of(&state).await?;
                    record_effect_failure(&pool, d, &message).await;
                    outcome.effect_error = Some(message);
                }
                None => {}
            }
        }
        // Option A: a started (or already running) independent review is
        // accepted work, not an answer; the decision is still open.
        let status = if outcome.refused == Some(true) {
            StatusCode::UNPROCESSABLE_ENTITY
        } else if outcome.review.is_some() {
            StatusCode::ACCEPTED
        } else {
            StatusCode::OK
        };
        Ok((status, Json(outcome)))
    };
    let outcome: Result<_, (StatusCode, String)> = if owner_action {
        tokio::spawn(answer_and_resolve).await.map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "The approved work was interrupted. Check its status before retrying.".to_string(),
            )
        })?
    } else {
        answer_and_resolve.await
    };
    outcome.map(IntoResponse::into_response)
}

/// Throw away a staged (spoken, uncommitted) verdict — D29's discard.
///
/// Cannot resolve anything: it clears the proposal and leaves the decision open
/// to be answered, ignored, or spoken about again. Idempotent — a second tap
/// (or one racing the commit) is a 204, never a 404.
async fn discard_staged_answer_handler(
    State(state): State<Arc<AppState>>,
    Path(decision_id): Path<String>,
) -> Result<StatusCode, (StatusCode, String)> {
    let pool = pool_of(&state).await?;
    let cleared = decisions::clear_staged_answer(&pool, &decision_id)
        .await
        .map_err(internal)?;
    tracing::info!(
        decision_id = %decision_id,
        cleared,
        "discarded a staged verdict"
    );
    Ok(StatusCode::NO_CONTENT)
}

/// Answer an open decision as the user and run its gated effect.
///
/// Reached from the authenticated HTTP inbox path ONLY. It used to be shared
/// with the voice socket's spoken yes/no, on the reasoning that both were "the
/// user's own channel" — but a microphone cannot say whose mouth it is, and
/// NIST SP 800-63B-4 §3.2.3.2 forbids treating voice as a biometric comparison
/// at all. The spoken path now stages a proposal
/// (`voice::spoken_verdict::stage_spoken_verdict`) and the tap that lands here
/// is what authenticates it. Keep it that way: a test in `spoken_verdict.rs`
/// fails if `routes/voice.rs` mentions this function again.
pub(crate) async fn apply_jesse_answer(
    state: &Arc<AppState>,
    decision_id: &str,
    answer: DecisionAnswer,
    audit_principal: &str,
) -> Result<AnswerResponse, (StatusCode, String)> {
    let pool = pool_of(state).await?;
    if let Some(pending) = decisions::get_decision(&pool, decision_id)
        .await
        .map_err(internal)?
    {
        if pending.kind == "unblock"
            && pending.payload["reason"] == decisions::CONSECUTIVE_FAILURE_LIMIT
        {
            let payload: decisions::ScheduledJobUnblockPayload =
                serde_json::from_value(pending.payload.clone())
                    .map_err(|error| internal(error.to_string()))?;
            payload.validate().map_err(internal)?;
            let decisions::UnblockTarget::ScheduledJob { job_id } = &payload.target;
            permagent::scheduler::scheduled_job_resume_with_note(
                state.scheduler().as_ref(),
                &pool,
                job_id,
                &payload.pause_episode_id,
                permagent::scheduler::SchedulePauseAnswer {
                    decision_id,
                    answer: &answer.answer,
                    acted_by: decisions::ACTOR_JESSE,
                    principal: audit_principal,
                    from_automate: false,
                },
                answer.note.as_deref(),
            )
            .await
            .map_err(scheduler_answer_error)?;
            let decision = decisions::get_decision(&pool, decision_id)
                .await
                .map_err(internal)?
                .ok_or_else(|| (StatusCode::NOT_FOUND, "decision not found".to_string()))?;
            return Ok(AnswerResponse {
                decision,
                effect: Some(
                    if answer.answer == "approve" {
                        "scheduled_job_resume"
                    } else {
                        "keep_paused"
                    }
                    .to_string(),
                ),
                effect_error: None,
                review: None,
                refused: None,
                reason: None,
            });
        }
    }
    // Verification runs asynchronously after a goal enters Review. Refuse the
    // tap before answering/auditing the decision when proof is not ready, so a
    // fast user cannot consume the only approval while the verifier is still
    // racing. The effect path repeats this check immediately before landing.
    if answer.answer == "approve" {
        if let Some(pending) = decisions::get_decision(&pool, decision_id)
            .await
            .map_err(internal)?
        {
            // Option A: the owner's Approve of a NATIVE goal starts its
            // independent review instead of answering (202 + the job).
            if pending.kind == "approve_review" && pending.status == "open" {
                if let Some(goal_id) = pending.goal_id.as_deref() {
                    if permagent::native_owner_review::is_native_goal(&pool, goal_id)
                        .await
                        .map_err(internal)?
                    {
                        return start_owner_review(
                            &pool,
                            &pending,
                            goal_id,
                            &answer,
                            audit_principal,
                        )
                        .await;
                    }
                }
            }
            // Backstop: an approval the effect would refuse after consuming
            // the decision is refused here and left open.
            if let Some(why) = permagent::decisions_effects::approval_refused_before_answering(
                &pool,
                &pending.kind,
                pending.goal_id.as_deref(),
                &answer.answer,
                false,
            )
            .await
            .map_err(internal)?
            {
                return Ok(refused_answer(pending.clone(), why.to_string()));
            }
            if pending.kind == "approve_review" {
                if let Some(goal_id) = pending.goal_id.as_deref() {
                    let status = permagent::decisions_effects::approve_review_verification_status(
                        &pool, goal_id,
                    )
                    .await
                    .map_err(|e| internal(e.to_string()))?;
                    if status != "pass" {
                        return Ok(refused_answer(
                            pending.clone(),
                            format!(
                                "verification is {status}; the goal remains in Review and the \
                                 approval is still open"
                            ),
                        ));
                    }
                }
            }
        }
    }
    let (decision, proof) = decisions::answer_decision_with_principal(
        &pool,
        decision_id,
        &answer,
        decisions::ACTOR_JESSE,
        audit_principal,
    )
    .await
    .map_err(|e| (status_for_answer_error(&e), e.to_string()))?;

    // Execute the gated effect. The decision is already answered and audited;
    // an effect failure — or a follow-on warning after a committed effect —
    // is reported (and audit-logged), not silently dropped.
    //
    // A durable effect runs through `apply_answered_effect_now`, the one path
    // the chat `answer_decisions` tool takes too, so the user's verdict has
    // the same effect whichever channel carried it (the wall-clock reset, the
    // reject-cancel of a paused goal). It claims the outbox row, applies the
    // effect, settles the row and audit-records any failure itself.
    let (effect, effect_error) =
        match permagent::decisions_effects::apply_answered_effect_now(&pool, &decision, proof)
            .await
            .map_err(internal)?
        {
            AnsweredEffect::Ran(Ok((effect, warning))) => (effect, warning),
            AnsweredEffect::Ran(Err(e)) => (None, Some(e.to_string())),
            AnsweredEffect::ClaimedByDrain => (None, None),
            // Tool approvals, session gates and the other inline kinds: the
            // arms below, with this route recording their failures.
            AnsweredEffect::NotDurable(proof) => {
                match execute_effect(&pool, &decision, proof).await {
                    Ok((effect, warning)) => {
                        if let Some(ref w) = warning {
                            record_effect_failure(&pool, &decision, w).await;
                        }
                        (effect, warning)
                    }
                    Err(e) => {
                        let msg = e.to_string();
                        record_effect_failure(&pool, &decision, &msg).await;
                        (None, Some(msg))
                    }
                }
            }
        };

    // Tool-confirmation bridge: a `tool_approval` decision has no goal-state
    // effect above — its real effect is delivering the approve/reject back to the
    // parked agent turn (the command-center analogue of the legacy
    // /action-required modal). Runs here so the reported `effect` reflects what
    // actually happened: a delivery that reached no live waiter (turn cancelled,
    // daemon restarted, answered via the legacy prompt first) is a FAILED
    // effect — reported honestly and audit-recorded via the same path
    // goal-effects use, never papered over with a fabricated "running" claim.
    let (effect, effect_error) = if decision.kind == "tool_approval" {
        match deliver_tool_confirmation(state, &decision).await {
            Ok(msg) => (Some(msg), effect_error),
            Err(e) => {
                record_effect_failure(&pool, &decision, &e).await;
                (effect, Some(e))
            }
        }
    } else {
        (effect, effect_error)
    };

    // Learn (L3): jesse-answered decisions become Brain memories. This handler
    // attributes all HTTP answers to 'jesse' (S5); the ingest fns re-check
    // status/acted_by themselves. Failure-tolerant — never breaks the answer
    // path. An `edit` (approve-with-edits) is BOTH an acceptance
    // (ingest_answered_decision, storing what was accepted) AND a correction
    // (ingest_edited_decision, storing the draft→revision delta as training),
    // so both run; each is a no-op when it does not apply. `tool_approval` is
    // skipped: it is an operational confirmation, not a judgment worth
    // memorializing, and would flood the Brain in approve/smart_approve modes.
    // `session_gate` is skipped for the same reason today. S4 (#430) has landed
    // the tool→action_class→tier classification (so gates now file at their
    // real tier, not a blanket Tier 2), but turning per-tool allow/deny rulings
    // into a Fork-2 whitelist LEARNING signal is deferred to the S5/#401-#402
    // auto-relay work — ingestion is revisited THERE, with that mapping.
    if !matches!(decision.kind.as_str(), "tool_approval" | "session_gate") {
        if let Some(brain) = permagent::agents::platform_extensions::get_global_brain() {
            use permagent::decision_inbox::learn;
            match learn::ingest_answered_decision(&pool, &brain, &decision).await {
                // Counted against the feed-status panel even though the
                // memory itself is written directly above (not via the
                // outbox) — this is the only path today by which an
                // answered decision reaches the Brain, and it should show
                // up as fed, not perpetually "not yet".
                Ok(Some(_)) => {
                    permagent::brain_feed::record_fed(
                        &pool,
                        permagent::brain_feed::FeedSource::DecisionAsked,
                    )
                    .await;
                }
                Ok(None) => {}
                Err(e) => {
                    tracing::warn!(
                        "Decision {} answer ingestion failed (non-fatal): {}",
                        decision.id,
                        e
                    );
                    permagent::brain_feed::record_error(
                        &pool,
                        permagent::brain_feed::FeedSource::DecisionAsked,
                        &e.to_string(),
                    )
                    .await;
                }
            }
            if let Err(e) = learn::ingest_edited_decision(&pool, &brain, &decision).await {
                tracing::warn!(
                    "Decision {} correction ingestion failed (non-fatal): {}",
                    decision.id,
                    e
                );
            }
        }
    }

    Ok(AnswerResponse {
        decision,
        effect,
        effect_error,
        review: None,
        refused: None,
        reason: None,
    })
}

async fn history_handler(
    State(state): State<Arc<AppState>>,
    Query(query): Query<HistoryQuery>,
) -> Result<Json<HistoryResponse>, (StatusCode, String)> {
    let pool = pool_of(&state).await?;
    let items = decisions::decision_history(&pool, query.limit.unwrap_or(50), query.before)
        .await
        .map_err(internal)?;
    let next_before = items.iter().map(|i| i.seq).min();
    Ok(Json(HistoryResponse { items, next_before }))
}

/// Drafts are projected from owner-approved decisions. The answer itself is
/// durable; approving it never creates or activates a schedule.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AutomationDraft {
    schedule_id: String,
    title: String,
    task: String,
}

async fn approved_automation_drafts(
    pool: &Pool<Sqlite>,
    scheduled_ids: &[String],
) -> Result<Vec<AutomationDraft>, permagent::sqlx::Error> {
    let scheduled_ids = serde_json::json!(scheduled_ids).to_string();
    use futures::TryStreamExt;
    type DraftRow = (
        String,
        Option<String>,
        Option<String>,
        String,
        String,
        Option<String>,
    );
    let mut rows = permagent::sqlx::query_as::<_, DraftRow>(
        "SELECT 'initiative-' || id AS schedule_id, headline, detail, payload_json, answer, answer_input
         FROM decisions
         WHERE kind = 'automation_proposal' AND status = 'answered'
           AND acted_by = ? AND answer IN ('approve', 'edit')
           AND ('initiative-' || id) NOT IN (SELECT value FROM json_each(?))
         ORDER BY resolved_at DESC, id DESC",
    )
    .bind(decisions::ACTOR_JESSE)
    .bind(scheduled_ids)
    .fetch(pool);
    let mut drafts = Vec::new();
    while let Some((schedule_id, title, detail, payload, answer, revision)) =
        rows.try_next().await?
    {
        let Ok(payload) = serde_json::from_str::<decisions::AutomationProposalPayload>(&payload)
        else {
            continue;
        };
        let title = title
            .filter(|title| !title.trim().is_empty())
            .unwrap_or_else(|| "Automation draft".to_string());
        let detail = detail.as_deref().unwrap_or_default();
        let Some(task) = decisions::automation_setup_task(
            &payload,
            &title,
            detail,
            &answer,
            revision.as_deref(),
        ) else {
            continue;
        };
        drafts.push(AutomationDraft {
            schedule_id,
            title,
            task,
        });
        if drafts.len() == 50 {
            break;
        }
    }
    Ok(drafts)
}

async fn automation_drafts_handler(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Vec<AutomationDraft>>, (StatusCode, String)> {
    let pool = pool_of(&state).await?;
    let scheduled_ids: Vec<_> = state
        .scheduler()
        .list_scheduled_jobs()
        .await
        .into_iter()
        .map(|job| job.id)
        .collect();
    approved_automation_drafts(&pool, &scheduled_ids)
        .await
        .map(Json)
        .map_err(|error| internal(error.to_string()))
}

// ── Gated effects ───────────────────────────────────────────────────────────

/// Execute the state change a freshly answered decision authorizes. The
/// `DecisionProof` is consumed here — one answer, at most one gated effect.
///
/// Returns `(effect, effect_warning)`: the effect message, plus a warning for
/// a follow-on step (dependent promotion) that failed AFTER the effect itself
/// committed. The warning surfaces in the response's `effect_error` and is
/// audit-recorded — the decision-spine rule is that nothing here may discard
/// a `Result` (bug-sweep wave 1).
async fn execute_effect(
    pool: &Pool<Sqlite>,
    decision: &decisions::Decision,
    proof: decisions::DecisionProof,
) -> Result<(Option<String>, Option<String>), GuardError> {
    if decisions::effect_outbox_claim_key(&decision.id, &decision.kind).is_some() {
        let kind = decision.kind.clone();
        return permagent::decisions_effects::apply_decision_effect(pool, decision, proof, &kind)
            .await;
    }
    let acted_by = proof.acted_by().to_string();
    match (decision.kind.as_str(), decision.answer.as_deref()) {
        // `approve_review` is outbox-eligible, so the delegation above always
        // takes it and these inline arms are unreachable. The approve arm used
        // to hold the ONLY `goal_landing::land` call site in the tree — which
        // is why approved work never reached trunk (L7). It now lives in
        // `decisions_effects::apply_decision_effect`, the path an approval
        // actually takes, and the dead copy is gone rather than left to drift
        // out of step with the live one.
        // Review rejected → bounce back for rework, or park on attempt exhaustion.
        ("approve_review", Some("reject")) => {
            let goal_id = match decision.goal_id.as_deref() {
                Some(g) => g,
                None => return Ok((None, None)),
            };
            // Recognition write-back (SECONDARY proxy): a bounce is a negative
            // outcome for the goal's worker-session recalls, whether it parks or
            // returns for rework.
            permagent::recognition::write_back_decision_outcome(pool, goal_id, false).await;
            let card = permagent::cards::get_card(pool, goal_id)
                .await
                .map_err(GuardError::Db)?
                .ok_or_else(|| GuardError::NotFound(format!("goal '{}' not found", goal_id)))?;
            let attempt_count = card
                .metadata_json
                .get("attempt_count")
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            let budget = goal_transition::goal_budget(&card.metadata_json);

            if attempt_count + 1 >= budget.attempt_cap {
                let reason = decision
                    .answer_note
                    .clone()
                    .unwrap_or_else(|| "Rejected after maximum attempts".to_string());
                let decision_id = goal_transition::exhaust_and_park(
                    pool,
                    goal_id,
                    &card.title,
                    &card.project_id,
                    goal_transition::BudgetExhaustion::AttemptCap {
                        spent: attempt_count + 1,
                        cap: budget.attempt_cap,
                    },
                    Some(&reason),
                )
                .await
                .map_err(GuardError::Db)?;
                Ok((
                    Some(format!(
                        "goal rejected at attempt cap: parked with unblock decision {}",
                        decision_id
                    )),
                    None,
                ))
            } else {
                let mut patch = serde_json::Map::new();
                patch.insert(
                    "attempt_count".to_string(),
                    serde_json::json!(attempt_count + 1),
                );
                goal_transition::advance_goal_checked(
                    pool,
                    goal_id,
                    GoalAction::Reject,
                    &acted_by,
                    Some(proof),
                    TransitionEffects {
                        review_notes: decision.answer_note.clone(),
                        metadata_patch: patch,
                        ..Default::default()
                    },
                )
                .await?;
                Ok((
                    Some("goal rejected: Review → InProgress for rework".to_string()),
                    None,
                ))
            }
        }
        // Unblock approved → unpark: clear attention flag, extend the attempt
        // cap, and requeue (Failed | legacy Triage) → Ready.
        ("unblock", Some("approve")) => {
            let goal_id = match decision.goal_id.as_deref() {
                Some(g) => g,
                None => return Ok((None, None)),
            };
            let card = permagent::cards::get_card(pool, goal_id)
                .await
                .map_err(GuardError::Db)?
                .ok_or_else(|| GuardError::NotFound(format!("goal '{}' not found", goal_id)))?;
            let attempt_count = card
                .metadata_json
                .get("attempt_count")
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            let mut budget_obj = card
                .metadata_json
                .get("budget")
                .and_then(|v| v.as_object())
                .cloned()
                .unwrap_or_default();
            budget_obj.insert(
                "attempt_cap".to_string(),
                serde_json::json!(attempt_count + goal_transition::DEFAULT_ATTEMPT_CAP),
            );

            let mut patch = serde_json::Map::new();
            patch.insert(
                "needs_human_attention".to_string(),
                serde_json::json!(false),
            );
            patch.insert("budget".to_string(), serde_json::Value::Object(budget_obj));

            goal_transition::advance_goal_checked(
                pool,
                goal_id,
                GoalAction::Ready,
                &acted_by,
                Some(proof),
                TransitionEffects {
                    metadata_patch: patch,
                    ..Default::default()
                },
            )
            .await?;
            Ok((
                Some(format!(
                    "goal unparked to Ready with attempt_cap raised to {}",
                    attempt_count + goal_transition::DEFAULT_ATTEMPT_CAP
                )),
                None,
            ))
        }
        // Approved goal deletion (user_data_deletion risk gate).
        ("risk_gate", Some("approve"))
            if decision
                .payload
                .get("action_class")
                .and_then(|v| v.as_str())
                == Some("user_data_deletion")
                && decision.goal_id.is_some() =>
        {
            let goal_id = decision.goal_id.as_deref().unwrap();
            let deleted = goal_transition::delete_goal_checked(pool, goal_id, proof).await?;
            Ok((
                Some(if deleted {
                    format!("goal {} deleted", goal_id)
                } else {
                    format!("goal {} was already gone", goal_id)
                }),
                None,
            ))
        }
        // Declined automation proposal (Initiative → Decision Inbox). Record a
        // recognition bounce keyed on the observed command so the initiative gate
        // prunes it and never re-pitches — the anti-nag guarantee, carried onto
        // the inbox surface. Provenance lives in the decision payload.
        ("automation_proposal", Some("reject")) => {
            let normalized = decision
                .payload
                .get("normalized_command")
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            if !normalized.is_empty() {
                permagent::recognition::mark_observation_bounced(pool, normalized).await;
            }
            tracing::info!(
                target: "initiative",
                decision_id = %decision.id,
                normalized,
                "automation proposal declined on Decision Inbox — pruned, will not re-pitch"
            );
            Ok((
                Some("automation proposal declined; will not re-pitch".to_string()),
                None,
            ))
        }
        ("automation_proposal", Some("approve" | "edit")) => Ok((
            Some(decisions::automation_approval_effect(decision).to_string()),
            None,
        )),
        // Approved enrichment proposal (#495 slice 4): write each proposed field
        // to the person's graph entity with Enriched provenance + source URL.
        // Manual-provenance fields are never overwritten — Spectral's store
        // enforces the rule and reports a suppressed write as `false`, counted
        // here as "protected". The allowlist was validated at decision creation;
        // it is re-checked per field (defense in depth) so a hand-crafted row
        // can never write a manual-only field name.
        ("enrichment_proposal", Some("approve")) => {
            let payload: permagent::decisions::EnrichmentProposalPayload =
                serde_json::from_value(decision.payload.clone()).map_err(|e| {
                    GuardError::Invalid(format!("stored enrichment payload unreadable: {}", e))
                })?;
            let brain =
                permagent::agents::platform_extensions::get_global_brain().ok_or_else(|| {
                    GuardError::Invalid(
                        "Brain is not available — cannot write enriched fields".to_string(),
                    )
                })?;
            let entity_id: spectral::core::entity_id::EntityId =
                payload.graph_entity_id.parse().map_err(|e| {
                    GuardError::Invalid(format!("invalid graph_entity_id in payload: {:?}", e))
                })?;
            let (mut applied, mut protected, mut skipped) = (0usize, 0usize, 0usize);
            for f in &payload.fields {
                if !permagent::people::ENRICHABLE_FIELD_NAMES.contains(&f.field_name.as_str()) {
                    skipped += 1;
                    continue;
                }
                let wrote = brain
                    .set_entity_field(
                        entity_id,
                        &f.field_name,
                        &f.value,
                        spectral::ingest::FieldSource::Enriched,
                        Some(&f.source_url),
                    )
                    .await
                    .map_err(|e| {
                        GuardError::Db(format!("set_entity_field({}): {}", f.field_name, e))
                    })?;
                if wrote {
                    applied += 1;
                } else {
                    protected += 1;
                }
            }
            let mut effect = format!(
                "enrichment applied to \"{}\": {} field(s) written with Enriched provenance, \
                 {} protected by manual provenance",
                payload.person_name, applied, protected
            );
            if skipped > 0 {
                effect.push_str(&format!(", {} skipped (not enrichable)", skipped));
            }
            Ok((Some(effect), None))
        }
        // Declined enrichment proposal: recorded; nothing touches the profile.
        ("enrichment_proposal", Some("reject")) => Ok((
            Some("enrichment proposal declined; nothing was written".to_string()),
            None,
        )),
        // Approved project-intelligence proposal (#889): persist each cited
        // finding atomically. Reject falls through without writing.
        ("project_intel_proposal", Some("approve")) => {
            let payload: permagent::decisions::ProjectIntelProposalPayload =
                serde_json::from_value(decision.payload.clone()).map_err(|e| {
                    GuardError::Invalid(format!(
                        "stored project intelligence payload unreadable: {}",
                        e
                    ))
                })?;
            let mut tx = pool
                .begin()
                .await
                .map_err(|e| GuardError::Db(e.to_string()))?;
            let project_exists: bool =
                sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM projects WHERE id = ?)")
                    .bind(&payload.project_id)
                    .fetch_one(&mut *tx)
                    .await
                    .map_err(|e| GuardError::Db(format!("check project exists: {}", e)))?;
            if !project_exists {
                tx.rollback()
                    .await
                    .map_err(|e| GuardError::Db(e.to_string()))?;
                return Ok((
                    Some(format!(
                        "project \"{}\" no longer exists; nothing was written",
                        payload.project_name
                    )),
                    None,
                ));
            }
            for item in &payload.items {
                let normalized_name = item.name.to_lowercase();
                let candidates: Vec<(String, String)> = sqlx::query_as(
                    "SELECT id, name FROM project_intel
                     WHERE project_id = ? AND kind = ?",
                )
                .bind(&payload.project_id)
                .bind(&item.kind)
                .fetch_all(&mut *tx)
                .await
                .map_err(|e| GuardError::Db(format!("deduplicate project_intel: {}", e)))?;
                for (id, name) in candidates {
                    if name.to_lowercase() == normalized_name {
                        sqlx::query("DELETE FROM project_intel WHERE id = ?")
                            .bind(id)
                            .execute(&mut *tx)
                            .await
                            .map_err(|e| {
                                GuardError::Db(format!("deduplicate project_intel: {}", e))
                            })?;
                    }
                }
                sqlx::query(
                    "INSERT INTO project_intel
                     (id, project_id, kind, name, note, source_url, created_at)
                     VALUES (?, ?, ?, ?, ?, ?, strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
                )
                .bind(uuid::Uuid::new_v4().to_string())
                .bind(&payload.project_id)
                .bind(&item.kind)
                .bind(&item.name)
                .bind(&item.note)
                .bind(&item.source_url)
                .execute(&mut *tx)
                .await
                .map_err(|e| GuardError::Db(format!("insert project_intel: {}", e)))?;
            }
            tx.commit()
                .await
                .map_err(|e| GuardError::Db(e.to_string()))?;
            Ok((
                Some(format!(
                    "project intelligence applied to \"{}\": {} item(s) added/updated with source citations",
                    payload.project_name,
                    payload.items.len()
                )),
                None,
            ))
        }
        ("project_intel_proposal", Some("reject")) => Ok((
            Some("project intelligence proposal declined; nothing was written".to_string()),
            None,
        )),
        // Approved file_to_project proposal (call-notes/email MVP 2A): the ONE
        // user-approved seam through which viewed content (e.g. an email in the
        // embedded browser) is ever persisted. Creates the project note through
        // the same composed path the Notes panel uses (durable row +
        // description-less `permagent.note` Brain index + project association),
        // then adds the named people ADDRESS-LESS. People steps are best-effort
        // AFTER the note commits: per-name failures (ambiguous directory match,
        // Brain unavailable for minting) surface as an effect warning — recorded,
        // never silently dropped — while the note stands.
        ("file_to_project", Some("approve")) => {
            let payload: permagent::decisions::FileToProjectPayload =
                serde_json::from_value(decision.payload.clone()).map_err(|e| {
                    GuardError::Invalid(format!("stored file_to_project payload unreadable: {}", e))
                })?;
            let project = permagent::projects::get_project_by_id_or_slug(pool, &payload.project_id)
                .await
                .map_err(GuardError::Db)?
                .ok_or_else(|| {
                    GuardError::NotFound(format!(
                        "project '{}' ('{}') no longer exists — nothing was filed",
                        payload.project_id, payload.project_name
                    ))
                })?;

            let brain = permagent::agents::platform_extensions::get_global_brain();
            let note = permagent::project_notes::create_note_indexed(
                pool,
                brain.as_ref(),
                &project.id,
                payload.title.as_deref(),
                &payload.body,
            )
            .await
            .map_err(GuardError::Db)?;

            let (mut added, mut associated) = (0usize, 0usize);
            let mut warnings: Vec<String> = Vec::new();
            for name in &payload.people {
                match file_person_addressless(pool, brain.as_ref(), &project.id, name).await {
                    Ok(PersonOutcome::Created) => added += 1,
                    Ok(PersonOutcome::AssociatedExisting) => associated += 1,
                    Err(w) => warnings.push(format!("{}: {}", name, w)),
                }
            }

            let mut effect = format!(
                "filed note {} to project \"{}\"{}",
                note.id,
                project.name,
                if note.memory_key.is_some() {
                    " (indexed into the Brain)"
                } else {
                    " (Brain index skipped — note row persisted)"
                }
            );
            if added + associated > 0 {
                effect.push_str(&format!(
                    "; people: {} added, {} already in the directory — all address-less",
                    added, associated
                ));
            }
            let warning = if warnings.is_empty() {
                None
            } else {
                Some(format!(
                    "note filed, but {} people step(s) did not apply: {}",
                    warnings.len(),
                    warnings.join("; ")
                ))
            };
            Ok((Some(effect), warning))
        }
        // Declined file_to_project proposal: recorded; nothing is persisted —
        // the browser-reads-are-never-persisted guarantee holds untouched.
        ("file_to_project", Some("reject")) => Ok((
            Some("file-to-project proposal declined; nothing was persisted".to_string()),
            None,
        )),
        // Supervised-terminal gate (S3, #429): the ruling is recorded and
        // audited HERE; the relay that writes it into the session's stdin is
        // S5 (#431) — deliberately not built yet (the supervision boundary,
        // gated on the Fork-2/3 rulings). Until then the effect surfaces
        // the exact `control_response` line the ruling corresponds to, so the
        // operator can advance the session through its visible terminal tab
        // (the S1/S2 escape hatch) without composing protocol JSON by hand.
        // Honest contract: the session does NOT advance from this answer
        // alone, and the message says so. The registry's pending gate stays
        // set until the answer is observed in the PTY stream — at which point
        // the S3 bridge would supersede this card had it still been open.
        ("session_gate", Some(ans @ ("approve" | "reject"))) => {
            let payload: permagent::decisions::SessionGatePayload =
                serde_json::from_value(decision.payload.clone()).map_err(|e| {
                    GuardError::Invalid(format!("stored session_gate payload unreadable: {}", e))
                })?;
            let allow = ans == "approve";
            let line = permagent::decisions::session_gate_relay_line(&payload, allow);
            let ruling = if allow { "allow" } else { "deny" };
            // An oversized input makes the inline line unusable in a toast;
            // point at the tab instead of dumping kilobytes.
            const MAX_INLINE_RELAY_LINE_CHARS: usize = 2000;
            let effect = if line.chars().count() <= MAX_INLINE_RELAY_LINE_CHARS {
                format!(
                    "ruling recorded: {} — the answer relay ships in S5 (#431), so the \
                     session is still waiting; to advance it now, paste this line into \
                     its terminal tab: {}",
                    ruling, line
                )
            } else {
                format!(
                    "ruling recorded: {} — the answer relay ships in S5 (#431), so the \
                     session is still waiting; the gate's input is too large to inline \
                     here — answer it in the session's terminal tab",
                    ruling
                )
            };
            Ok((Some(effect), None))
        }
        // Remaining shapes route through L3's resume:auto — `choice` answers
        // and `unblock` answered with input on a PARKED goal make it
        // re-dispatch eligible (Triage → Ready through the guard). Everything
        // else (rejections of unblock/risk_gate, malformed acks, unparked
        // goals) returns Ok(None): recorded; no state change to execute.
        _ => permagent::decision_inbox::policy::resume_answered_decision(pool, decision, proof)
            .await
            .map(|effect| (effect, None)),
    }
}

/// Outcome of one address-less people step in the file_to_project effect.
enum PersonOutcome {
    /// The person was new: minted (Runtime provenance, name only) + associated.
    Created,
    /// The person already existed in the directory: associated only.
    AssociatedExisting,
}

/// Add one person to a project ADDRESS-LESS for the file_to_project approve
/// effect: an exact (case-insensitive) directory match is associated; a
/// missing person is minted through the one runtime person path
/// (`people_create::create_person`, name only — no email/phone can ever ride
/// this) and then associated; an ambiguous name is refused rather than guessed
/// (the people-extension discipline, held at apply time too).
async fn file_person_addressless(
    pool: &Pool<Sqlite>,
    brain: Option<&permagent::brain_handle::SafeBrain>,
    project_id: &str,
    name: &str,
) -> Result<PersonOutcome, String> {
    let filter = permagent::people::PeopleFilter {
        company: None,
        role: None,
        query: Some(name.to_string()),
    };
    let candidates = permagent::people::list_people(pool, &filter).await?;
    let exact: Vec<&permagent::people::Person> = candidates
        .iter()
        .filter(|p| p.display_name.eq_ignore_ascii_case(name))
        .collect();

    match exact.len() {
        1 => {
            permagent::project_association::associate_person(
                pool,
                project_id,
                &exact[0].entity_uuid,
                None,
            )
            .await?;
            Ok(PersonOutcome::AssociatedExisting)
        }
        0 => {
            let brain = brain.ok_or_else(|| {
                "Brain is not available — minting a person writes a graph entity; add them \
                 later with create_person"
                    .to_string()
            })?;
            let person = permagent::people_create::create_person(
                pool,
                brain,
                name,
                permagent::people_provenance::Provenance::Runtime,
            )
            .await?;
            permagent::project_association::associate_person(
                pool,
                project_id,
                &person.entity_uuid,
                None,
            )
            .await?;
            Ok(PersonOutcome::Created)
        }
        n => Err(format!(
            "matches {} people in the directory — not added (never guess an identity)",
            n
        )),
    }
}

/// Audit record of an effect failure (the answer itself already succeeded and
/// was audited). The audit write is the last resort on this spine — if it
/// fails too, that failure is at least logged, never discarded.
async fn record_effect_failure(pool: &Pool<Sqlite>, decision: &decisions::Decision, error: &str) {
    tracing::error!(
        "Decision {} answered but effect failed: {}",
        decision.id,
        error
    );
    if let Err(audit_err) =
        decisions::record_effect_outcome(pool, decision, &format!("effect_error: {}", error)).await
    {
        tracing::error!(
            "Decision {} effect failure could not be audit-recorded: {} (original effect error: {})",
            decision.id,
            audit_err,
            error
        );
    }
}

// ── Tool-confirmation bridge ─────────────────────────────────────────────────

/// Pure mapping from a freshly answered `tool_approval` decision to the routing
/// keys, the `PermissionConfirmation` to deliver, and the human-readable effect
/// message: approve→`AllowOnce` (tool runs), reject→`DenyOnce` (tool skipped).
/// No I/O — this is the risk-bearing logic and is unit-tested directly, without
/// an `AppState` or a database.
fn tool_confirmation_from_decision(
    decision: &decisions::Decision,
) -> Result<(String, String, PermissionConfirmation, String), String> {
    let payload: permagent::decisions::ToolApprovalPayload =
        serde_json::from_value(decision.payload.clone())
            .map_err(|e| format!("tool_approval payload unreadable: {}", e))?;

    let (permission, effect_msg) = match decision.answer.as_deref() {
        Some("approve") => (
            Permission::AllowOnce,
            format!("approved — running '{}'", payload.tool_name),
        ),
        Some("reject") => (
            Permission::DenyOnce,
            format!("denied — skipping '{}'", payload.tool_name),
        ),
        other => {
            return Err(format!(
                "tool_approval answered with unsupported answer {:?}",
                other
            ))
        }
    };

    Ok((
        payload.session_id,
        payload.request_id,
        PermissionConfirmation {
            principal_type: PrincipalType::Tool,
            permission,
        },
        effect_msg,
    ))
}

/// What the inbox reports when a tool confirmation reached no live waiter.
/// Nothing ran, and saying so is the effect — the alternative is fabricating
/// "approved — running '<tool>'" over a delivery that went nowhere.
const NO_WAITER_EFFECT: &str = "no live turn was waiting for this approval — nothing was run; \
     the turn may have been cancelled or the daemon restarted";

/// Pure mapping from the delivery outcome to the reported effect: only a
/// delivery a live waiter actually received may claim the tool ran/was
/// skipped; anything else is the honest no-waiter report (an effect FAILURE,
/// so the caller audit-records it). Unit-tested without an `AppState`.
fn delivery_effect(delivered: bool, effect_msg: String) -> Result<String, String> {
    if delivered {
        Ok(effect_msg)
    } else {
        Err(NO_WAITER_EFFECT.to_string())
    }
}

/// Deliver a freshly answered `tool_approval` decision back to the parked agent
/// turn: resolve the session's `Agent` and hand the confirmation to its
/// `ToolConfirmationRouter` via `Agent::handle_confirmation` — the same channel
/// the legacy `/action-required/tool-confirmation` modal uses — so the awaiting
/// tool call unblocks: approve runs the tool, reject skips it, the turn continues.
///
/// Lifecycle: the parked await lives inside a detached, event-bus-decoupled turn
/// task that keeps the reply stream polled until cancel/completion, so it is
/// still alive to receive this delivery even though the answer arrives on a
/// separate request long after the turn parked. If the turn was cancelled, the
/// daemon restarted, or the legacy endpoint answered first, the router reports
/// no waiter — returned as `Err` here so the effect the user sees is the honest
/// "nothing was run", not a success claim.
async fn deliver_tool_confirmation(
    state: &Arc<AppState>,
    decision: &decisions::Decision,
) -> Result<String, String> {
    let (session_id, request_id, confirmation, effect_msg) =
        tool_confirmation_from_decision(decision)?;

    let agent = state
        .get_agent(session_id.clone())
        .await
        .map_err(|e| format!("no agent for session {}: {}", session_id, e))?;

    let delivered = agent
        .handle_confirmation_in_session(
            &session_id,
            request_id,
            confirmation,
            permagent::permission::permission_confirmation::ConfirmationProvenance::Bearer,
        )
        .await;

    delivery_effect(delivered, effect_msg)
}

// ── Plumbing ────────────────────────────────────────────────────────────────

async fn pool_of(state: &Arc<AppState>) -> Result<Pool<Sqlite>, (StatusCode, String)> {
    state
        .session_manager()
        .pool_clone()
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
}

fn internal(e: String) -> (StatusCode, String) {
    (StatusCode::INTERNAL_SERVER_ERROR, e)
}

// ── Route registration (merged in routes/mod.rs by the coordinator) ────────

pub fn routes(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/api/decisions", get(list_decisions_handler))
        .route("/api/decisions/history", get(history_handler))
        .route(
            "/api/decisions/automation-drafts",
            get(automation_drafts_handler),
        )
        .route("/api/decisions/{id}/answer", post(answer_decision_handler))
        .route("/api/decisions/{id}/review", get(owner_review_handler))
        .route(
            "/api/decisions/{id}/staged",
            delete(discard_staged_answer_handler),
        )
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decision_for(kind: &str, status: &str, goal_id: Option<&str>) -> decisions::Decision {
        decisions::Decision {
            id: format!("d-{kind}-{status}"),
            kind: kind.to_string(),
            goal_id: goal_id.map(str::to_string),
            project_id: None,
            tier: 1,
            headline: String::new(),
            detail: String::new(),
            payload: serde_json::json!({}),
            rank: None,
            status: status.to_string(),
            answer: None,
            answer_note: None,
            answer_choice_id: None,
            answer_input: None,
            acted_by: None,
            created_at: String::new(),
            resolved_at: None,
            staged_answer: None,
        }
    }

    #[tokio::test]
    async fn owner_approved_drafts_use_the_final_task_and_leave_after_scheduling() {
        let pool = permagent::sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        permagent::session::spectral_schema::init_spectral_db(&pool)
            .await
            .unwrap();
        let mut reviewed = Vec::new();
        for (answer, edited) in [
            ("approve", None),
            ("edit", Some("Summarize without edits")),
            ("reject", None),
        ] {
            let proposal = decisions::create_decision(
                &pool,
                decisions::NewDecision {
                    kind: "automation_proposal".to_string(),
                    headline: Some("Summarize my project".to_string()),
                    detail: Some("Original explanation".to_string()),
                    payload: serde_json::json!({
                        "normalized_command": "summarize project",
                        "occurrence_count": 3,
                        "draft": "Write a weekly summary",
                    }),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            let schedule_id = format!("initiative-{}", proposal.id);
            let before = approved_automation_drafts(&pool, &[]).await.unwrap();
            assert!(!before.iter().any(|draft| draft.schedule_id == schedule_id));
            let (answered, proof) = decisions::answer_decision(
                &pool,
                &proposal.id,
                &DecisionAnswer {
                    answer: answer.to_string(),
                    input_text: edited.map(str::to_string),
                    ..Default::default()
                },
                decisions::ACTOR_JESSE,
            )
            .await
            .unwrap();
            if answer == "reject" {
                continue;
            }
            let applied =
                permagent::decisions_effects::apply_answered_effect_now(&pool, &answered, proof)
                    .await
                    .unwrap();
            let effect = match applied {
                AnsweredEffect::Ran(Ok((effect, None))) => effect,
                AnsweredEffect::NotDurable(proof) => {
                    execute_effect(&pool, &answered, proof).await.unwrap().0
                }
                _ => panic!("expected an applied approval"),
            };
            assert_eq!(
                effect.as_deref(),
                Some(decisions::AUTOMATION_DRAFT_APPROVED)
            );
            reviewed.push((schedule_id, edited.unwrap_or("Write a weekly summary")));
        }
        let pattern = permagent::initiative::CommandPattern {
            normalized: "wc -l <arg>".to_string(),
            count: 3,
            exemplars: vec!["wc -l ./fixture-notes.txt".to_string()],
        };
        let template = permagent::initiative::draft::template_draft(&pattern);
        let proposal = permagent::initiative::surface_initiative_proposal(
            &pool,
            permagent::projects::PERSONAL_PROJECT_ID,
            &pattern,
            &template.title,
            &template.description,
            permagent::initiative::InitiativeSurface::Inbox,
        )
        .await
        .unwrap();
        let permagent::initiative::InitiativeOutcome::DecisionCreated { decision_id } = proposal
        else {
            panic!("expected an Inbox proposal");
        };
        let (answered, _) = decisions::answer_decision(
            &pool,
            &decision_id,
            &DecisionAnswer {
                answer: "approve".to_string(),
                ..Default::default()
            },
            decisions::ACTOR_JESSE,
        )
        .await
        .unwrap();
        assert!(answered.detail.contains("save it as a recipe"));
        let id = format!("initiative-{decision_id}");
        let actual = approved_automation_drafts(&pool, &[]).await.unwrap();
        let task = &actual
            .iter()
            .find(|draft| draft.schedule_id == id)
            .unwrap()
            .task;
        assert!(task.contains("wc -l ./fixture-notes.txt"));
        assert!(!task.contains("<arg>"));
        assert!(!task.contains("save it as a recipe"));
        let legacy = decisions::AutomationProposalPayload {
            normalized_command: pattern.normalized,
            occurrence_count: 3,
            exemplars: pattern.exemplars,
            draft: Some(template.description),
        };
        assert_eq!(
            decisions::automation_setup_task(
                &legacy,
                "Legacy draft",
                "Legacy detail",
                "approve",
                None
            )
            .as_deref(),
            Some(task.as_str())
        );
        let mirrored = "This check recurred three times.";
        let mut old = legacy;
        old.draft = Some(mirrored.into());
        assert_eq!(
            decisions::automation_setup_task(&old, "Past proposal", mirrored, "approve", None)
                .as_deref(),
            Some(task.as_str())
        );
        // Historical rows can have malformed payloads or raw credential
        // observations. Neither may hide an unrelated valid draft or be exposed.
        for (index, payload) in [
            "{malformed".to_string(),
            serde_json::json!({
                "normalized_command": "curl -H Authorization:Bearer:AKIAIOSFODNN7EXAMPLE",
                "occurrence_count": 3,
                "draft": "Read my messages",
            })
            .to_string(),
        ]
        .into_iter()
        .enumerate()
        {
            permagent::sqlx::query("INSERT INTO decisions (id, kind, tier, status, headline, detail, payload_json, answer, acted_by, resolved_at) VALUES (?, 'automation_proposal', 2, 'answered', 'Legacy draft', 'Prior detail', ?, 'approve', ?, '2026-11-24T12:00:00Z')")
                .bind(format!("legacy-{index}"))
                .bind(payload)
                .bind(decisions::ACTOR_JESSE)
                .execute(&pool)
                .await.unwrap();
        }
        let drafts = approved_automation_drafts(&pool, &[]).await.unwrap();
        assert_eq!(drafts.len(), 3);
        for (id, task) in &reviewed {
            assert!(drafts
                .iter()
                .any(|draft| &draft.schedule_id == id && draft.task == *task));
        }
        let drafts = approved_automation_drafts(&pool, &[id, reviewed[0].0.clone()])
            .await
            .unwrap();
        assert_eq!(drafts.len(), 1);
        assert_eq!(drafts[0].schedule_id, reviewed[1].0);
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::serial]
    async fn roster_and_approval_routes_keep_the_worker_and_schedule_contracts() {
        use axum::body::{to_bytes, Body};
        use axum::http::{Method, Request};
        use serde_json::{json, Value};
        use tower::ServiceExt;

        async fn request(
            app: &Router,
            method: Method,
            uri: &str,
            body: Option<Value>,
        ) -> (StatusCode, Value) {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri(uri)
                        .header("content-type", "application/json")
                        .body(body.map_or_else(Body::empty, |value| Body::from(value.to_string())))
                        .unwrap(),
                )
                .await
                .unwrap();
            let status = response.status();
            let bytes = to_bytes(response.into_body(), 1_048_576).await.unwrap();
            (
                status,
                serde_json::from_slice(&bytes).unwrap_or(Value::Null),
            )
        }

        crate::test_support::test_root();
        // The cron workers must live on this test's Tokio runtime.
        let root = tempfile::tempdir().unwrap();
        let sessions = Arc::new(permagent::session::SessionManager::new(
            root.path().to_owned(),
        ));
        let manager = permagent::execution::manager::AgentManager::new(
            sessions,
            root.path().join("schedules.json"),
            None,
            permagent::config::GooseMode::default(),
        )
        .await
        .unwrap();
        let state = AppState::with_agent_manager(true, Some(Arc::new(manager)))
            .await
            .unwrap();
        for worker in state.agent_config.write().await.workers.values_mut() {
            worker.availability_check = "always".into();
        }
        let pool = state.session_manager().pool_clone().await.unwrap();
        let app = routes(state.clone())
            .merge(crate::routes::agents_surface::routes(state.clone()))
            .merge(crate::routes::schedule::routes(state))
            .layer(Extension(AuthPrincipal::Master));

        let (status, roster) = request(&app, Method::GET, "/api/agents/roster", None).await;
        assert_eq!(status, StatusCode::OK);
        let worker_ids: std::collections::HashSet<_> = roster["workers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|worker| worker["id"].as_str().unwrap())
            .collect();
        assert_eq!(
            worker_ids,
            permagent::agents::self_knowledge::WORKER_DESCRIPTORS
                .iter()
                .map(|worker| worker.id)
                .collect()
        );
        assert_eq!(roster["recent_activity"]["status"], "ok");
        let scheduler = roster["workers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|worker| worker["id"] == "scheduler")
            .unwrap();
        assert!(scheduler["health_state"].is_string());
        assert_eq!(
            request(
                &app,
                Method::GET,
                "/api/agents/unknown-agent?kind=worker",
                None
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );
        for kind in ["worker", "dispatch_persona"] {
            let uri = format!("/api/agents/librarian?kind={kind}");
            let (status, detail) = request(&app, Method::GET, &uri, None).await;
            assert_eq!(status, StatusCode::OK, "{kind}");
            assert_eq!(detail["kind"], kind);
        }

        use permagent::initiative::{
            command_counter::CommandPattern,
            emit::{InitiativeOutcome, InitiativeSurface},
            gate::{GateConfig, GateInputs},
            tick::{run_initiative_tick, TickOutcome},
        };
        let command = "echo weekly-summary";
        let now = chrono::Utc::now();
        let TickOutcome::Emitted(InitiativeOutcome::DecisionCreated { decision_id }) =
            run_initiative_tick(
                &pool,
                permagent::projects::PERSONAL_PROJECT_ID,
                &GateInputs {
                    now,
                    last_activity_at: Some(now),
                    prev_tick_activity_at: None,
                    last_engagement_at: None,
                    last_proposal_at: None,
                    pattern: Some(CommandPattern {
                        normalized: command.into(),
                        count: 3,
                        exemplars: vec![command.into()],
                    }),
                },
                &GateConfig::default(),
                None,
                InitiativeSurface::Inbox,
            )
            .await
            .unwrap()
        else {
            panic!("Initiative did not file a decision");
        };
        let schedule_id = format!("initiative-{decision_id}");
        let answer_uri = format!("/api/decisions/{decision_id}/answer");
        let (status, answered) = request(
            &app,
            Method::POST,
            &answer_uri,
            Some(json!({"answer": "approve"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{answered}");
        assert_eq!(answered["effect"], decisions::AUTOMATION_DRAFT_APPROVED);
        assert_eq!(
            request(
                &app,
                Method::POST,
                &answer_uri,
                Some(json!({"answer": "approve"}))
            )
            .await
            .0,
            StatusCode::CONFLICT
        );

        let drafts_route = "/api/decisions/automation-drafts";
        let (status, drafts) = request(&app, Method::GET, drafts_route, None).await;
        assert_eq!(status, StatusCode::OK);
        let drafts: Vec<_> = drafts
            .as_array()
            .unwrap()
            .iter()
            .filter(|draft| draft["scheduleId"] == schedule_id.as_str())
            .collect();
        assert_eq!(drafts.len(), 1);
        let task = drafts[0]["task"].as_str().unwrap();
        assert!(task.contains(command));
        assert!(!task.contains("I noticed"), "{task}");

        let work_route = "/api/agents/scheduler/work";
        let (_, before) = request(&app, Method::GET, work_route, None).await;
        assert_eq!(before["scheduled_jobs"]["status"], "ok");
        assert!(!before["scheduled_jobs"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|job| job["id"] == schedule_id.as_str()));
        let schedule = json!({
            "id": schedule_id,
            "recipe": {
                "version": "1.0.0",
                "title": drafts[0]["title"],
                "description": drafts[0]["task"],
                "prompt": drafts[0]["task"],
            },
            "at": chrono::Utc::now() + chrono::Duration::days(1),
        });
        let schedule_route = "/schedule/create";
        for (expected, body) in [
            (StatusCode::OK, schedule.clone()),
            (StatusCode::CONFLICT, schedule),
        ] {
            let (status, result) = request(&app, Method::POST, schedule_route, Some(body)).await;
            assert_eq!(status, expected, "{result}");
        }
        let (status, work) = request(&app, Method::GET, work_route, None).await;
        assert_eq!(status, StatusCode::OK);
        let jobs: Vec<_> = work["scheduled_jobs"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|job| job["id"] == schedule_id.as_str())
            .collect();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0]["run_count"], 0);
        let (_, other_work) = request(&app, Method::GET, "/api/agents/librarian/work", None).await;
        assert_eq!(other_work["scheduled_jobs"]["status"], "ok");
        assert!(!other_work["scheduled_jobs"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|job| job["id"] == schedule_id.as_str()));
        let (_, remaining) = request(&app, Method::GET, drafts_route, None).await;
        assert!(!remaining
            .as_array()
            .unwrap()
            .iter()
            .any(|draft| draft["scheduleId"] == schedule_id.as_str()));
    }

    /// `approveStartsReview` is true exactly where the answer route would
    /// start an independent review: an open `approve_review` of a native goal.
    #[tokio::test]
    async fn approve_starts_review_only_for_an_open_native_goal_approval() {
        use permagent::session::spectral_schema::init_spectral_db;
        let pool = permagent::sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        init_spectral_db(&pool).await.unwrap();
        // The binding row references a card; this test needs only the row.
        permagent::sqlx::query("PRAGMA foreign_keys = OFF")
            .execute(&pool)
            .await
            .unwrap();
        for (goal, authority) in [
            ("goal-native", "native"),
            ("goal-tracked", "legacy_unverified"),
        ] {
            permagent::sqlx::query(
                "INSERT INTO goal_execution_bindings(goal_id,project_id,authority) \
                 VALUES(?,'project',?)",
            )
            .bind(goal)
            .bind(authority)
            .execute(&pool)
            .await
            .unwrap();
        }

        let native = decision_for("approve_review", "open", Some("goal-native"));
        assert!(approve_starts_review(&pool, &native).await);
        for (kind, status, goal) in [
            ("approve_review", "open", Some("goal-tracked")),
            ("approve_review", "open", Some("goal-without-a-row")),
            ("approve_review", "open", None),
            ("approve_review", "answered", Some("goal-native")),
            ("risk_gate", "open", Some("goal-native")),
        ] {
            let decision = decision_for(kind, status, goal);
            assert!(
                !approve_starts_review(&pool, &decision).await,
                "{kind} {status} {goal:?}"
            );
        }
    }

    /// GuardError → HTTP status mapping (documented contract; effect errors
    /// surface in `effect_error` with the answer already 200-committed).
    fn status_for_guard_error(err: &GuardError) -> StatusCode {
        match err {
            GuardError::NotFound(_) => StatusCode::NOT_FOUND,
            GuardError::Invalid(_) => StatusCode::BAD_REQUEST,
            GuardError::Denied(_) => StatusCode::FORBIDDEN,
            GuardError::Db(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    /// (b) Required unit test: Tier-2 answered by anyone but 'jesse' → 403.
    #[tokio::test]
    async fn tier2_answer_by_non_jesse_maps_to_403() {
        use permagent::session::spectral_schema::init_spectral_db;
        let pool = permagent::sqlx::sqlite::SqlitePoolOptions::new()
            .connect("sqlite::memory:")
            .await
            .unwrap();
        init_spectral_db(&pool).await.unwrap();

        let d = decisions::create_decision(
            &pool,
            decisions::NewDecision {
                kind: "risk_gate".to_string(),
                headline: Some("Permission to push the release".to_string()),
                detail: Some("merge_to_main risk gate".to_string()),
                payload: serde_json::json!({
                    "action_class": "merge_to_main",
                    "description": "publish",
                    "requested_by": "test"
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(d.tier, 2);

        let answer = DecisionAnswer {
            answer: "approve".to_string(),
            ..Default::default()
        };
        let err = decisions::answer_decision(&pool, &d.id, &answer, decisions::ACTOR_HENRY)
            .await
            .unwrap_err();
        assert_eq!(
            status_for_answer_error(&err),
            StatusCode::FORBIDDEN,
            "Tier-2 with acted_by != 'jesse' must map to 403: {:?}",
            err
        );
    }

    #[tokio::test]
    async fn correction_scheduled_authority_refusal_keeps_existing_http_shape() {
        let pool = permagent::sqlx::sqlite::SqlitePoolOptions::new()
            .connect("sqlite::memory:")
            .await
            .unwrap();
        permagent::session::spectral_schema::init_spectral_db(&pool)
            .await
            .unwrap();
        permagent::session::spectral_schema::apply_schedule_pause_schema(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO decisions(id, kind, tier, headline, detail, payload_json, created_at)
            VALUES ('paused', 'unblock', 0, 'pause', 'fixture', ?, '2026-09-22')",
        )
        .bind(serde_json::json!({"reason": decisions::CONSECUTIVE_FAILURE_LIMIT}).to_string())
        .execute(&pool)
        .await
        .unwrap();
        let answer = DecisionAnswer {
            answer: "approve".to_string(),
            ..Default::default()
        };
        for (actor, principal) in [
            (decisions::ACTOR_JESSE, ""),
            (decisions::ACTOR_HENRY, "master"),
        ] {
            let error = decisions::answer_decision_with_principal(
                &pool, "paused", &answer, actor, principal,
            )
            .await
            .unwrap_err();
            assert!(matches!(&error, AnswerError::Forbidden(_)));
            let expected = error.to_string(); // AnswerError::Display is the response contract.
            let response =
                scheduler_answer_error(permagent::scheduler::SchedulerError::AnswerRefused(error));
            assert_eq!(response, (StatusCode::FORBIDDEN, expected));
        }
        assert_eq!(
            decisions::get_decision(&pool, "paused")
                .await
                .unwrap()
                .unwrap()
                .status,
            "open"
        );
    }

    #[tokio::test]
    async fn error_status_mapping_is_exhaustive() {
        assert_eq!(
            status_for_answer_error(&AnswerError::NotFound),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            status_for_answer_error(&AnswerError::AlreadyResolved("answered".into())),
            StatusCode::CONFLICT
        );
        assert_eq!(
            status_for_answer_error(&AnswerError::Invalid("x".into())),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            status_for_answer_error(&AnswerError::Db("x".into())),
            StatusCode::INTERNAL_SERVER_ERROR
        );
        assert_eq!(
            status_for_guard_error(&GuardError::Denied("x".into())),
            StatusCode::FORBIDDEN
        );
    }

    // ── Approve spine: dependent promotion surfaced, never discarded ──

    /// approve_review through `execute_effect`: the approval commits, the
    /// eligible dependent is actually promoted, and the healthy path carries
    /// no warning (bug-sweep wave 1: the promotion Result used to be
    /// `let _ =` — a failure left dependents blocked with no cause). The
    /// failure seam itself is unit-tested in
    /// `goal_transition::promote_or_warn_failure_returns_warning_with_ids`.
    #[tokio::test]
    async fn approve_effect_promotes_dependents_without_warning() {
        use permagent::projects::PERSONAL_PROJECT_ID;
        let pool = memory_pool().await;
        let trunk = tempfile::tempdir().unwrap();
        let worktrees = tempfile::tempdir().unwrap();
        let worktree = worktrees.path().join("approved-goal");
        let git = |root: &std::path::Path, args: &[&str]| {
            let output = std::process::Command::new("git")
                .arg("-C")
                .arg(root)
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        };
        git(trunk.path(), &["init", "-b", "main"]);
        git(trunk.path(), &["config", "user.email", "test@example.com"]);
        git(trunk.path(), &["config", "user.name", "Test"]);
        std::fs::write(trunk.path().join("README.md"), "base\n").unwrap();
        git(trunk.path(), &["add", "README.md"]);
        git(trunk.path(), &["commit", "-m", "base"]);
        let baseline = git(trunk.path(), &["rev-parse", "HEAD"]);
        git(
            trunk.path(),
            &[
                "worktree",
                "add",
                "-b",
                "goal/approved-goal",
                worktree.to_str().unwrap(),
            ],
        );
        std::fs::write(worktree.join("work.txt"), "approved work\n").unwrap();
        git(&worktree, &["add", "work.txt"]);
        git(&worktree, &["commit", "-m", "approved work"]);
        let head = git(&worktree, &["rev-parse", "HEAD"]);
        permagent::projects::update_project(
            &pool,
            PERSONAL_PROJECT_ID,
            permagent::projects::UpdateProject {
                root_path: Some(Some(trunk.path().to_string_lossy().into_owned())),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        permagent::cards::seed_goal_columns(&pool, PERSONAL_PROJECT_ID)
            .await
            .unwrap();
        let review_col = permagent::cards::get_goal_column(&pool, PERSONAL_PROJECT_ID, "review")
            .await
            .unwrap()
            .unwrap();
        let triage_col = permagent::cards::get_goal_column(&pool, PERSONAL_PROJECT_ID, "triage")
            .await
            .unwrap()
            .unwrap();

        let goal = permagent::cards::create_card(
            &pool,
            permagent::cards::CreateCard {
                project_id: PERSONAL_PROJECT_ID.to_string(),
                title: "Goal under review".to_string(),
                description: None,
                card_type: Some("goal".to_string()),
                column_id: Some(review_col.id.clone()),
                created_by: None,
                // Approval is allowed only for a verified head, and dependent
                // promotion happens only after that head lands on trunk.
                metadata_json: Some(serde_json::json!({
                    "dispatch_evidence": {
                        "worktree_path": worktree,
                        "baseline_commit": baseline,
                        "head_commit": head,
                        "commits": [format!("{head} approved work")],
                        "verdict": {"status": "pass"},
                    },
                })),
            },
        )
        .await
        .unwrap();
        let dependent = permagent::cards::create_card(
            &pool,
            permagent::cards::CreateCard {
                project_id: PERSONAL_PROJECT_ID.to_string(),
                title: "Dependent goal waiting on the review".to_string(),
                description: None,
                card_type: Some("goal".to_string()),
                column_id: Some(triage_col.id.clone()),
                created_by: None,
                metadata_json: Some(serde_json::json!({"depends_on": [goal.id]})),
            },
        )
        .await
        .unwrap();

        let d = decisions::create_decision(
            &pool,
            decisions::NewDecision {
                kind: "approve_review".to_string(),
                goal_id: Some(goal.id.clone()),
                project_id: Some(PERSONAL_PROJECT_ID.to_string()),
                headline: Some("Approve the finished work on the test goal".to_string()),
                detail: Some("evidence: tests pass".to_string()),
                payload: serde_json::json!({}),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let (answered, proof) = decisions::answer_decision(
            &pool,
            &d.id,
            &DecisionAnswer {
                answer: "approve".to_string(),
                ..Default::default()
            },
            decisions::ACTOR_JESSE,
        )
        .await
        .unwrap();

        let (effect, warning) = execute_effect(&pool, &answered, proof).await.unwrap();
        let claim_key = decisions::effect_outbox_claim_key(&answered.id, &answered.kind).unwrap();
        decisions::mark_effect_outbox_applied(&pool, &claim_key)
            .await
            .unwrap();
        assert!(
            effect
                .as_deref()
                .is_some_and(|value| value.starts_with("goal approved: Review → Complete; landed:")),
            "approval must land before promoting dependents: {effect:?}"
        );
        assert!(
            warning.is_none(),
            "healthy path must not warn: {:?}",
            warning
        );

        let dep_card = permagent::cards::get_card(&pool, &dependent.id)
            .await
            .unwrap()
            .unwrap();
        let dep_col = permagent::cards::get_column(&pool, &dep_card.column_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            dep_col.state_binding.as_deref(),
            Some("ready"),
            "the dependent goal must be promoted once its dependency completes"
        );
        let outbox_status: String =
            permagent::sqlx::query_scalar("SELECT status FROM effect_outbox WHERE claim_key = ?")
                .bind(claim_key)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(outbox_status, "applied");
    }

    // ── Tool-confirmation bridge round-trip (the real trust-mode fix) ──
    //
    // The risk-bearing logic is `tool_confirmation_from_decision` (answer →
    // routing keys + PermissionConfirmation) and its delivery through
    // `Agent::handle_confirmation` — the same channel a parked
    // `handle_approval_tool_requests` await is suspended on. Both are exercised
    // with an in-memory decisions DB + a real Agent (no AppState / no on-disk DB:
    // the AppState session store is a process singleton whose path is not
    // openable under `cargo test` on every platform). Mirrors the sibling tier2
    // test's in-memory pool and the Agent::new()+handle_confirmation tests in
    // crates/goose/src/agents/agent.rs.

    use permagent::agents::Agent;
    use permagent::session::spectral_schema::init_spectral_db;

    async fn memory_pool() -> Pool<Sqlite> {
        // max_connections(1): `sqlite::memory:` gives each pool connection its
        // OWN separate database, so a multi-connection pool makes writes on one
        // connection invisible to reads on another (a `pool.begin()` transaction
        // can land on a fresh, empty DB). Pin to a single shared connection so
        // the whole test sees one consistent in-memory database.
        let pool = permagent::sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        init_spectral_db(&pool).await.unwrap();
        pool
    }

    #[tokio::test]
    async fn project_intel_approve_effect_deduplicates_and_updates_items() {
        let pool = memory_pool().await;
        let project = permagent::projects::create_project(
            &pool,
            permagent::projects::CreateProject {
                name: "Acme".to_string(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let decision = decisions::create_decision(
            &pool,
            decisions::NewDecision {
                kind: "project_intel_proposal".to_string(),
                headline: Some("Approve intelligence for Acme".to_string()),
                detail: Some("competitor: Rival (source: https://rival.example)".to_string()),
                payload: serde_json::json!({
                    "project_id": project.id,
                    "project_name": "Acme",
                    "items": [{
                        "kind": "competitor",
                        "name": "CAFÉ",
                        "note": "Competes on workflow",
                        "source_url": "https://rival.example"
                    }, {
                        "kind": "partner",
                        "name": "Ally",
                        "note": "Integrates with the platform",
                        "source_url": "https://ally.example"
                    }]
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let (answered, proof) = decisions::answer_decision(
            &pool,
            &decision.id,
            &DecisionAnswer {
                answer: "approve".to_string(),
                ..Default::default()
            },
            decisions::ACTOR_JESSE,
        )
        .await
        .unwrap();
        let (effect, warning) = execute_effect(&pool, &answered, proof).await.unwrap();
        assert!(warning.is_none());
        assert!(effect.unwrap().contains("2 item(s) added/updated"));

        let refresh = decisions::create_decision(
            &pool,
            decisions::NewDecision {
                kind: "project_intel_proposal".to_string(),
                headline: Some("Refresh intelligence for Acme".to_string()),
                detail: Some(
                    "competitor: rIvAl (source: https://rival.example/updated)".to_string(),
                ),
                payload: serde_json::json!({
                    "project_id": project.id,
                    "project_name": "Acme",
                    "items": [{
                        "kind": "competitor",
                        "name": "café",
                        "note": "Now competes on orchestration",
                        "source_url": "https://rival.example/updated"
                    }]
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        // Guard the exact trap this test previously fell into: a proposal missing
        // a required field (e.g. `detail`) is stored as `malformed`, and approving
        // it is a silent no-op — which would make the dedup below look broken.
        assert_eq!(
            refresh.kind, "project_intel_proposal",
            "refresh proposal must be valid, not stored as malformed"
        );
        let (answered, proof) = decisions::answer_decision(
            &pool,
            &refresh.id,
            &DecisionAnswer {
                answer: "approve".to_string(),
                ..Default::default()
            },
            decisions::ACTOR_JESSE,
        )
        .await
        .unwrap();
        execute_effect(&pool, &answered, proof).await.unwrap();

        let count: i64 = permagent::sqlx::query_scalar(
            "SELECT COUNT(*) FROM project_intel WHERE project_id = ?",
        )
        .bind(&project.id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(count, 2);
        let stored: (String, String, String) = permagent::sqlx::query_as(
            "SELECT name, note, source_url FROM project_intel
             WHERE project_id = ? AND kind = 'competitor'",
        )
        .bind(&project.id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            stored,
            (
                "café".to_string(),
                "Now competes on orchestration".to_string(),
                "https://rival.example/updated".to_string()
            )
        );
    }

    #[tokio::test]
    async fn project_intel_approve_after_project_delete_writes_nothing() {
        let pool = memory_pool().await;
        let project = permagent::projects::create_project(
            &pool,
            permagent::projects::CreateProject {
                name: "Vanishing Project".to_string(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let decision = decisions::create_decision(
            &pool,
            decisions::NewDecision {
                kind: "project_intel_proposal".to_string(),
                headline: Some("Approve intelligence for a project".to_string()),
                detail: Some("competitor: Rival (source: https://rival.example)".to_string()),
                payload: serde_json::json!({
                    "project_id": project.id,
                    "project_name": project.name,
                    "items": [{
                        "kind": "competitor",
                        "name": "Rival",
                        "note": "Competes on workflow",
                        "source_url": "https://rival.example"
                    }]
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(permagent::projects::delete_project(&pool, &project.id)
            .await
            .unwrap());
        let (answered, proof) = decisions::answer_decision(
            &pool,
            &decision.id,
            &DecisionAnswer {
                answer: "approve".to_string(),
                ..Default::default()
            },
            decisions::ACTOR_JESSE,
        )
        .await
        .unwrap();

        let (effect, warning) = execute_effect(&pool, &answered, proof).await.unwrap();

        assert_eq!(
            effect.as_deref(),
            Some("project \"Vanishing Project\" no longer exists; nothing was written")
        );
        assert!(warning.is_none());
        let intel_count: i64 = permagent::sqlx::query_scalar(
            "SELECT COUNT(*) FROM project_intel WHERE project_id = ?",
        )
        .bind(&project.id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(intel_count, 0);
    }

    /// A live tool approval sits first in the ranked inbox even among a dozen
    /// other open items, so the default top-10 page can never hide the card a
    /// person is waiting on.
    #[tokio::test]
    async fn a_live_tool_approval_ranks_first_in_a_crowded_inbox() {
        let pool = permagent::sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        permagent::session::spectral_schema::init_spectral_db(&pool)
            .await
            .unwrap();
        for i in 0..14 {
            decisions::create_decision(
                &pool,
                decisions::NewDecision {
                    kind: "malformed".to_string(),
                    headline: Some(format!("older item {i}")),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        }
        let approval = decisions::create_decision(
            &pool,
            tool_approval_new("session-live", "call-live", "open -a Notes"),
        )
        .await
        .unwrap();
        let items = decisions::list_open_decisions(&pool).await.unwrap();
        permagent::decision_inbox::curation::rerank_listed_decisions(&pool, &items)
            .await
            .unwrap();
        let ranked = decisions::list_open_decisions(&pool).await.unwrap();
        assert!(ranked.len() > DEFAULT_INBOX_LIMIT);
        assert_eq!(ranked[0].decision.id, approval.id);
        let first_page: Vec<_> = ranked.iter().take(DEFAULT_INBOX_LIMIT).collect();
        assert!(first_page.iter().any(|i| i.decision.id == approval.id));
    }

    fn tool_approval_new(
        session_id: &str,
        request_id: &str,
        command: &str,
    ) -> decisions::NewDecision {
        decisions::NewDecision {
            kind: "tool_approval".to_string(),
            headline: Some("Approve tool call: developer__shell".to_string()),
            detail: Some(format!("run {}", command)),
            payload: serde_json::json!({
                "session_id": session_id,
                "request_id": request_id,
                "tool_name": "developer__shell",
                "arguments": {"command": command},
            }),
            ..Default::default()
        }
    }

    /// Create then answer a tool_approval decision, returning the answered row.
    async fn create_and_answer(
        pool: &Pool<Sqlite>,
        session_id: &str,
        request_id: &str,
        command: &str,
        answer: &str,
    ) -> decisions::Decision {
        let d =
            decisions::create_decision(pool, tool_approval_new(session_id, request_id, command))
                .await
                .unwrap();
        assert_ne!(
            d.kind, "malformed",
            "valid tool_approval must not be malformed"
        );
        assert_eq!(d.tier, 2, "tool_approval is human-only (Tier 2)");
        let (answered, _proof) = decisions::answer_decision(
            pool,
            &d.id,
            &DecisionAnswer {
                answer: answer.to_string(),
                ..Default::default()
            },
            decisions::ACTOR_JESSE,
        )
        .await
        .unwrap();
        answered
    }

    #[tokio::test]
    async fn tool_confirmation_from_answered_decision_maps_approve_and_reject() {
        let pool = memory_pool().await;

        let approved = create_and_answer(&pool, "sess-1", "req-1", "ls", "approve").await;
        let (session_id, request_id, confirmation, effect) =
            tool_confirmation_from_decision(&approved).unwrap();
        assert_eq!(session_id, "sess-1");
        assert_eq!(request_id, "req-1");
        assert_eq!(confirmation.permission, Permission::AllowOnce);
        assert!(effect.contains("approved"), "effect: {}", effect);

        let rejected = create_and_answer(&pool, "sess-2", "req-2", "rm -rf /tmp/x", "reject").await;
        let (_s, _r, confirmation, effect) = tool_confirmation_from_decision(&rejected).unwrap();
        assert_eq!(confirmation.permission, Permission::DenyOnce);
        assert!(effect.contains("denied"), "effect: {}", effect);
    }

    /// End-to-end: an answered tool_approval decision, mapped and delivered
    /// through `Agent::handle_confirmation`, unblocks a parked
    /// `ToolConfirmationRouter` await — approve→AllowOnce (tool runs),
    /// reject→DenyOnce (tool skipped) — the exact await
    /// `handle_approval_tool_requests` suspends the turn on.
    #[tokio::test]
    async fn answered_tool_approval_unblocks_parked_agent_await() {
        let pool = memory_pool().await;

        // Approve → AllowOnce (tool runs).
        {
            let agent = Agent::new();
            let rx = agent
                .tool_confirmation_router
                .register("req-approve".to_string())
                .await
                .expect("register confirmation waiter");
            let answered = create_and_answer(&pool, "s-a", "req-approve", "ls", "approve").await;
            let (_sid, request_id, confirmation, _msg) =
                tool_confirmation_from_decision(&answered).unwrap();
            assert!(
                agent.handle_confirmation(request_id, confirmation, permagent::permission::permission_confirmation::ConfirmationProvenance::Bearer).await,
                "a parked waiter must report delivered=true"
            );
            let delivered = tokio::time::timeout(std::time::Duration::from_secs(5), rx)
                .await
                .expect("deliver must unblock the parked await")
                .expect("confirmation sender must not have been dropped");
            assert_eq!(delivered.permission, Permission::AllowOnce);
        }

        // Reject → DenyOnce (tool skipped, turn continues).
        {
            let agent = Agent::new();
            let rx = agent
                .tool_confirmation_router
                .register("req-deny".to_string())
                .await
                .expect("register confirmation waiter");
            let answered = create_and_answer(&pool, "s-d", "req-deny", "rm", "reject").await;
            let (_sid, request_id, confirmation, _msg) =
                tool_confirmation_from_decision(&answered).unwrap();
            assert!(
                agent.handle_confirmation(request_id, confirmation, permagent::permission::permission_confirmation::ConfirmationProvenance::Bearer).await,
                "a parked waiter must report delivered=true"
            );
            let delivered = tokio::time::timeout(std::time::Duration::from_secs(5), rx)
                .await
                .expect("deliver must unblock the parked await")
                .expect("confirmation sender must not have been dropped");
            assert_eq!(delivered.permission, Permission::DenyOnce);
        }
    }

    // ── Delivery honesty (no live waiter ⇒ no success claim) ──

    /// The effect the user reads must track what the delivery actually did:
    /// delivered=true keeps the mapped message; delivered=false becomes the
    /// honest no-waiter report — which must never contain the success claims.
    #[test]
    fn delivery_effect_is_honest_about_no_waiter() {
        assert_eq!(
            delivery_effect(true, "approved — running 'developer__shell'".into()),
            Ok("approved — running 'developer__shell'".to_string())
        );

        let err = delivery_effect(false, "approved — running 'developer__shell'".into())
            .expect_err("no waiter must be an effect failure");
        assert_eq!(err, NO_WAITER_EFFECT);
        assert!(err.contains("nothing was run"));
        assert!(
            !err.contains("running") && !err.contains("approved —"),
            "honest report must not echo the success claim: {}",
            err
        );
    }

    /// End-to-end for the stale case (turn cancelled / daemon restarted /
    /// answered via the legacy prompt first): the answered decision maps fine,
    /// but no waiter is registered — `handle_confirmation` reports false, the
    /// effect becomes the honest no-waiter report, and the failure lands on the
    /// audit chain via the same `record_effect_failure` path goal-effects use
    /// (exactly what `answer_decision_handler` does on the Err branch).
    #[tokio::test]
    async fn undeliverable_tool_approval_reports_honestly_and_audits() {
        let pool = memory_pool().await;
        let agent = Agent::new(); // nothing registered — no live turn

        let answered = create_and_answer(&pool, "s-gone", "req-gone", "ls", "approve").await;
        let (_sid, request_id, confirmation, effect_msg) =
            tool_confirmation_from_decision(&answered).unwrap();

        let delivered = agent
            .handle_confirmation(
                request_id,
                confirmation,
                permagent::permission::permission_confirmation::ConfirmationProvenance::Bearer,
            )
            .await;
        assert!(!delivered, "no registered waiter must report false");

        let effect = delivery_effect(delivered, effect_msg)
            .expect_err("undelivered confirmation must surface as an effect failure");
        record_effect_failure(&pool, &answered, &effect).await;

        // The fabricated success claim is gone; the audit chain records the truth.
        let outcome: String = permagent::sqlx::query_scalar(
            "SELECT outcome FROM decision_audit WHERE decision_id = ? ORDER BY seq DESC LIMIT 1",
        )
        .bind(&answered.id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(outcome, format!("effect_error: {}", NO_WAITER_EFFECT));
    }

    // ── session_gate answer effect (S3, #429) ──
    //
    // The relay into the session's stdin is S5 (#431); until it lands the
    // effect must be HONEST (the session did not advance) and ACTIONABLE (the
    // exact control_response line for the terminal-tab escape hatch).

    fn session_gate_new(session: &str, request: &str) -> decisions::NewDecision {
        decisions::NewDecision {
            kind: "session_gate".to_string(),
            headline: Some("A terminal session wants to run Write".to_string()),
            detail: Some("Write {\"path\":\"foo.txt\"}".to_string()),
            payload: serde_json::json!({
                "question": "Allow the session to run Write?",
                "target_session_id": session,
                "pty_session_id": "pty-1",
                "request_id": request,
                "tool_name": "Write",
                "input": {"path": "foo.txt", "content": "hello"},
                "tool_use_id": "tu_1",
                "options": ["allow", "deny"],
            }),
            ..Default::default()
        }
    }

    async fn answer_session_gate(
        pool: &Pool<Sqlite>,
        answer: &str,
    ) -> (decisions::Decision, decisions::DecisionProof) {
        let d = decisions::create_decision(pool, session_gate_new("sup-e2e", "perm_9"))
            .await
            .unwrap();
        assert_eq!(d.kind, "session_gate", "must not be malformed");
        assert_eq!(d.tier, 2, "unclassified session gates are Tier 2 (S4)");
        decisions::answer_decision(
            pool,
            &d.id,
            &DecisionAnswer {
                answer: answer.to_string(),
                ..Default::default()
            },
            decisions::ACTOR_JESSE,
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn session_gate_approve_effect_is_honest_and_carries_the_allow_line() {
        let pool = memory_pool().await;
        let (answered, proof) = answer_session_gate(&pool, "approve").await;
        let (effect, warning) = execute_effect(&pool, &answered, proof).await.unwrap();
        assert!(warning.is_none());
        let msg = effect.expect("session_gate answer must report an effect");
        assert!(msg.contains("ruling recorded: allow"), "{msg}");
        // Honest: the session has NOT advanced.
        assert!(msg.contains("still waiting"), "{msg}");
        // Actionable: the exact protocol line for the terminal-tab hatch.
        assert!(msg.contains(r#""type":"control_response""#), "{msg}");
        assert!(msg.contains("perm_9"), "{msg}");
        assert!(msg.contains(r#""behavior":"allow""#), "{msg}");
    }

    #[tokio::test]
    async fn session_gate_reject_effect_carries_the_deny_line() {
        let pool = memory_pool().await;
        let (answered, proof) = answer_session_gate(&pool, "reject").await;
        let (effect, _) = execute_effect(&pool, &answered, proof).await.unwrap();
        let msg = effect.unwrap();
        assert!(msg.contains("ruling recorded: deny"), "{msg}");
        assert!(msg.contains(r#""behavior":"deny""#), "{msg}");
        assert!(msg.contains("perm_9"), "{msg}");
    }
}
