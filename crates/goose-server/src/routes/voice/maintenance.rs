//! Only a reviewed phone decision can ask the *existing* chat's orchestrator
//! to attempt these new, locally bound dependency updates. A queue entry is
//! useful on its own. Missing proof never selects a substitute session or CLI.
use super::briefs::{self, FixTracker};
use crate::{
    guard_passive_source,
    routes::{private_media, voice_home},
    state::AppState,
};
use permagent::{
    agents::{ExtensionConfig, ToolCallContext},
    cards,
    config::{
        agent_identity::{self, WorkerEngineKind, WorkerPersona},
        GooseMode,
    },
    cost_router::{
        self,
        budget::{self, BudgetConfig},
    },
    events::voice_origin,
    goal_attempts, owner_handoff,
    projects::{self, Project},
    security_autopatch::{self as policy, FindingInput, Settings},
    session::session_manager::Session,
};
use sqlx::SqlitePool;
use std::time::Instant;
use tokio::sync::Mutex;

const WORKER: &str = "permagent";
const TOOL: &str = "orchestrator__goal_advance";
static DISPATCH: Mutex<()> = Mutex::const_new(());

#[derive(PartialEq)]
pub(super) struct Plan {
    chat: String,
    phone: String,
    settings: Settings,
    worker: serde_json::Value,
    budget: BudgetConfig,
}

fn native_worker(worker: &WorkerPersona) -> bool {
    worker.engine == WorkerEngineKind::InternalSubagent
        && worker.tool_kinds.iter().any(|k| k == "code_edit")
}

fn funded(budget: &BudgetConfig) -> bool {
    [budget.task, budget.session].into_iter().all(|b| {
        let b = b.sanitized();
        b.soft.is_finite()
            && b.gate.is_finite()
            && b.hard.is_finite()
            && owner_handoff::send_precheck(None, b.gate).is_none()
    })
}

async fn selected(state: &AppState, chat: &str, phone: &str) -> Option<Session> {
    if !briefs::still_paired(state, phone)
        || private_media::is_private(state, chat).await.unwrap_or(true)
    {
        return None;
    }
    let session = voice_home::selected_chat(state.session_manager(), chat).await?;
    (session.goose_mode != GooseMode::Chat
        && owner_handoff::session_turn_refusal(&session.extension_data).is_none())
    .then_some(session)
}

pub(super) async fn plan(
    state: &AppState,
    project: &Project,
    request: Option<&FixTracker>,
) -> Option<Plan> {
    let tracker = request?;
    let chat = tracker.chat.as_deref()?;
    let phone = tracker.device.as_deref()?;
    selected(state, chat, phone).await?;
    Plan::current(project, chat, phone)
}

fn native_orchestrator(extensions: &[ExtensionConfig]) -> bool {
    let mut named = extensions.iter().filter(|e| e.key() == "orchestrator");
    matches!(named.next(), Some(e @ (ExtensionConfig::Builtin { .. } | ExtensionConfig::Platform { .. }))
        if e.is_tool_available("goal_advance"))
        && named.next().is_none()
}

pub(super) fn approved_card(
    card: &cards::Card,
    created: &[String],
    inputs: &[FindingInput],
    settings: &Settings,
) -> bool {
    let meta = &card.metadata_json;
    if !created.contains(&card.id)
        || card.card_type != "goal"
        || card.archived_at.is_some()
        || meta["goal_state"] != "ready"
        || meta["attempt_count"] != 0
        || meta["acceptance_criteria"] != serde_json::json!(policy::acceptance_criteria())
        || meta["depends_on"] != serde_json::json!([])
        || [
            "dispatch_extension_scope",
            "dispatch_role",
            "dispatch_worker_tier",
            "dispatch_reason",
        ]
        .iter()
        .any(|key| meta.get(*key).is_some())
    {
        return false;
    }
    let Some(row) = policy::state_of(meta) else {
        return false;
    };
    row.stage == policy::Stage::Created
        && row.retries == 0
        && inputs.iter().any(|input| {
            row.finding_id == input.id
                && row.source == input.source
                && row.fingerprint == policy::fingerprint(input)
                && row.short_id == policy::short_id(input)
                && card.title == policy::goal_title(input)
                && card.description == policy::passive_advisory_task_description(input, settings)
        })
}

