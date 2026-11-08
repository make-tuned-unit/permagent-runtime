//! Deterministic single-owner headless pipeline. The ordinary engine still owns
//! worker execution, checkpointing, process cleanup, budgets and landing.

use super::*;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PipelineMode {
    #[default]
    Default,
    SingleOwner,
}

impl PipelineMode {
    pub fn from_text(text: Option<&str>) -> Self {
        match text {
            Some("single_owner") => Self::SingleOwner,
            _ => Self::Default,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::SingleOwner => "single_owner",
        }
    }

    /// Lazy branches: the coordinator future is never even constructed in
    /// the experimental arm (including its planning/status/wake turns).
    pub async fn run<T, H, HF, C, CF>(self, host: H, coordinator: C) -> T
    where
        H: FnOnce() -> HF,
        HF: std::future::Future<Output = T>,
        C: FnOnce() -> CF,
        CF: std::future::Future<Output = T>,
    {
        match self {
            Self::SingleOwner => host().await,
            Self::Default => coordinator().await,
        }
    }
}

pub(super) const FAILURE_KEY: &str = "single_owner_execution_failure";

// Separate from the budget's attempt_count, which existing zero-progress
// accounting may forgive. Forgiveness must never mint another editing attempt.
pub(super) fn attempts(meta: &serde_json::Value) -> u64 {
    meta.get("single_owner_attempts")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or_else(|| current_attempt_count(meta))
}

#[cfg(test)]
thread_local! {
    static MODE: std::cell::Cell<Option<PipelineMode>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(super) fn test_mode() -> Option<PipelineMode> {
    MODE.with(|mode| mode.get())
}

#[cfg(test)]
pub(super) struct ModeGuard(Option<PipelineMode>);

#[cfg(test)]
impl ModeGuard {
    pub(super) fn set(mode: PipelineMode) -> Self {
        Self(MODE.with(|cell| cell.replace(Some(mode))))
    }
}

#[cfg(test)]
impl Drop for ModeGuard {
    fn drop(&mut self) {
        MODE.with(|cell| cell.set(self.0));
    }
}

/// Only execution evidence may request the one additional editing attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Failure {
    NoDiff,
    FailedChecks,
    /// User ruling 2026-10-19: the candidate is `Unverified` with no reviewer score,
    /// or scored below the bar. 2026-10-26 (harness measurement: four of five
    /// wrong fixes the frozen bench accepted were `unverified_reviewed`): this
    /// now earns the same single escalated retry as an execution failure, with
    /// the withheld reason in the brief, instead of parking at once. The
    /// headless dispatch policy and its budget still gate the re-dispatch, so
    /// an interactive session (no policy installed) parks exactly as before.
    UnverifiedNotLandable,
}

impl Failure {
    fn key(self) -> &'static str {
        match self {
            Self::NoDiff => "no_candidate_diff",
            Self::FailedChecks => "failed_execution_checks",
            Self::UnverifiedNotLandable => "unverified_not_landable",
        }
    }
}

pub(super) fn escalation_reason(meta: &serde_json::Value) -> Option<&str> {
    if meta.get("worker_escalated").is_some_and(|v| !v.is_null()) || attempts(meta) != 1 {
        return None;
    }
    match meta
        .pointer("/single_owner_execution_failure/kind")?
        .as_str()?
    {
        "no_candidate_diff" => Some("no_candidate_diff"),
        "failed_execution_checks" => Some("failed_execution_checks"),
        "unverified_not_landable" => Some("unverified_not_landable"),
        _ => None,
    }
}

pub(super) fn brief(card: &cards::Card) -> String {
    let issue =
        goal_task_contract_text(&card.metadata_json).unwrap_or_else(|| card.description.clone());
    match card
        .metadata_json
        .pointer("/single_owner_execution_failure/summary")
        .and_then(serde_json::Value::as_str)
    {
        Some(summary) => format!("{issue}\n\nPrevious attempt execution evidence:\n{summary}"),
        None => issue,
    }
}

pub(super) fn execution_facts(
    acceptance: &super::super::acceptance_landing::CandidateAcceptance,
) -> Vec<String> {
    acceptance
        .facts
        .iter()
        .filter(|(_, status, _)| status == "fail")
        .map(|(check, _, reason)| format!("{check}: {reason}"))
        .collect()
}

