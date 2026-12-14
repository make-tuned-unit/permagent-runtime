//! Henry's deterministic decision policy (Part B).
//!
//! Two flows, both consuming Lane L1's decisions module — never bypassing it:
//!
//! 1. [`henry_approve_on_verifier_pass`] — on a verifier-pass verdict, record
//!    an approve-with-rationale through L1's answer path as `henry-policy`.
//!    The tier gate lives in [`crate::decisions::answer_decision`]: a Tier-2
//!    decision answered by henry-policy is rejected there (Forbidden / HTTP
//!    403) and the goal does not move — tested end-to-end below.
//!
//! 2. [`resume_answered_decision`] — resume:auto for the answer shapes L1's
//!    route-level `execute_effect` does NOT cover: `choice` answers,
//!    `unblock` answered with `input`, and approved worker capability gates
//!    on a parked goal. The goal becomes re-dispatch-eligible (Triage → Ready
//!    through the guard, attention flag cleared, attempt cap extended) and is
//!    then handed to the dispatcher (D10) — until that nudge existed nothing
//!    in the tree picked a Ready goal up except the manual `resume_roadmap`
//!    tool, so "eligible" meant "waiting indefinitely".
//!
//! Everything here is deterministic Rust. Zero cloud tokens.

use sqlx::{Pool, Sqlite};

use crate::decisions::{self, AnswerError, Decision, DecisionAnswer, DecisionProof};
use crate::goal_state::GoalAction;
use crate::goal_transition::{self, GuardError, TransitionEffects};

/// Outcome of a Henry policy approval: the answered decision plus what the
/// gated effect did (or why it failed — the answer itself is already
/// committed and audited, mirroring L1's route contract).
#[derive(Debug)]
pub struct HenryApproval {
    pub decision: Decision,
    pub effect: Option<String>,
    pub effect_error: Option<String>,
}

/// Tier-1 auto-approval on verifier pass, acted_by `henry-policy`.
///
/// Calls L1's [`decisions::answer_decision`] — the tier gate there is the
/// enforcement: Tier-2 decisions return [`AnswerError::Forbidden`] and
/// nothing else happens. On success the minted [`DecisionProof`] drives the
/// Approve transition through the goal-transition guard.
///
/// Landing rule (owner, 2026-11-08): code lands only on an explicit reviewer
/// APPROVE or a filter Pass, and an unattended path gains nothing. A verifier
/// pass is neither, so henry-policy never answers the `approve_review` of a
/// goal in the native execution journal ([`owner_review_required`]): the
/// decision stays open for the owner, the reason is recorded on the card, and
/// this returns [`AnswerError::Forbidden`]. Goals outside the journal keep
/// the behaviour below.
pub async fn henry_approve_on_verifier_pass(
    pool: &Pool<Sqlite>,
    decision_id: &str,
    rationale: &str,
) -> Result<HenryApproval, AnswerError> {
    if let Some(reason) = owner_review_required(pool, decision_id).await? {
        return Err(AnswerError::Forbidden(reason));
    }
    let answer = DecisionAnswer {
        answer: "approve".to_string(),
        note: Some(rationale.to_string()),
        ..Default::default()
    };
    let (decision, proof) =
        decisions::answer_decision(pool, decision_id, &answer, decisions::ACTOR_HENRY).await?;

    let (effect, effect_error) = match henry_approve_effect(pool, &decision, proof).await {
        Ok((effect, warning)) => {
            if let Some(ref w) = warning {
                record_effect_error(pool, &decision, w).await;
            }
            (effect, warning)
        }
        Err(e) => {
            let msg = e.to_string();
            record_effect_error(pool, &decision, &msg).await;
            (None, Some(msg))
        }
    };

    Ok(HenryApproval {
        decision,
        effect,
        effect_error,
    })
}

/// Why henry-policy must leave this `approve_review` open for the owner, if it
/// must: its goal has an execution binding row
/// ([`crate::goal_candidates::execution_binding_authority`]).
/// - A native goal lands only through an actual Approved native review
///   (`decisions_effects::apply_native_review_approval`); answering it here
///   would mark it Complete with nothing landed (or be refused as a replay
///   after the decision is consumed).
/// - A tracked legacy/unverified goal has no reviewer that can approve it, and
///   a verifier pass alone may not land it unattended.
///
/// Records the reason on the card. Any other decision (no goal, not
/// `approve_review`, or a goal outside the journal) returns `None` and is
/// answered as before.
async fn owner_review_required(
    pool: &Pool<Sqlite>,
    decision_id: &str,
) -> Result<Option<String>, AnswerError> {
    let Some(decision) = decisions::get_decision(pool, decision_id)
        .await
        .map_err(AnswerError::Db)?
    else {
        return Ok(None);
    };
    let Some(goal_id) = decision
        .goal_id
        .as_deref()
        .filter(|_| decision.kind == "approve_review")
    else {
        return Ok(None);
    };
    let authority = crate::goal_candidates::execution_binding_authority(pool, goal_id)
        .await
        .map_err(|e| AnswerError::Db(e.to_string()))?;
    let reason = match authority.as_deref() {
        None => return Ok(None),
        Some("native") => {
            "verifier auto-approve left this review for the owner: a native goal lands only \
             through an approved native review, and approving it here would mark it Complete \
             with nothing landed"
        }
        Some(_) => {
            "verifier auto-approve left this review for the owner: no reviewer can approve this \
             goal (it has no native binding), and a verifier pass alone may not land it \
             unattended"
        }
    };
    crate::goal_candidates::record_owner_review_required(
        pool,
        goal_id,
        decisions::ACTOR_HENRY,
        decision_id,
        reason,
    )
    .await;
    Ok(Some(reason.to_string()))
}