pub(super) async fn unstarted(
    pool: &SqlitePool,
    project: &Project,
    goal: &str,
    input: &FindingInput,
    settings: &Settings,
) -> bool {
    let Ok(Some(card)) = cards::get_card(pool, goal).await else {
        return false;
    };
    let Ok(Some(column)) = cards::get_goal_column(pool, &project.id, "ready").await else {
        return false;
    };
    card.project_id == project.id
        && card.column_id == column.id
        && approved_card(
            &card,
            std::slice::from_ref(&card.id),
            std::slice::from_ref(input),
            settings,
        )
        && matches!(goal_attempts::passive_advisory_task(pool, goal).await, Ok(Some(id)) if id == goal)
        && goal_attempts::check_passive_card(pool, &card).await.is_ok()
}

impl Plan {
    fn current(project: &Project, chat: &str, phone: &str) -> Option<Self> {
        let settings = Settings::from_project_meta(&project.metadata_json);
        let budget = budget::load_budget_config();
        let config = agent_identity::load_agent_config();
        let worker = config.workers.get(WORKER)?;
        let off = permagent::config::worker_probe::off_snapshot();
        if off.is_unreadable()
            || off.is_disabled(WORKER)
            || !cfg!(unix)
            || project.status != "active"
            || !settings.enabled
            || settings.excluded
            || settings.max_in_flight == 0
            || !native_worker(worker)
            || !funded(&budget)
        {
            return None;
        }
        Some(Self {
            chat: chat.to_owned(),
            phone: phone.to_owned(),
            settings,
            worker: serde_json::to_value(worker).ok()?,
            budget,
        })
    }

    pub(super) fn preview(&self) -> String {
        let task = self.budget.task.sanitized();
        format!("Ask Permagent to start up to {} of these fixes from this chat? New work is queued first. If Guard queues an update during review, only its exact, unstarted goal can be used. The worker edits in isolation. Task budget gate ${:.2} · hard limit ${:.2}. If this chat changes, is busy or capacity is full, work stays queued.",
            self.settings.max_in_flight, task.gate, task.hard)
    }

    async fn ready(&self, state: &AppState) -> Option<Session> {
        let session = selected(state, &self.chat, &self.phone).await?;
        if voice_origin::has_active_session_binding(&self.chat)
            || state.agent_manager.is_session_busy(&self.chat).await
        {
            return None;
        }
        if let Some(bus) = state.get_event_bus(&self.chat).await {
            if !bus.active_request_ids().await.is_empty() {
                return None;
            }
        }
        Some(session)
    }

    async fn launch(&self, state: &AppState, goal: &str, deadline: Instant) -> Option<bool> {
        self.ready(state).await?;
        let agent = state.get_agent(self.chat.clone()).await.ok()?;
        let extensions = &agent.extension_manager;
        if !native_orchestrator(&extensions.get_extension_configs().await) {
            return None;
        }
        let config = agent_identity::load_agent_config();
        let worker = config.workers.get(WORKER)?;
        let derived = cost_router::derived_role_map().await;
        let route = worker
            .routing_role()
            .and_then(|role| cost_router::role_model_or_derived(role, &derived));
        let (provider, model) = if let Some((route, _)) = route {
            (route.provider, route.model)
        } else {
            let live = agent.provider().await.ok()?;
            (
                live.get_name().to_string(),
                live.get_model_config().model_name,
            )
        };
        if owner_handoff::send_precheck(
            Some((&provider, &model)),
            self.budget.task.sanitized().gate,
        )
        .is_some()
            || serde_json::to_value(worker).ok()? != self.worker
            || self.budget != budget::load_budget_config()
        {
            return None;
        }

        let session = self.ready(state).await?;
        let args = serde_json::json!({"action":"dispatch","card_id":goal,"worker": WORKER});
        if deadline <= Instant::now()
            || !matches!(
                voice_origin::gate_tool_call(&self.chat, TOOL, &args),
                voice_origin::VoiceGate::Allow
            )
        {
            return None;
        }
        let ctx = ToolCallContext::new(session.id, Some(session.working_dir), None);
        let params =
            rmcp::model::CallToolRequestParams::new(TOOL).with_arguments(args.as_object()?.clone());
        let call = extensions
            .dispatch_tool_call(&ctx, params, tokio_util::sync::CancellationToken::default())
            .await
            .ok()?;
        Some(!call.result.await.ok()?.is_error.unwrap_or(false))
    }