/// Create one goal directly from the immutable launch contract; no planner or
/// coordinator model is involved. Dispatch uses the existing host claim.
pub async fn dispatch(
    session_manager: Arc<crate::session::SessionManager>,
    session_id: &str,
    prompt: &str,
) -> Result<(), String> {
    if pipeline_mode() != PipelineMode::SingleOwner {
        return Err("single-owner dispatch requires the single_owner pipeline".into());
    }
    let message = crate::conversation::message::Message::user().with_text(prompt);
    let prior = session_manager
        .get_session(session_id, false)
        .await
        .map_err(|e| e.to_string())?;
    if crate::session::budget_task_id(&prior.extension_data).is_none() {
        session_manager
            .begin_budget_task_with_contract(session_id, &message)
            .await
            .map_err(|e| e.to_string())?;
    }
    session_manager
        .add_message(session_id, &message)
        .await
        .map_err(|e| e.to_string())?;
    let session = session_manager
        .get_session(session_id, true)
        .await
        .map_err(|e| e.to_string())?;
    let contract = roadmap_task_contract(&session, prompt, true)?;
    let issue = contract
        .get("text")
        .and_then(serde_json::Value::as_str)
        .ok_or("original issue text is missing")?;
    let pool = session_manager
        .pool_clone()
        .await
        .map_err(|e| e.to_string())?;
    let (project, _) = resolve_decompose_project(&pool, Some(&session.working_dir), None).await?;
    let policy = current_headless_dispatch_policy(&session_manager)
        .await
        .ok_or("single-owner dispatch requires a headless dispatch policy")?;
    if let Some(root) = project.root_path.as_deref() {
        let _ =
            goal_engine::ensure_headless_git_baseline(std::path::Path::new(root), session_id).await;
    }
    let budget_task_id =
        durable_dispatch_budget_task_id(&session_manager, &serde_json::json!({}), Some(session_id))
            .await?;
    let card = cards::create_card(
        &pool,
        cards::CreateCard {
            project_id: project.id,
            title: "Resolve the original issue".into(),
            description: Some(issue.to_string()),
            card_type: Some("goal".into()),
            column_id: None,
            created_by: Some("henry".into()),
            metadata_json: Some(serde_json::json!({
                "pipeline_mode": "single_owner",
                "original_task_contract": contract,
                "created_by_session_id": session_id,
                "budget_task_id": budget_task_id,
                "attempt_count": 0,
                "depends_on": [],
                "expects_change": true,
            })),
        },
    )
    .await?;
    goal_transition::advance_goal_checked(
        &pool,
        &card.id,
        GoalAction::Ready,
        decisions::ACTOR_SYSTEM,
        None,
        TransitionEffects::default(),
    )
    .await
    .map_err(String::from)?;
    let context = PlatformExtensionContext {
        extension_manager: None,
        session: Some(Arc::new(session)),
        session_manager,
    };
    dispatch_goal_fn(&context, &ProbeCache::new(), &card.id, None, Some(&policy)).await?;
    Ok(())
}

pub(super) async fn fail_attempt(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card: &cards::Card,
    failure: Failure,
    facts: &[String],
) -> Result<(), String> {
    let configured = crate::cost_router::worker_escalation::escalation_worker().is_some();
    let room = acceptance_wiring::redispatch_room(pool, card).await.is_ok();
    settle_failure(pool, card, failure, facts, configured, room).await
}