/// Audit-record an effect failure/warning. Last resort on this spine: if the
/// audit write itself fails, that is logged rather than discarded.
async fn record_effect_error(pool: &Pool<Sqlite>, decision: &Decision, error: &str) {
    if let Err(audit_err) =
        decisions::record_effect_outcome(pool, decision, &format!("effect_error: {}", error)).await
    {
        tracing::error!(
            decision_id = %decision.id,
            "henry-policy effect error could not be audit-recorded: {} (original error: {})",
            audit_err,
            error
        );
    }
}

/// The gated effect of a Henry-approved `approve_review`: Review → Complete
/// through the guard, then dependent promotion. Other kinds record only.
///
/// Returns `(effect, warning)` — the warning carries a dependent-promotion
/// failure that happened AFTER the approval committed; it surfaces in
/// [`HenryApproval::effect_error`] and the audit log instead of being
/// discarded (bug-sweep wave 1).
async fn henry_approve_effect(
    pool: &Pool<Sqlite>,
    decision: &Decision,
    proof: DecisionProof,
) -> Result<(Option<String>, Option<String>), GuardError> {
    if decision.kind != "approve_review" {
        return Ok((None, None));
    }
    let goal_id = match decision.goal_id.as_deref() {
        Some(g) => g,
        None => return Ok((None, None)),
    };

    // A registered Council program has an exact successor frontier and a
    // typed landing/evidence contract. Route it through the same authoritative
    // effect seam used by the normal approval/outbox path. The legacy promoter
    // below remains deliberately limited to cards with no registered program;
    // mixing the two would allow an unrelated or approval-gated dependent to
    // start merely because Henry's Tier-1 verifier path answered a decision.
    let card = crate::cards::get_card(pool, goal_id)
        .await
        .map_err(GuardError::Db)?
        .ok_or_else(|| GuardError::NotFound(format!("goal '{goal_id}' not found")))?;
    let program_registered = match card.metadata_json.get("program") {
        None => false,
        Some(program) => {
            let object = program.as_object().ok_or_else(|| {
                GuardError::Invalid(format!(
                    "goal '{goal_id}' has malformed registered program metadata"
                ))
            })?;
            let manifest = object
                .get("manifest")
                .and_then(serde_json::Value::as_str)
                .filter(|manifest| !manifest.trim().is_empty())
                .ok_or_else(|| {
                    GuardError::Invalid(format!(
                        "goal '{goal_id}' has a registered program without a valid manifest"
                    ))
                })?;
            let _ = manifest;
            true
        }
    };
    if program_registered {
        return crate::decisions_effects::apply_decision_effect(
            pool,
            decision,
            proof,
            "approve_review",
        )
        .await;
    }

    goal_transition::advance_goal_checked(
        pool,
        goal_id,
        GoalAction::Approve,
        decisions::ACTOR_HENRY,
        Some(proof),
        TransitionEffects {
            review_notes: decision.answer_note.clone(),
            ..Default::default()
        },
    )
    .await?;
    // D10: promoting the dependents is not enough — nothing dispatched them.
    let warning = match decision.project_id.as_deref() {
        Some(project_id) => {
            crate::agents::platform_extensions::orchestrator::promote_and_dispatch_dependents(
                pool, project_id, goal_id,
            )
            .await
        }
        None => None,
    };
    Ok((
        Some("goal approved: Review → Complete (henry-policy, verifier pass)".to_string()),
        warning,
    ))
}