    pub(super) async fn start(
        &self,
        state: &AppState,
        pool: &SqlitePool,
        batch: Batch<'_>,
    ) -> usize {
        // Serialize just this bounded admission pass, waiting up to the batch
        // deadline so concurrent phone Guard approvals do not silently drop to 0.
        let Ok(_dispatch) = tokio::time::timeout_at(batch.deadline.into(), DISPATCH.lock()).await
        else {
            return 0;
        };
        let Ok(Some(ready)) = cards::get_goal_column(pool, batch.project, "ready").await else {
            return 0;
        };
        let Ok(all) = cards::list_cards(pool, batch.project, Some("goal"), Some(&ready.id)).await
        else {
            return 0;
        };
        let permitted = policy::apply_caps(pool, batch.project, all).await;
        let mut started = 0;
        for card in permitted
            .iter()
            .filter(|c| batch.created.contains(&c.id))
            .take(self.settings.max_in_flight)
        {
            if Instant::now() >= batch.deadline {
                break;
            }
            let Ok(Some(current)) = projects::get_project(pool, batch.project).await else {
                break;
            };
            if Self::current(&current, &self.chat, &self.phone).as_ref() != Some(self) {
                break;
            }
            let Ok(Some((_, binding, _))) =
                guard_passive_source::review_report(pool, &current).await
            else {
                break;
            };
            if batch.binding != binding {
                break;
            }
            let Ok(Some(fresh)) = cards::get_card(pool, &card.id).await else {
                continue;
            };
            if fresh.column_id != ready.id
                || fresh.project_id != batch.project
                || !approved_card(&fresh, batch.created, batch.inputs, &self.settings)
                || goal_attempts::check_passive_card(pool, &fresh)
                    .await
                    .is_err()
                || !matches!(goal_attempts::passive_advisory_task(pool, &fresh.id).await, Ok(Some(id)) if id == fresh.id)
            {
                continue;
            }
            match self.launch(state, &fresh.id, batch.deadline).await {
                Some(true) => started += 1,
                Some(false) => continue,
                None => break,
            }
        }
        started
    }
}

pub(super) struct Batch<'a> {
    pub project: &'a str,
    pub binding: &'a str,
    pub inputs: &'a [FindingInput],
    pub created: &'a [String],
    pub deadline: Instant,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_native_edit_worker_with_a_funded_review_is_eligible() {
        let roster = agent_identity::default_roster();
        assert!(native_worker(&roster[WORKER]));
        assert!(!native_worker(&roster["claude_code"]));
        let mut read_only = roster[WORKER].clone();
        read_only.tool_kinds.clear();
        assert!(!native_worker(&read_only));
        let mut config = BudgetConfig::default();
        assert!(funded(&config));
        config.task.hard = f64::NAN;
        assert!(!funded(&config));
        config = BudgetConfig::default();
        config.session.soft = 0.01;
        config.session.gate = 0.02;
        assert!(!funded(&config));
    }

    #[test]
    fn missing_restricted_and_ambiguous_orchestrators_do_not_dispatch() {
        let platform = |tools: &[&str]| -> ExtensionConfig {
            serde_json::from_value(serde_json::json!({
                "type":"platform","name":"orchestrator","available_tools":tools
            }))
            .unwrap()
        };
        assert!(!native_orchestrator(&[]));
        assert!(native_orchestrator(&[platform(&[])]));
        assert!(native_orchestrator(&[platform(&["goal_advance"])]));
        assert!(!native_orchestrator(&[platform(&["goal_status"])]));
        assert!(!native_orchestrator(&[platform(&[]), platform(&[])]));
    }
}