/// Explicit inputs keep the production transition testable without provider
/// configuration or paid model calls.
pub(super) async fn settle_failure(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card: &cards::Card,
    failure: Failure,
    facts: &[String],
    configured: bool,
    room: bool,
) -> Result<(), String> {
    // These are filter facts, never reviewer findings or a worker's prose.
    if facts.is_empty() {
        return Err(
            "single_owner: no execution failure was recorded; escalation is not justified".into(),
        );
    }
    let summary: String = facts.join("\n").chars().take(2400).collect();
    let evidence = serde_json::json!({"kind": failure.key(), "summary": summary});
    let mut meta = card.metadata_json.clone();
    meta[FAILURE_KEY] = evidence.clone();
    let available = escalation_reason(&meta).is_some() && configured && room;
    // G1: the single-owner pipeline's escalation decision, with the execution
    // evidence that justified it (`no_candidate_diff` / `failed_execution_checks`).
    super::super::step_journal::record(
        super::super::step_journal::StepRecord::new(
            super::super::step_journal::StepType::Escalate,
            if available {
                super::super::step_journal::StepOutcome::Triggered
            } else {
                super::super::step_journal::StepOutcome::NotTriggered
            },
        )
        .with_goal(&card.id)
        .with_role("single_owner")
        .with_detail(failure.key()),
    );
    if available {
        let column = cards::get_column(pool, &card.column_id).await?;
        if column.as_ref().and_then(|c| c.state_binding.as_deref()) == Some("review") {
            return goal_transition::return_to_ready(
                pool,
                &card.id,
                decisions::ACTOR_HEADLESS_POLICY,
                &summary,
                None,
                serde_json::Map::from_iter([(FAILURE_KEY.to_string(), evidence)]),
            )
            .await
            .map_err(String::from);
        }
        goal_transition::requeue_goal_with_meta(
            pool,
            &card.id,
            decisions::ACTOR_SYSTEM,
            current_attempt_count(&meta),
            &summary,
            &[(FAILURE_KEY, evidence)],
            false,
        )
        .await
        .map_err(String::from)
    } else {
        cards::merge_card_metadata(
            pool,
            &card.id,
            serde_json::json!({FAILURE_KEY: evidence}),
            false,
        )
        .await?;
        goal_transition::park_goal(
            pool,
            &card.id,
            decisions::ACTOR_SYSTEM,
            &format!(
                "single_owner: no escalation remains or its budget/worker is unavailable; {summary}"
            ),
        )
        .await
        .map_err(String::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_requires_the_exact_opt_in() {
        assert_eq!(
            PipelineMode::from_text(Some("single_owner")),
            PipelineMode::SingleOwner
        );
        for text in [
            None,
            Some(""),
            Some("default"),
            Some("SINGLE_OWNER"),
            Some(" single_owner "),
        ] {
            assert_eq!(PipelineMode::from_text(text), PipelineMode::Default);
        }
    }

    #[tokio::test]
    async fn single_owner_never_invokes_coordinator() {
        let result = PipelineMode::SingleOwner
            .run(
                || async { 1 },
                || async {
                    panic!("coordinator LLM invoked");
                },
            )
            .await;
        assert_eq!(result, 1);
        assert_eq!(
            PipelineMode::Default
                .run(|| async { panic!("host invoked") }, || async { 2 })
                .await,
            2
        );
    }

    #[test]
    fn escalation_only_once_for_execution_failure() {
        for kind in [
            "no_candidate_diff",
            "failed_execution_checks",
            "unverified_not_landable",
        ] {
            let mut meta = serde_json::json!({"attempt_count": 1,
                FAILURE_KEY: {"kind": kind}});
            assert_eq!(escalation_reason(&meta), Some(kind));
            meta["worker_escalated"] = serde_json::json!({"session": "second"});
            assert_eq!(escalation_reason(&meta), None);
            meta["worker_escalated"] = serde_json::Value::Null;
            meta["attempt_count"] = serde_json::json!(2);
            assert_eq!(escalation_reason(&meta), None);
        }
        for kind in [
            "pass",
            "unverified",
            "low_score",
            "review_requested_changes",
        ] {
            assert_eq!(
                escalation_reason(&serde_json::json!({"attempt_count": 1,
                FAILURE_KEY: {"kind": kind}})),
                None
            );
        }
        assert_eq!(
            escalation_reason(&serde_json::json!({"attempt_count": 1})),
            None
        );
        assert_eq!(
            escalation_reason(&serde_json::json!({"attempt_count": 0,
            "single_owner_attempts": 1, FAILURE_KEY: {"kind": "no_candidate_diff"}})),
            Some("no_candidate_diff"),
            "a refunded budget count does not erase the first worker"
        );
        assert_eq!(
            escalation_reason(&serde_json::json!({"attempt_count": 1,
            "single_owner_attempts": 2, FAILURE_KEY: {"kind": "no_candidate_diff"}})),
            None
        );
    }
}