/// resume:auto for answer shapes L1's `execute_effect` does not cover:
/// `("choice", "choice")`, `("unblock", "input")`, and approved capability
/// `risk_gate` decisions on a PARKED goal.
///
/// Re-dispatch eligibility = (Failed | Triage) → Ready through the guard with
/// `needs_human_attention` cleared and the attempt cap extended (same shape
/// as L1's unblock-approve effect). Returns `Ok(None)` when the decision is
/// Capability gates are identified by the `worker_capability_request` action
/// class stored in their typed payload. Other approved risk gates are not
/// resumable. Returns `Ok(None)` when the decision is not one of those shapes,
/// has no goal, or the goal is not parked.
///
/// Call site: the catch-all arm of L1's `execute_effect`
/// (crates/goose-server/src/routes/decisions.rs) — coordinator inserts the
/// one-line call; this module never edits L1's handlers.
pub async fn resume_answered_decision(
    pool: &Pool<Sqlite>,
    decision: &Decision,
    proof: DecisionProof,
) -> Result<Option<String>, GuardError> {
    let resumable_answer = matches!(
        (decision.kind.as_str(), decision.answer.as_deref()),
        ("choice", Some("choice")) | ("unblock", Some("input"))
    );
    let approved_capability = decision.kind == "risk_gate"
        && decision.answer.as_deref() == Some("approve")
        && decision
            .payload
            .get("action_class")
            .and_then(|value| value.as_str())
            == Some(super::sink::CAPABILITY_ACTION_CLASS);
    if !resumable_answer && !approved_capability {
        return Ok(None);
    }
    let goal_id = match decision.goal_id.as_deref() {
        Some(g) => g,
        None => return Ok(None),
    };

    let card = crate::cards::get_card(pool, goal_id)
        .await
        .map_err(GuardError::Db)?
        .ok_or_else(|| GuardError::NotFound(format!("goal '{}' not found", goal_id)))?;

    let parked = card
        .metadata_json
        .get("needs_human_attention")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if !parked {
        return Ok(None);
    }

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

    let actor = proof.acted_by().to_string();
    // D7: an answered wall-clock (or token-budget) park restarts that budget
    // too, or the next dispatch re-parks it on the same spent budget.
    crate::decisions_effects::unpark_budget_resets(
        pool,
        decision,
        &card.metadata_json,
        &actor,
        &mut patch,
    )
    .await?;
    // QA 2026-09-26: a human's `input` answer to an `unblock` clears the
    // zero-progress circuit breaker's streak and spent escalation too, or the
    // next dispatch parks the goal again before any worker runs. Unblocks
    // only: an answered `choice` or capability gate is not a human saying
    // "try this goal again".
    if decision.kind == "unblock" {
        goal_transition::clear_zero_progress_on_human_unblock(&mut patch, &actor);
    }
    goal_transition::advance_goal_checked(
        pool,
        goal_id,
        GoalAction::Ready,
        &actor,
        Some(proof),
        TransitionEffects {
            metadata_patch: patch,
            ..Default::default()
        },
    )
    .await?;

    // D10: "re-dispatch eligible" used to mean nothing — no trigger in the
    // tree picked a Ready goal up except the manual `resume_roadmap` tool, so
    // an unparked goal waited indefinitely. Nudge the dispatcher now. The
    // nudge is best-effort and cannot fail the resume, which has already
    // committed, and it changes no eligibility rule: the pause tag, the Ready
    // column gate, the budget check and the atomic claim all still decide.
    let dispatched = crate::agents::platform_extensions::orchestrator::nudge_dispatch_ready_goals(
        pool,
        &card.project_id,
        "decision unpark",
    )
    .await;

    Ok(Some(format!(
        "goal resumed: unparked to Ready after answered {} decision ({})",
        decision.kind,
        if dispatched > 0 {
            "dispatched"
        } else {
            "re-dispatch eligible"
        }
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::projects::PERSONAL_PROJECT_ID;

    async fn test_pool() -> Pool<Sqlite> {
        use crate::session::spectral_schema::init_spectral_db;
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .connect("sqlite::memory:")
            .await
            .unwrap();
        init_spectral_db(&pool).await.unwrap();
        pool
    }

    async fn goal_in_state(
        pool: &Pool<Sqlite>,
        state: &str,
        metadata: serde_json::Value,
    ) -> crate::cards::Card {
        crate::cards::seed_goal_columns(pool, PERSONAL_PROJECT_ID)
            .await
            .unwrap();
        let col = crate::cards::get_goal_column(pool, PERSONAL_PROJECT_ID, state)
            .await
            .unwrap()
            .unwrap();
        crate::cards::create_card(
            pool,
            crate::cards::CreateCard {
                project_id: PERSONAL_PROJECT_ID.to_string(),
                title: format!("Policy test goal in {}", state),
                description: None,
                card_type: Some("goal".to_string()),
                column_id: Some(col.id.clone()),
                created_by: None,
                metadata_json: Some(metadata),
            },
        )
        .await
        .unwrap()
    }

    async fn state_of(pool: &Pool<Sqlite>, card_id: &str) -> String {
        let card = crate::cards::get_card(pool, card_id)
            .await
            .unwrap()
            .unwrap();
        let col = crate::cards::get_column(pool, &card.column_id)
            .await
            .unwrap()
            .unwrap();
        col.state_binding.unwrap_or_default()
    }

    /// Required Part B test: a Tier-2 decision approved via Henry's flow is
    /// rejected END-TO-END — Forbidden from L1's answer path, decision stays
    /// open, goal does not move.
    #[tokio::test]
    async fn tier2_via_henry_flow_is_rejected_end_to_end() {
        let pool = test_pool().await;
        let goal = goal_in_state(&pool, "review", serde_json::json!({})).await;

        let d = decisions::create_decision(
            &pool,
            decisions::NewDecision {
                kind: "risk_gate".to_string(),
                goal_id: Some(goal.id.clone()),
                project_id: Some(PERSONAL_PROJECT_ID.to_string()),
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

        let err = henry_approve_on_verifier_pass(&pool, &d.id, "verifier passed")
            .await
            .unwrap_err();
        assert!(
            matches!(err, AnswerError::Forbidden(_)),
            "Tier-2 via henry-policy must be Forbidden: {:?}",
            err
        );

        // Decision untouched, goal unmoved — the rejection happened before
        // any state change.
        let d = decisions::get_decision(&pool, &d.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(d.status, "open");
        assert!(d.acted_by.is_none());
        assert_eq!(state_of(&pool, &goal.id).await, "review");
    }

    #[tokio::test]
    async fn tier1_verifier_pass_approves_and_completes_goal() {
        let pool = test_pool().await;
        let goal = goal_in_state(&pool, "review", serde_json::json!({})).await;

        let d = decisions::create_decision(
            &pool,
            decisions::NewDecision {
                kind: "approve_review".to_string(),
                goal_id: Some(goal.id.clone()),
                project_id: Some(PERSONAL_PROJECT_ID.to_string()),
                headline: Some("Approve the finished work on the test goal".to_string()),
                detail: Some("verifier evidence".to_string()),
                payload: serde_json::json!({}),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(d.tier, 1);

        let approval =
            henry_approve_on_verifier_pass(&pool, &d.id, "verifier passed: all checks green")
                .await
                .unwrap();
        assert_eq!(approval.decision.status, "answered");
        assert_eq!(
            approval.decision.acted_by.as_deref(),
            Some(decisions::ACTOR_HENRY)
        );
        assert_eq!(
            approval.decision.answer_note.as_deref(),
            Some("verifier passed: all checks green"),
            "rationale is recorded with the answer"
        );
        assert!(approval.effect_error.is_none());
        assert!(approval.effect.is_some());
        assert_eq!(state_of(&pool, &goal.id).await, "complete");
    }

    #[serial_test::serial]
    #[tokio::test]
    async fn henry_registered_program_uses_exact_a_to_b_handoff() {
        use crate::agents::platform_extensions::{execution_receipt, orchestrator};
        use permagent_eval::{
            ApprovalPolicy, DeliveryMode, ProgramDag, ProgramNode, ProgramNodeStatus,
        };

        orchestrator::test_dispatch_recorder::install();
        let pool = test_pool().await;
        let mut evidence = serde_json::to_value(
            crate::agents::platform_extensions::goal_engine::GoalEvidence::default(),
        )
        .unwrap();
        evidence["verdict"] = serde_json::json!({
            "status": "pass",
            "finished_at": "henry-policy-verification"
        });
        let a = goal_in_state(
            &pool,
            "review",
            serde_json::json!({
                "depends_on": [],
                "dispatch_evidence": evidence
            }),
        )
        .await;
        let b = goal_in_state(
            &pool,
            "triage",
            serde_json::json!({"depends_on": [a.id.clone()]}),
        )
        .await;
        // Outside the approved manifest: a broad dependent promoter would
        // see this card, but the registered seam must leave it untouched.
        let c = goal_in_state(
            &pool,
            "triage",
            serde_json::json!({"depends_on": [a.id.clone()]}),
        )
        .await;
        let program = ProgramDag {
            schema: 1,
            program_id: "henry-policy-a-to-b".to_string(),
            objective: "prove registered Henry routing".to_string(),
            terminal_node: "b".to_string(),
            nodes: vec![
                ProgramNode {
                    id: "a".to_string(),
                    child_dag: "a.md".to_string(),
                    status: ProgramNodeStatus::Active,
                    depends_on: Vec::new(),
                    next_on_pass: vec!["b".to_string()],
                    entry_gate: vec!["input".to_string()],
                    exit_gate: vec!["a verified".to_string()],
                    worker_policy: "cheap".to_string(),
                    approval: ApprovalPolicy::None,
                    delivery: DeliveryMode::NoWrite,
                    blocked_reason: None,
                },
                ProgramNode {
                    id: "b".to_string(),
                    child_dag: "b.md".to_string(),
                    status: ProgramNodeStatus::Planned,
                    depends_on: vec!["a".to_string()],
                    next_on_pass: Vec::new(),
                    entry_gate: vec!["a passed".to_string()],
                    exit_gate: vec!["b verified".to_string()],
                    worker_policy: "cheap".to_string(),
                    approval: ApprovalPolicy::None,
                    delivery: DeliveryMode::NoWrite,
                    blocked_reason: None,
                },
            ],
        };
        let manifest = serde_yaml::to_string(&program).unwrap();
        let manifest_hash =
            crate::agents::platform_extensions::program_bridge::manifest_identity_hash(&program)
                .unwrap();
        for (card, node_id) in [(&a, "a"), (&b, "b")] {
            let current = crate::cards::get_card(&pool, &card.id)
                .await
                .unwrap()
                .unwrap();
            let mut metadata = current.metadata_json.as_object().cloned().unwrap();
            metadata.insert(
                "council_plan_id".to_string(),
                serde_json::json!("henry-policy-plan"),
            );
            metadata.insert("council_node_id".to_string(), serde_json::json!(node_id));
            sqlx::query("UPDATE cards SET metadata_json = ? WHERE id = ?")
                .bind(serde_json::to_string(&metadata).unwrap())
                .bind(&card.id)
                .execute(&pool)
                .await
                .unwrap();
        }
        let council = decisions::create_decision(
            &pool,
            decisions::NewDecision {
                kind: "council_action".to_string(),
                project_id: Some(PERSONAL_PROJECT_ID.to_string()),
                headline: Some("Approve Henry routing fixture".to_string()),
                detail: Some("exact A to B program".to_string()),
                payload: serde_json::json!({
                    "session_id": "henry-policy-fixture",
                    "title": "Approve Henry routing fixture",
                    "plan": {
                        "proposal_id": "henry-policy-plan",
                        "program_manifest_sha256": manifest_hash,
                        "program_manifest": manifest.clone(),
                        "project": {
                            "project_id": PERSONAL_PROJECT_ID,
                            "project_name": "Personal",
                            "summary": "Henry routing fixture"
                        },
                        "budget_limit": 2,
                        "nodes": [
                            {
                                "id": "a",
                                "title": "Run A",
                                "description": "Complete A",
                                "acceptance_criteria": ["a complete"],
                                "estimated_budget": 1,
                                "risk": "low",
                                "verification": {"command": "true", "required": true}
                            },
                            {
                                "id": "b",
                                "title": "Run B",
                                "description": "Complete B",
                                "acceptance_criteria": ["b complete"],
                                "dependencies": ["a"],
                                "estimated_budget": 1,
                                "risk": "low",
                                "verification": {"command": "true", "required": true}
                            }
                        ]
                    }
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        decisions::answer_decision(
            &pool,
            &council.id,
            &DecisionAnswer {
                answer: "approve".to_string(),
                ..Default::default()
            },
            decisions::ACTOR_JESSE,
        )
        .await
        .unwrap();
        crate::agents::platform_extensions::program_bridge::register_program(
            &pool,
            crate::agents::platform_extensions::program_bridge::ProgramRegistrationRequest {
                manifest: manifest.clone(),
                node_to_goal: std::collections::BTreeMap::from([
                    ("a".to_string(), a.id.clone()),
                    ("b".to_string(), b.id.clone()),
                ]),
            },
        )
        .await
        .unwrap();

        let mut receipt = execution_receipt::ExecutionReceipt::new(
            "fixture-worker",
            format!("session-{}", a.id),
            serde_json::json!({}),
            "henry-policy-test",
            "2026-09-06T00:00:00Z",
            1,
        );
        receipt.finalize(
            execution_receipt::ReceiptState::Completed,
            "2026-09-06T00:01:00Z",
        );
        let current = crate::cards::get_card(&pool, &a.id).await.unwrap().unwrap();
        let mut metadata = current.metadata_json.as_object().cloned().unwrap();
        metadata.insert(
            "execution_receipt".to_string(),
            serde_json::to_value(receipt).unwrap(),
        );
        metadata.insert(
            "program_receipts".to_string(),
            serde_json::json!([{
                "gate": "a verified",
                "passed": true,
                "verification_id": "henry-policy-verification"
            }]),
        );
        sqlx::query("UPDATE cards SET metadata_json = ? WHERE id = ?")
            .bind(serde_json::to_string(&metadata).unwrap())
            .bind(&a.id)
            .execute(&pool)
            .await
            .unwrap();

        let approval = decisions::create_decision(
            &pool,
            decisions::NewDecision {
                kind: "approve_review".to_string(),
                goal_id: Some(a.id.clone()),
                project_id: Some(PERSONAL_PROJECT_ID.to_string()),
                headline: Some("Approve A".to_string()),
                detail: Some("typed verifier pass".to_string()),
                payload: serde_json::json!({}),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let result = henry_approve_on_verifier_pass(&pool, &approval.id, "verified")
            .await
            .unwrap();
        assert!(
            result.effect_error.is_none(),
            "registered handoff failed: {:?}",
            result.effect_error
        );
        assert_eq!(state_of(&pool, &a.id).await, "complete");
        assert!(orchestrator::test_dispatch_recorder::saw(&b.id));
        assert_eq!(state_of(&pool, &c.id).await, "triage");
        assert!(!orchestrator::test_dispatch_recorder::saw(&c.id));
    }

    #[serial_test::serial]
    #[tokio::test]
    async fn henry_malformed_program_metadata_fails_closed_before_promotion() {
        use crate::agents::platform_extensions::orchestrator;

        orchestrator::test_dispatch_recorder::install();
        let malformed_programs = [
            ("null", serde_json::Value::Null),
            ("object-without-manifest", serde_json::json!({})),
            ("blank-manifest", serde_json::json!({"manifest": "   "})),
            ("non-string-manifest", serde_json::json!({"manifest": 42})),
        ];

        for (label, program) in malformed_programs {
            let pool = test_pool().await;
            let goal =
                goal_in_state(&pool, "review", serde_json::json!({"program": program})).await;
            let dependent = goal_in_state(
                &pool,
                "triage",
                serde_json::json!({"depends_on": [goal.id.clone()]}),
            )
            .await;
            let decision = decisions::create_decision(
                &pool,
                decisions::NewDecision {
                    kind: "approve_review".to_string(),
                    goal_id: Some(goal.id.clone()),
                    project_id: Some(PERSONAL_PROJECT_ID.to_string()),
                    headline: Some(format!("Reject malformed program {label}")),
                    detail: Some("the registered program mapping is invalid".to_string()),
                    payload: serde_json::json!({}),
                    ..Default::default()
                },
            )
            .await
            .unwrap();

            let result = henry_approve_on_verifier_pass(&pool, &decision.id, "verified")
                .await
                .unwrap();
            assert!(
                result.effect_error.is_some(),
                "malformed program {label} must be visibly blocked"
            );
            assert_eq!(state_of(&pool, &goal.id).await, "review");
            assert_eq!(state_of(&pool, &dependent.id).await, "triage");
            assert!(!orchestrator::test_dispatch_recorder::saw(&dependent.id));
        }
    }

    #[tokio::test]
    async fn answered_choice_resumes_parked_goal() {
        let pool = test_pool().await;
        // Parked goal: triage + needs_human_attention + exhausted attempts.
        let goal = goal_in_state(
            &pool,
            "triage",
            serde_json::json!({
                "needs_human_attention": true,
                "attempt_count": 3,
                "last_error": "blocked on a choice",
            }),
        )
        .await;

        let d = decisions::create_decision(
            &pool,
            decisions::NewDecision {
                kind: "choice".to_string(),
                goal_id: Some(goal.id.clone()),
                project_id: Some(PERSONAL_PROJECT_ID.to_string()),
                headline: Some("Choose which storage backend to build on".to_string()),
                detail: Some("two viable backends".to_string()),
                payload: serde_json::json!({
                    "question": "Which backend?",
                    "options": [
                        {"id": "sqlite", "label": "SQLite"},
                        {"id": "postgres", "label": "Postgres"}
                    ]
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        let (answered, proof) = decisions::answer_decision(
            &pool,
            &d.id,
            &DecisionAnswer {
                answer: "choice".to_string(),
                choice_id: Some("postgres".to_string()),
                note: Some("scale matters here".to_string()),
                ..Default::default()
            },
            decisions::ACTOR_JESSE,
        )
        .await
        .unwrap();

        let effect = resume_answered_decision(&pool, &answered, proof)
            .await
            .unwrap();
        assert!(effect.is_some(), "parked goal must resume");
        assert_eq!(state_of(&pool, &goal.id).await, "ready");

        let card = crate::cards::get_card(&pool, &goal.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            card.metadata_json.get("needs_human_attention"),
            Some(&serde_json::Value::Bool(false))
        );
        // Attempt cap extended so dispatch doesn't immediately re-exhaust.
        assert_eq!(
            card.metadata_json
                .get("budget")
                .and_then(|b| b.get("attempt_cap"))
                .and_then(|v| v.as_u64()),
            Some(3 + goal_transition::DEFAULT_ATTEMPT_CAP)
        );
    }

    /// A parked goal carrying the zero-progress circuit breaker's full state:
    /// two empty attempts in a row and its one escalation already spent.
    async fn goal_parked_by_the_zero_progress_breaker(pool: &Pool<Sqlite>) -> crate::cards::Card {
        goal_in_state(
            pool,
            "failed",
            serde_json::json!({
                "needs_human_attention": true,
                "attempt_count": 3,
                (goal_transition::ZERO_PROGRESS_STREAK_METADATA_KEY): 2,
                "zero_progress": true,
                (goal_transition::ZERO_PROGRESS_ESCALATION_USED_METADATA_KEY): true,
            }),
        )
        .await
    }

    /// QA 2026-09-26: answering the breaker's `unblock` with guidance used to
    /// unpark the goal with its streak and spent escalation intact, so the
    /// next dispatch read them and parked it again before any worker ran — the
    /// answer could never get the goal going. A human's `input` answer now
    /// clears both, and the breaker lets the next dispatch through.
    #[tokio::test]
    async fn human_input_on_an_unblock_clears_the_zero_progress_breaker() {
        use crate::agents::platform_extensions::orchestrator::{
            zero_progress_breaker_verdict, ZeroProgressBreaker,
        };
        let pool = test_pool().await;
        let goal = goal_parked_by_the_zero_progress_breaker(&pool).await;
        let d = decisions::create_decision(
            &pool,
            decisions::NewDecision {
                kind: "unblock".to_string(),
                goal_id: Some(goal.id.clone()),
                project_id: Some(PERSONAL_PROJECT_ID.to_string()),
                headline: Some(
                    "Goal keeps making no progress and needs your direction".to_string(),
                ),
                detail: Some("zero-progress circuit breaker".to_string()),
                payload: serde_json::json!({"reason": "stuck", "cause": "no_progress"}),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(
            d.kind, "unblock",
            "a well-formed unblock, not a malformed row"
        );

        let (answered, proof) = decisions::answer_decision(
            &pool,
            &d.id,
            &DecisionAnswer {
                answer: "input".to_string(),
                input_text: Some("split it into smaller steps".to_string()),
                ..Default::default()
            },
            decisions::ACTOR_JESSE,
        )
        .await
        .unwrap();
        let effect = resume_answered_decision(&pool, &answered, proof)
            .await
            .unwrap();
        assert!(effect.is_some(), "the parked goal must resume");
        assert_eq!(state_of(&pool, &goal.id).await, "ready");

        let card = crate::cards::get_card(&pool, &goal.id)
            .await
            .unwrap()
            .unwrap();
        for key in [
            goal_transition::ZERO_PROGRESS_STREAK_METADATA_KEY,
            "zero_progress",
            goal_transition::ZERO_PROGRESS_ESCALATION_USED_METADATA_KEY,
        ] {
            assert!(
                card.metadata_json.get(key).is_none(),
                "{key} must be cleared by the answer: {:?}",
                card.metadata_json
            );
        }
        let streak = card
            .metadata_json
            .get(goal_transition::ZERO_PROGRESS_STREAK_METADATA_KEY)
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let escalation_used = card
            .metadata_json
            .get(goal_transition::ZERO_PROGRESS_ESCALATION_USED_METADATA_KEY)
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        assert_eq!(
            zero_progress_breaker_verdict(streak, None, escalation_used, false),
            ZeroProgressBreaker::Proceed,
            "the next dispatch must run a worker, even an external one"
        );
    }

    /// QA 2026-09-26: only an `unblock` answer is a human saying "try this goal
    /// again" — an answered `choice` resumes the goal with the breaker's state
    /// untouched.
    #[tokio::test]
    async fn an_answered_choice_leaves_the_zero_progress_breaker_alone() {
        let pool = test_pool().await;
        let goal = goal_parked_by_the_zero_progress_breaker(&pool).await;
        let d = decisions::create_decision(
            &pool,
            decisions::NewDecision {
                kind: "choice".to_string(),
                goal_id: Some(goal.id.clone()),
                project_id: Some(PERSONAL_PROJECT_ID.to_string()),
                headline: Some("Choose which storage backend to build on".to_string()),
                detail: Some("two viable backends".to_string()),
                payload: serde_json::json!({
                    "question": "Which backend?",
                    "options": [
                        {"id": "sqlite", "label": "SQLite"},
                        {"id": "postgres", "label": "Postgres"}
                    ]
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let (answered, proof) = decisions::answer_decision(
            &pool,
            &d.id,
            &DecisionAnswer {
                answer: "choice".to_string(),
                choice_id: Some("postgres".to_string()),
                ..Default::default()
            },
            decisions::ACTOR_JESSE,
        )
        .await
        .unwrap();
        resume_answered_decision(&pool, &answered, proof)
            .await
            .unwrap();

        let card = crate::cards::get_card(&pool, &goal.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            card.metadata_json
                .get(goal_transition::ZERO_PROGRESS_STREAK_METADATA_KEY)
                .and_then(|v| v.as_u64()),
            Some(2)
        );
        assert_eq!(
            card.metadata_json
                .get(goal_transition::ZERO_PROGRESS_ESCALATION_USED_METADATA_KEY)
                .and_then(|v| v.as_bool()),
            Some(true)
        );
    }

    /// D10, unpark path: "re-dispatch eligible" used to mean nothing — the
    /// unparked goal sat in Ready with no worker until a human resumed the
    /// roadmap by hand. The resume now asks the dispatcher to start it.
    // I1 (harness loop, 2026-09-10, gate fix): GOAL_DISPATCH_HOOK is a
    // process-global OnceLock every test_dispatch_recorder::install() call
    // races to set — serialized against every other test that touches it.
    #[serial_test::serial]
    #[tokio::test]
    async fn resuming_a_parked_goal_dispatches_it() {
        use crate::agents::platform_extensions::orchestrator::test_dispatch_recorder;
        test_dispatch_recorder::install();

        let pool = test_pool().await;
        let goal = goal_in_state(
            &pool,
            "triage",
            serde_json::json!({
                "needs_human_attention": true,
                "attempt_count": 3,
                "last_error": "blocked on a choice",
            }),
        )
        .await;

        let d = decisions::create_decision(
            &pool,
            decisions::NewDecision {
                kind: "unblock".to_string(),
                goal_id: Some(goal.id.clone()),
                project_id: Some(PERSONAL_PROJECT_ID.to_string()),
                headline: Some("The goal is blocked and needs your direction".to_string()),
                detail: Some("out of budget".to_string()),
                payload: serde_json::json!({"reason": "attempt_cap", "spent": 3, "cap": 3}),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        let (answered, proof) = decisions::answer_decision(
            &pool,
            &d.id,
            &DecisionAnswer {
                answer: "input".to_string(),
                input_text: Some("use the cached index".to_string()),
                ..Default::default()
            },
            decisions::ACTOR_JESSE,
        )
        .await
        .unwrap();

        resume_answered_decision(&pool, &answered, proof)
            .await
            .unwrap()
            .expect("parked goal must resume");

        assert_eq!(state_of(&pool, &goal.id).await, "ready");
        assert!(
            test_dispatch_recorder::saw(&goal.id),
            "an unparked goal must be handed to the dispatcher, not left \
             'eligible' with nothing that ever dispatches it"
        );
    }

    #[tokio::test]
    async fn approved_capability_risk_gate_resumes_parked_goal() {
        let pool = test_pool().await;
        let goal = goal_in_state(
            &pool,
            "triage",
            serde_json::json!({
                "needs_human_attention": true,
                "attempt_count": 2,
            }),
        )
        .await;

        let d = decisions::create_decision(
            &pool,
            decisions::NewDecision {
                kind: "risk_gate".to_string(),
                goal_id: Some(goal.id.clone()),
                project_id: Some(PERSONAL_PROJECT_ID.to_string()),
                headline: Some("Allow workers to send outbound email".to_string()),
                detail: Some("Notification work needs the email capability".to_string()),
                payload: serde_json::json!({
                    "action_class": super::super::sink::CAPABILITY_ACTION_CLASS,
                    "description": "send outbound email",
                    "requested_by": "codex"
                }),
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

        let effect = resume_answered_decision(&pool, &answered, proof)
            .await
            .unwrap();
        assert!(effect.is_some(), "approved capability gate must resume");
        assert_eq!(state_of(&pool, &goal.id).await, "ready");
    }

    #[tokio::test]
    async fn approved_non_capability_risk_gate_does_not_resume_parked_goal() {
        let pool = test_pool().await;
        let goal = goal_in_state(
            &pool,
            "triage",
            serde_json::json!({"needs_human_attention": true}),
        )
        .await;

        let d = decisions::create_decision(
            &pool,
            decisions::NewDecision {
                kind: "risk_gate".to_string(),
                goal_id: Some(goal.id.clone()),
                project_id: Some(PERSONAL_PROJECT_ID.to_string()),
                headline: Some("Permission to delete saved work".to_string()),
                detail: Some("Delete a goal card and its saved data".to_string()),
                payload: serde_json::json!({
                    "action_class": "user_data_deletion",
                    "description": "delete goal",
                    "requested_by": "test"
                }),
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

        let effect = resume_answered_decision(&pool, &answered, proof)
            .await
            .unwrap();
        assert!(effect.is_none(), "non-capability gate must not resume");
        assert_eq!(state_of(&pool, &goal.id).await, "triage");
    }

    #[tokio::test]
    async fn resume_skips_unparked_goals_and_non_resumable_answers() {
        let pool = test_pool().await;

        // Choice answered for a goal that is NOT parked → no-op.
        let goal = goal_in_state(&pool, "in_progress", serde_json::json!({})).await;
        let d = decisions::create_decision(
            &pool,
            decisions::NewDecision {
                kind: "choice".to_string(),
                goal_id: Some(goal.id.clone()),
                project_id: Some(PERSONAL_PROJECT_ID.to_string()),
                headline: Some("Choose a direction for the running goal".to_string()),
                detail: Some("context".to_string()),
                payload: serde_json::json!({
                    "question": "Which?",
                    "options": [
                        {"id": "a", "label": "A"},
                        {"id": "b", "label": "B"}
                    ]
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let (answered, proof) = decisions::answer_decision(
            &pool,
            &d.id,
            &DecisionAnswer {
                answer: "choice".to_string(),
                choice_id: Some("a".to_string()),
                ..Default::default()
            },
            decisions::ACTOR_JESSE,
        )
        .await
        .unwrap();
        let effect = resume_answered_decision(&pool, &answered, proof)
            .await
            .unwrap();
        assert!(effect.is_none(), "unparked goals are not touched");
        assert_eq!(state_of(&pool, &goal.id).await, "in_progress");

        // Rejected unblock → stays parked (rejection is not a resume).
        let parked = goal_in_state(
            &pool,
            "triage",
            serde_json::json!({"needs_human_attention": true}),
        )
        .await;
        let d = decisions::create_decision(
            &pool,
            decisions::NewDecision {
                kind: "unblock".to_string(),
                goal_id: Some(parked.id.clone()),
                project_id: Some(PERSONAL_PROJECT_ID.to_string()),
                headline: Some("A goal is stuck and needs your direction".to_string()),
                detail: Some("stuck".to_string()),
                payload: serde_json::json!({"reason": "stuck"}),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let (answered, proof) = decisions::answer_decision(
            &pool,
            &d.id,
            &DecisionAnswer {
                answer: "reject".to_string(),
                ..Default::default()
            },
            decisions::ACTOR_JESSE,
        )
        .await
        .unwrap();
        let effect = resume_answered_decision(&pool, &answered, proof)
            .await
            .unwrap();
        assert!(effect.is_none());
        assert_eq!(state_of(&pool, &parked.id).await, "triage");
    }
}
