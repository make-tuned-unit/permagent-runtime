use anyhow::Result;
use regex::Regex;
use std::sync::Arc;

use async_stream::try_stream;
use futures::stream::StreamExt;
use serde_json::{json, Value};
use tracing::debug;

use super::super::agents::Agent;
#[cfg(feature = "code-mode")]
use crate::agents::platform_extensions::code_execution;

use crate::config::GooseMode;
use crate::conversation::message::{Message, MessageContent, ToolRequest};
use crate::conversation::Conversation;
use crate::cost_router::cache::SystemPromptParts;
#[cfg(test)]
use crate::providers::base::stream_from_single_message;
use crate::providers::base::{MessageStream, Provider, ProviderUsage};
use crate::providers::canonical::published_prices::{
    cache_savings_usd as exact_cache_savings_usd, exact_settlement, published_route_upper_bound,
};
use crate::providers::canonical::{
    cache_hit_rate_of, canonical_name, cost_breakdown, maybe_get_pricing, offpeak_factor_at,
    worst_case_pricing,
};
use crate::providers::errors::ProviderError;
use crate::providers::toolshim::{
    augment_message_with_tool_calls, convert_tool_messages_to_text,
    modify_system_prompt_for_tool_json, OllamaInterpreter,
};
use crate::session::session_manager::{CallOutcome, CallProvenance, CallPurpose};
use crate::session::{
    budget_task_id, goal_id, CostLedgerRow, CostTier, Session, SessionManager, SessionType,
};
use rmcp::model::Tool;

/// Code mode's catalog/filesystem disclosures hide orchestrator tools in
/// favor of an execution bridge. A headless coding coordinator must see the
/// DAG tools directly, and its role tool gate denies the bridge itself.
#[cfg(feature = "code-mode")]
fn use_code_execution_for_role(extension_enabled: bool, headless_coding_coordinator: bool) -> bool {
    extension_enabled && !headless_coding_coordinator
}

#[cfg(feature = "code-mode")]
fn disclose_code_mode_tools(
    tools: Vec<Tool>,
    disclosure_style: pctx_code_mode::config::ToolDisclosure,
) -> Vec<Tool> {
    tools
        .into_iter()
        .filter_map(|mut tool| match disclosure_style {
            pctx_code_mode::config::ToolDisclosure::Catalog
            | pctx_code_mode::config::ToolDisclosure::Filesystem => {
                let owner = crate::agents::extension_manager::get_tool_owner(&tool)?;
                crate::agents::extension_manager::is_first_class_extension(&owner).then_some(tool)
            }
            pctx_code_mode::config::ToolDisclosure::Sidecar => {
                let output_schema = tool
                    .output_schema
                    .as_ref()
                    .map(|schema| serde_json::json!(schema).to_string())
                    .unwrap_or("unknown".to_string());
                let description_extension =
                    format!("The successful return schema of this tool is:\n{output_schema}");
                tool.description = Some(
                    tool.description
                        .map(|description| format!("{description}\n{description_extension}"))
                        .unwrap_or(description_extension)
                        .into(),
                );
                Some(tool)
            }
        })
        .collect()
}

/// A tool's registry meta as a tool request carries it: without the
/// formatter-only `TOOLS_CACHE_BREAKPOINT_META_KEY` flag, so the flag is never
/// persisted with a call. `None` when the flag was all there was.
fn request_tool_meta(meta: &rmcp::model::Meta) -> Option<Value> {
    let mut value = serde_json::to_value(meta).ok()?;
    if let Some(map) = value.as_object_mut() {
        let key = crate::cost_router::cache::TOOLS_CACHE_BREAKPOINT_META_KEY;
        if map.remove(key).is_some() && map.is_empty() {
            return None;
        }
    }
    Some(value)
}

fn finish_model_tool_visibility(tools: &mut Vec<Tool>, headless_coding_coordinator: bool) {
    tools.retain(is_tool_visible_to_model);
    if headless_coding_coordinator {
        tools.retain(|tool| super::agent::headless_coding_coordinator_allows_tool(&tool.name));
    }
}

/// Briefings injected into the model prompt are scoped to the exact active
/// goal/card. The global queue remains available through Home/Notifications
/// and app_perception's on-demand `briefings` surface.
async fn current_goal_briefing_lines(
    pool: Option<&sqlx::Pool<sqlx::Sqlite>>,
    active_goal_id: Option<&str>,
) -> Option<Vec<crate::agents::self_knowledge::BriefingLine>> {
    let Some(goal_id) = active_goal_id.filter(|id| !id.trim().is_empty()) else {
        // No current goal means there is no safe reference to match. Omit the
        // section rather than adding a global-inbox invitation to every turn.
        return None;
    };
    let pool = pool?;
    const MAX_BRIEFINGS_IN_PROMPT: i64 = 5;
    match crate::briefings::try_unacknowledged_for_ref(
        pool,
        "card",
        goal_id,
        MAX_BRIEFINGS_IN_PROMPT,
    )
    .await
    {
        Ok(rows) => Some(
            rows.into_iter()
                .map(|briefing| crate::agents::self_knowledge::BriefingLine {
                    from: crate::briefings::display_name_for(&briefing.from_agent),
                    severity: briefing.severity.render().to_string(),
                    summary: briefing.summary,
                })
                .collect(),
        ),
        Err(error) => {
            tracing::warn!("Could not load current-goal briefings: {error}");
            None
        }
    }
}

async fn enhance_model_error(error: ProviderError, provider: &Arc<dyn Provider>) -> ProviderError {
    let ProviderError::RequestFailed(ref msg) = error else {
        return error;
    };

    let re = Regex::new(r"(?i)\b4\d{2}\b.*model|model.*\b4\d{2}\b").unwrap();
    if !re.is_match(msg) {
        return error;
    }

    let Ok(models) = provider.fetch_recommended_models().await else {
        return error;
    };
    if models.is_empty() {
        return error;
    }

    ProviderError::RequestFailed(format!(
        "{}. Available models for this provider: {}",
        msg,
        models.join(", ")
    ))
}

/// Overrides `model_config`'s own `max_tokens` with `reserved_output_tokens`
/// when the call took a paid hold, so the request actually sent to the
/// provider can never ask for more output than the reservation priced.
///
/// Without this, `RESERVED_OUTPUT_TOKENS` would only shrink the dollar hold
/// while the wire request still carried the model's raw (often
/// multi-hundred-thousand-token) `max_tokens` — a reservation that prices
/// one number while authorizing a request for a bigger one. `None` (unpaid
/// work; see `cost_router::reservation::is_free_local_pair`) leaves the
/// model's own config untouched.
fn apply_reserved_output_cap(
    model_config: crate::model::ModelConfig,
    reserved_output_tokens: Option<usize>,
) -> crate::model::ModelConfig {
    match reserved_output_tokens {
        Some(cap) => model_config.with_max_tokens(Some(cap as i32)),
        None => model_config,
    }
}

fn coerce_value(s: &str, schema: &Value) -> Value {
    let type_str = schema.get("type");

    match type_str {
        Some(Value::String(t)) => match t.as_str() {
            "number" | "integer" => try_coerce_number(s),
            "boolean" => try_coerce_boolean(s),
            _ => Value::String(s.to_string()),
        },
        Some(Value::Array(types)) => {
            // Try each type in order
            for t in types {
                if let Value::String(type_name) = t {
                    match type_name.as_str() {
                        "number" | "integer" if s.parse::<f64>().is_ok() => {
                            return try_coerce_number(s);
                        }
                        "boolean" if matches!(s.to_lowercase().as_str(), "true" | "false") => {
                            return try_coerce_boolean(s);
                        }
                        _ => continue,
                    }
                }
            }
            Value::String(s.to_string())
        }
        _ => Value::String(s.to_string()),
    }
}

fn try_coerce_number(s: &str) -> Value {
    if let Ok(n) = s.parse::<f64>() {
        if n.fract() == 0.0 && n >= i64::MIN as f64 && n <= i64::MAX as f64 {
            json!(n as i64)
        } else {
            json!(n)
        }
    } else {
        Value::String(s.to_string())
    }
}

fn try_coerce_boolean(s: &str) -> Value {
    match s.to_lowercase().as_str() {
        "true" => json!(true),
        "false" => json!(false),
        _ => Value::String(s.to_string()),
    }
}

pub(crate) fn coerce_tool_arguments(
    arguments: Option<serde_json::Map<String, Value>>,
    tool_schema: &Value,
) -> Option<serde_json::Map<String, Value>> {
    let args = arguments?;

    let properties = tool_schema.get("properties").and_then(|p| p.as_object())?;

    let mut coerced = serde_json::Map::new();

    for (key, value) in args.iter() {
        let coerced_value =
            if let (Value::String(s), Some(prop_schema)) = (value, properties.get(key)) {
                coerce_value(s, prop_schema)
            } else {
                value.clone()
            };
        coerced.insert(key.clone(), coerced_value);
    }

    Some(coerced)
}

async fn toolshim_postprocess(
    response: Message,
    toolshim_tools: &[Tool],
) -> Result<Message, ProviderError> {
    let interpreter = OllamaInterpreter::new().map_err(|e| {
        ProviderError::ExecutionError(format!("Failed to create OllamaInterpreter: {}", e))
    })?;

    augment_message_with_tool_calls(&interpreter, response, toolshim_tools)
        .await
        .map_err(|e| ProviderError::ExecutionError(format!("Failed to augment message: {}", e)))
}

/// What [`Agent::handle_provider_authorization_failure`] did about a blocked
/// provider call.
///
/// Y4a (harness loop, 2026-09-10, from Lane A12's M12 forensics): the handler
/// used to return a bare `detail` string, so its caller could not tell a gate
/// that had just been auto-granted from one that was parked for a human — it
/// emitted "provider spend could not be authorized" and ended the turn in
/// BOTH cases. For a coordinator that is fatal: the run ends with the turn, so
/// the `granted_via_gate=1, state='pending'` reservation the handler had just
/// paid for was never consumed by anyone (A12: fx01's correct worker commit
/// never surfaced, fx09 the same, fx07 truncated — the goal-scoped grant in
/// the *worker* session settled the same second, because a worker does get a
/// later turn). `gate_grant_minted` is that missing bit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProviderAuthorizationOutcome {
    /// The human-readable failure detail, unchanged from
    /// `ProviderAuthorizationFailure::to_string()` (plus any context the
    /// handler could add). Always safe to show the model.
    pub(crate) detail: String,
    /// `true` iff a headless gate auto-answer minted a spendable reservation
    /// under the SAME `invocation_id` this call already failed under, so the
    /// caller may retry `reserve_provider_invocation` ONCE with that id and
    /// take its idempotent `AlreadyReserved` fast path. `false` for every
    /// parked, refused, non-gate or non-headless outcome.
    pub(crate) gate_grant_minted: bool,
}

impl ProviderAuthorizationOutcome {
    /// The unchanged pre-Y4a outcome: report `detail`, authorize no retry.
    fn parked(detail: String) -> Self {
        Self {
            detail,
            gate_grant_minted: false,
        }
    }
}

/// Lane R18a-b (G21 HIGH-1): call once per provider call `agents::agent`'s
/// turn loop is about to let proceed, at the exact point `invocation` is
/// finalized (either the direct `reserve_provider_invocation` success, or
/// the retried call after a real `gate_grant_minted` grant) — a per-run
/// observation of `safety_and_trust`'s `approval_bypasses`, not a
/// compile-time literal. `authorized` is always `true` at both of the
/// turn loop's call sites today, because both are only reachable after a
/// real `ProviderAuthorizationOutcome`/reservation success (see the
/// `FIELDS` doc comment in `receipts.rs` for the full argument); this
/// function exists so a future call site that proceeds WITHOUT one shows
/// up as a non-zero receipt instead of nothing. Factored out as a pure,
/// directly-testable function because the turn loop itself (`agents::
/// agent`'s big streaming `reply`) has no lightweight test harness — see
/// `record_provider_call_authorized_increments_only_when_not_authorized`
/// below.
pub(crate) fn record_provider_call_authorized(authorized: bool) {
    if authorized {
        crate::receipts::record_count("safety_and_trust", "approval_bypasses", 0);
    } else {
        crate::receipts::record("safety_and_trust", "approval_bypasses");
    }
}

/// The gate-decision-resolved half of
/// [`Agent::handle_provider_authorization_failure`]'s success path, factored
/// out as a free function taking `headless` as an explicit parameter
/// instead of consulting the process-global headless dispatch policy slot
/// itself.
///
/// E1 (harness loop, Round E, from Lane F9 forensics 2026-09-10): D1's own
/// R2 gate-results notes explicitly flag that global as a real shared-
/// state hazard for `--lib` unit tests in this same binary ("ask future
/// lanes not to compound it") — it was a one-shot, process-wide `OnceLock`
/// with no reset between tests (Lane T7 has since given it an `RwLock`
/// slot and a `#[cfg(test)]` restore guard), so any new test that both installs a
/// headless policy AND asserts on the *absence* of one elsewhere in this
/// binary is a real, order-dependent flakiness risk. Taking `headless` as a
/// plain argument here lets this function's behavior be pinned directly and
/// deterministically, with zero risk to any other test in the binary.
///
/// Returns `Some(outcome)` when the gate was headlessly auto-answered — the
/// caller should retry in place (this session keeps its goal assignment
/// unchanged; never a `requeue_goal` call). Returns `None` when the caller
/// must fall through to the unchanged park path (not headless, the
/// auto-answer itself refused, or a race already resolved the decision).
#[allow(clippy::too_many_arguments)]
async fn try_auto_answer_reservation_gate(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card_id: &str,
    session: &Session,
    invocation_id: &str,
    failure: &ProviderAuthorizationFailure,
    decision_id: &str,
    headless: bool,
    session_manager: &Arc<SessionManager>,
    detail: &str,
    // F3 (harness loop, Round F, from Lane G9's HIGH finding): the exact
    // provider/model of the call that just failed and got gated — stored on
    // the grant so a later reuse attempt can require an exact match instead
    // of trusting whatever provider/model the reusing call happens to be
    // using.
    provider: &str,
    model: &str,
) -> Option<ProviderAuthorizationOutcome> {
    if !headless {
        return None;
    }
    match crate::decisions::auto_approve_reservation_gate(pool, decision_id).await {
        Ok(_) => {
            let mut gate_grant_minted = false;
            if let ProviderAuthorizationFailure::NeedsGate { requested_usd, .. } = failure {
                let worker_binding =
                    match crate::native_provider_calls::active_worker_binding(pool, &session.id)
                        .await
                    {
                        Ok(binding) => binding,
                        Err(error) => {
                            tracing::warn!(goal_id = %card_id, decision_id,
                            "cannot resolve worker attempt for approved reservation gate: {error}");
                            return None;
                        }
                    };
                let task_id = worker_binding
                    .as_ref()
                    .map(|binding| binding.task_id.clone())
                    .or_else(|| budget_task_id(&session.extension_data));
                let lease_until = (chrono::Utc::now() + chrono::Duration::hours(2)).to_rfc3339();
                match task_id {
                    Some(task_id) => {
                        match session_manager
                            .grant_reservation_after_gate_approval_with_identity(
                                invocation_id,
                                &session.id,
                                &task_id,
                                *requested_usd,
                                &lease_until,
                                &crate::session::session_manager::ProviderReservationIdentity {
                                    goal_attempt_id: worker_binding
                                        .as_ref()
                                        .map(|binding| binding.attempt_id.clone()),
                                    provider: provider.to_string(),
                                    model: model.to_string(),
                                },
                            )
                            .await
                        {
                            // Y4a: ONLY this arm authorizes an in-turn retry.
                            // The grant is a real `granted_via_gate=1`,
                            // `state='pending'` row keyed on THIS call's
                            // `invocation_id`, so re-calling
                            // `reserve_provider_invocation` with that same id
                            // takes `reserve_provider_invocation`'s early
                            // idempotent lookup and returns `AlreadyReserved`
                            // without re-running any threshold math. Every
                            // other `Ok` shape (`AlreadySettled`, `Unknown`)
                            // has no spendable hold behind it, so it must
                            // keep the unchanged park path.
                            Ok(outcome) => {
                                gate_grant_minted = matches!(
                                    outcome,
                                    crate::session::CostReservationOutcome::Granted { .. }
                                        | crate::session::CostReservationOutcome::AlreadyReserved { .. }
                                );
                                if !gate_grant_minted {
                                    tracing::warn!(
                                        goal_id = %card_id,
                                        decision_id,
                                        "headless reservation-gate auto-answer succeeded but the \
                                         grant is not spendable ({outcome:?}); not retrying in turn"
                                    );
                                }
                            }
                            Err(error) => {
                                tracing::warn!(
                                    goal_id = %card_id,
                                    decision_id,
                                    "headless reservation-gate auto-answer succeeded but the \
                                     reservation could not be granted ({error:?}); the session's \
                                     next attempt will just re-ask the gate"
                                );
                            }
                        }
                    }
                    None => {
                        tracing::warn!(
                            goal_id = %card_id,
                            decision_id,
                            "headless reservation-gate auto-answer succeeded but this session \
                             has no durable task identity; cannot pre-grant a reservation"
                        );
                    }
                }
            }
            // Retry in place (E1): the goal keeps its current dispatched
            // session unchanged. No `requeue_goal` call here — see
            // `Agent::handle_provider_authorization_failure`'s doc comment.
            Some(ProviderAuthorizationOutcome {
                detail: detail.to_string(),
                gate_grant_minted,
            })
        }
        Err(error) => {
            tracing::info!(
                goal_id = %card_id,
                decision_id,
                "headless reservation-gate auto-answer did not apply ({error:?}); leaving the \
                 gate for a human"
            );
            None
        }
    }
}

/// If `session_id` has an unconsumed reservation grant from a prior headless
/// gate auto-answer (see
/// [`SessionManager::grant_reservation_after_gate_approval`]), return its
/// `invocation_id` so the caller reuses it for the upcoming call instead of
/// minting a fresh one — `reserve_provider_invocation`'s own early
/// idempotent lookup then reports `AlreadyReserved` immediately, never
/// re-running the gate/budget threshold math for a request that already got
/// a yes.
///
/// I1 (harness loop, 2026-09-10, wiring F1b + F10's forensics into the live
/// turn loop): F10 traced every provider call minting a brand-new
/// `invocation_id` (`Uuid::new_v4()`, in `agents::agent`'s turn loop) as the
/// exact reason E1's grant could never be matched by a retry — this closes
/// that gap at its one call site. Consumption is TTL-bounded
/// ([`SessionManager::GRANT_CONSUME_TTL_SECS_DEFAULT`]): an unconsumed grant
/// older than the TTL is released by
/// [`SessionManager::consume_granted_reservation`] itself and this returns
/// `None`, so a stale grant re-gates rather than authorizing a call that
/// never came in time. Belongs to exactly the session that requests it —
/// `consume_granted_reservation` refuses a different session's grant
/// outright, and `find_pending_gate_grant` only ever looks up `session_id`'s
/// own rows in the first place.
///
/// F3 (harness loop, Round F, from Lane G9's HIGH and MEDIUM findings):
/// `provider`/`model` must be the CURRENT call's own identity (its caller's
/// exact live provider/model, captured before dispatch) — a grant minted
/// under a different provider/model is invisible to `find_pending_gate_
/// grant` and is never returned here (H1: a provider/role switch between
/// the gated call and this retry no longer silently reuses the OLD call's
/// dollar bound). A grant already consumed once by an earlier call is
/// likewise refused by `consume_granted_reservation` (M1): it authorizes
/// exactly one retry, not every later call in the session.
pub(crate) async fn reusable_gate_grant_invocation_id(
    manager: &Arc<SessionManager>,
    session_id: &str,
    provider: &str,
    model: &str,
) -> Option<String> {
    let pending_invocation_id = manager
        .find_pending_gate_grant(session_id, provider, model)
        .await
        .ok()
        .flatten()?;
    let outcome = manager
        .consume_granted_reservation(
            &pending_invocation_id,
            session_id,
            provider,
            model,
            SessionManager::GRANT_CONSUME_TTL_SECS_DEFAULT,
            chrono::Utc::now(),
        )
        .await
        .ok()
        .flatten()?;
    matches!(
        outcome,
        crate::session::CostReservationOutcome::AlreadyReserved { .. }
    )
    .then_some(pending_invocation_id)
}

/// I1 (harness loop, 2026-09-10, from M10's forensics): the SESSION-scoped
/// counterpart of [`Agent::handle_provider_authorization_failure`]'s
/// goal-scoped gate, for a session with no `goal_id` — the coordinator's own
/// provider calls. M10 found the coordinator's calls hit the exact same
/// reservation gate as a worker's (bounded by the same task/session budget
/// rules) but `handle_provider_authorization_failure`'s entire gate-
/// decision/auto-answer/retry machinery was a structural no-op for it —
/// `goal_id(&session.extension_data)` is `None`, so it returned `detail`
/// immediately with no decision ever raised, no auto-answer ever attempted
/// (10/10 M10 coordinators hit this; 8/10 never got past it). This gives it
/// the SAME shape/budget-rule auto-answer under a headless Auto run
/// (`headless: true`, the same flag the goal-scoped path already checks),
/// never a goal card to park (there is none) and never a non-gate failure
/// (nothing useful to auto-answer for a session with no goal to route to).
///
/// `headless` is a plain argument, not read from the process-global
/// headless dispatch policy slot here, for the same reason
/// `try_auto_answer_reservation_gate` takes it as one: a `--lib` test that
/// both installs a headless policy AND asserts its absence elsewhere in this
/// binary is an order-dependent flakiness risk unless it holds Lane T7's
/// `take_headless_dispatch_policy_for_test` guard under the shared
/// `serial(headless_dispatch_policy)` key.
///
/// `provider`/`model` (F3, harness loop, Round F, from Lane G9's HIGH
/// finding) are the exact live identity of the call that just failed, so a
/// grant minted here can only ever be reused by a retry under that SAME
/// provider/model (see `try_auto_answer_reservation_gate`'s own doc
/// comment).
#[allow(clippy::too_many_arguments)]
async fn session_scoped_provider_authorization_failure(
    session_manager: &Arc<SessionManager>,
    session: &Session,
    invocation_id: &str,
    failure: &ProviderAuthorizationFailure,
    detail: String,
    headless: bool,
    provider: &str,
    model: &str,
) -> ProviderAuthorizationOutcome {
    let ProviderAuthorizationFailure::NeedsGate {
        scope,
        spent_usd,
        held_usd,
        requested_usd,
        ceiling_usd,
    } = failure
    else {
        // Only a spend gate has an auto-answerable shape; every other
        // failure kind has no goal card to park either, so it simply ends
        // the call exactly as it did before this lane.
        return ProviderAuthorizationOutcome::parked(detail);
    };
    if !headless {
        return ProviderAuthorizationOutcome::parked(detail);
    }
    let pool = match session_manager.pool_clone().await {
        Ok(pool) => pool,
        Err(error) => {
            return ProviderAuthorizationOutcome::parked(format!(
                "{detail}; could not open Decision Inbox: {error}"
            ))
        }
    };

    // Dedupe: a coordinator that keeps hitting the same gate on successive
    // calls must not file a fresh Decision Inbox card every time — same
    // purpose as the goal-scoped path's `find_open_decision_for_goal`, keyed
    // on the session instead since this decision carries no `goal_id`.
    let decision_id =
        match crate::decisions::find_open_reservation_gate_decision_for_session(&pool, &session.id)
            .await
        {
            Ok(Some(existing)) => existing.id,
            Ok(None) => {
                let cfg = crate::cost_router::budget::load_budget_config();
                let request = crate::cost_router::budget::with_requesting_session_id(
                    crate::cost_router::budget::reservation_gate_decision_request(
                        *scope,
                        *spent_usd,
                        *held_usd,
                        *requested_usd,
                        *ceiling_usd,
                        match scope {
                            crate::cost_router::budget::BudgetScope::Task => cfg.task.gate,
                            crate::cost_router::budget::BudgetScope::Session => cfg.session.gate,
                        },
                        None, // no goal_id — this is the coordinator's own call
                        None,
                    ),
                    &session.id,
                );
                match crate::decisions::create_decision(&pool, request).await {
                    Ok(created) => created.id,
                    Err(error) => {
                        tracing::error!(
                            session_id = %session.id,
                            "could not create session-scoped provider budget decision: {error}"
                        );
                        return ProviderAuthorizationOutcome::parked(detail);
                    }
                }
            }
            Err(error) => {
                tracing::warn!(
                    session_id = %session.id,
                    "could not look up an existing session-scoped gate decision ({error}); \
                     proceeding without one this call"
                );
                return ProviderAuthorizationOutcome::parked(detail);
            }
        };

    // M2 (harness loop, Round F, Lane F3, from Lane G9's MEDIUM finding):
    // `NeedsGate` is pure arithmetic over `cost_ledger`/`cost_reservations`
    // totals — answering the decision changes nothing about those totals,
    // so a long-running headless session can hit this gate, get
    // auto-answered, spend more, hit it again, and so on repeatedly with no
    // cap other than the hard ceiling eventually refusing outright (bounded
    // only by `(hard - gate) / amount_usd`, not by a fixed count). Count
    // this session's own PAST session-scoped auto-answers (`kind = 'choice'
    // AND goal_id IS NULL` — excludes the goal-scoped path's decisions,
    // which use the SAME `acted_by` value but always carry a `goal_id`) and
    // stop auto-answering once the cap is reached: the decision this call
    // just resolved onto (`decision_id`) stays open, honestly escalated to
    // a human via the ordinary Decision Inbox, instead of being silently
    // rubber-stamped again.
    let auto_answer_count = session_scoped_auto_answer_count(&pool, &session.id).await;
    let cap = session_gate_auto_answer_cap();
    if auto_answer_count >= cap {
        tracing::warn!(
            session_id = %session.id,
            decision_id,
            auto_answer_count,
            cap,
            "session-scoped reservation gate auto-answer cap reached; escalating to a human \
             instead of auto-answering again"
        );
        // Y4a: the cap is reached, so nothing was auto-answered and no
        // reservation was minted — `gate_grant_minted: false` is what tells
        // the coordinator NOT to retry this call in place.
        return ProviderAuthorizationOutcome::parked(detail);
    }

    if let Some(retry_outcome) = try_auto_answer_reservation_gate(
        &pool,
        &session.id,
        session,
        invocation_id,
        failure,
        &decision_id,
        headless,
        session_manager,
        &detail,
        provider,
        model,
    )
    .await
    {
        return retry_outcome;
    }
    ProviderAuthorizationOutcome::parked(detail)
}

/// M2 (harness loop, Round F, Lane F3, from Lane G9's MEDIUM finding):
/// default cap on how many times a single session's reservation gate may be
/// headlessly auto-answered before honesty requires escalating to a human
/// instead. Overridable via `PERMAGENT_SESSION_GATE_AUTO_ANSWER_CAP`
/// (any non-positive or unparsable value falls back to the default) so an
/// operator — or a test — can tighten it without recompiling.
const SESSION_GATE_AUTO_ANSWER_CAP_DEFAULT: u32 = 5;

fn session_gate_auto_answer_cap() -> u32 {
    std::env::var("PERMAGENT_SESSION_GATE_AUTO_ANSWER_CAP")
        .ok()
        .and_then(|v| v.parse::<u32>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(SESSION_GATE_AUTO_ANSWER_CAP_DEFAULT)
}

/// How many session-scoped reservation-gate decisions for `session_id` have
/// already been headlessly auto-answered (`acted_by = ACTOR_HEADLESS_
/// POLICY`, `status = 'answered'`, `kind = 'choice'`, `goal_id IS NULL`) —
/// see [`session_scoped_provider_authorization_failure`]'s own cap check.
/// `goal_id IS NULL` scopes this strictly to the session-scoped path: the
/// goal-scoped gate (`Agent::handle_provider_authorization_failure`) shares
/// the SAME `try_auto_answer_reservation_gate`/`ACTOR_HEADLESS_POLICY`
/// machinery but always stamps a `goal_id`, so it can never inflate this
/// session's own count. A query failure counts as zero rather than refusing
/// the call outright — this cap is a courtesy backstop, not a new failure
/// mode on top of the existing hard-ceiling one.
async fn session_scoped_auto_answer_count(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    session_id: &str,
) -> u32 {
    sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM decisions
         WHERE kind = 'choice' AND goal_id IS NULL AND status = 'answered'
           AND acted_by = ?
           AND json_extract(payload_json, '$.reservation_gate.requesting_session_id') = ?",
    )
    .bind(crate::decisions::ACTOR_HEADLESS_POLICY)
    .bind(session_id)
    .fetch_one(pool)
    .await
    .map(|count| count.max(0) as u32)
    .unwrap_or(0)
}

/// Per-goal counterpart of the session cap, shared by all workers for a goal.
const GOAL_GATE_AUTO_ANSWER_CAP_DEFAULT: u32 = 8;

fn goal_gate_auto_answer_cap() -> u32 {
    std::env::var("PERMAGENT_GOAL_GATE_AUTO_ANSWER_CAP")
        .ok()
        .and_then(|v| v.parse::<u32>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(GOAL_GATE_AUTO_ANSWER_CAP_DEFAULT)
}

/// NULL goal_id rows cannot contribute. Match the session counter's fallback
/// on query failure; the hard ceiling remains independently enforced.
async fn goal_scoped_auto_answer_count(pool: &sqlx::Pool<sqlx::Sqlite>, goal_id: &str) -> u32 {
    sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM decisions
         WHERE kind = 'choice' AND goal_id = ? AND status = 'answered'
           AND acted_by = ?
           AND json_extract(payload_json, '$.reservation_gate.requesting_session_id') IS NOT NULL",
    )
    .bind(goal_id)
    .bind(crate::decisions::ACTOR_HEADLESS_POLICY)
    .fetch_one(pool)
    .await
    .map(|count| count.max(0) as u32)
    .unwrap_or(0)
}

/// Check the goal cap immediately before auto-answering, with an explicit
/// headless seam so tests need no process-global policy.
#[allow(clippy::too_many_arguments)]
async fn try_auto_answer_goal_scoped_reservation_gate(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    goal_id: &str,
    session: &Session,
    invocation_id: &str,
    failure: &ProviderAuthorizationFailure,
    decision_id: &str,
    headless: bool,
    session_manager: &Arc<SessionManager>,
    detail: &str,
    provider: &str,
    model: &str,
) -> Option<ProviderAuthorizationOutcome> {
    if headless {
        let auto_answer_count = goal_scoped_auto_answer_count(pool, goal_id).await;
        let cap = goal_gate_auto_answer_cap();
        if auto_answer_count >= cap {
            tracing::warn!(
                goal_id,
                decision_id,
                auto_answer_count,
                cap,
                "goal-scoped reservation gate auto-answer cap reached; escalating to a human \
                 instead of auto-answering again"
            );
            return Some(ProviderAuthorizationOutcome::parked(detail.to_string()));
        }
    }
    try_auto_answer_reservation_gate(
        pool,
        goal_id,
        session,
        invocation_id,
        failure,
        decision_id,
        headless,
        session_manager,
        detail,
        provider,
        model,
    )
    .await
}

impl Agent {
    /// Immutable identity captured immediately before a provider dispatch.
    /// Keeping these fields outside the mutable session/provider state prevents
    /// a provider switch on the next turn from rewriting this invocation's
    /// attribution.
    ///
    /// The request's system prompt, messages and tools are known here, so the
    /// hold is sized to the prompt actually being sent (see
    /// [`counted_prompt_tokens`]) instead of the whole context window, which is
    /// what refused the harness's first call ("requested bound $1.56, ceiling
    /// $1.00" for a 30k-token prompt).
    // This is the only Agent-level entry point. The request-blind
    // `reserve_provider_invocation` that used to sit beside it was deleted once
    // both streamed-turn call sites moved here: left in place it had no caller
    // (clippy `-D warnings` fails on the dead_code), and any new caller would
    // have silently reserved the whole context window again.
    // Called by the streamed turn in `agents::agent` (first reservation and
    // the Y4a single retry), with the same request it then streams.
    // `provenance` (v60, node A4) is the loop's pre-dispatch account of why
    // this call is made; see `turn_call_provenance`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn reserve_provider_invocation_for_request(
        &self,
        session: &Session,
        provider: &Arc<dyn Provider>,
        invocation_id: String,
        system_prompt: &SystemPromptParts,
        messages: &[Message],
        tools: &[Tool],
        provenance: CallProvenance,
    ) -> std::result::Result<ProviderInvocationContext, ProviderAuthorizationFailure> {
        let counted = counted_prompt_tokens(
            &[
                system_prompt.stable_prefix(),
                system_prompt.volatile_suffix(),
            ],
            messages,
            tools,
        )
        .await;
        reserve_provider_invocation_for_model(
            Arc::clone(&self.config.session_manager),
            session,
            provider.get_name(),
            provider.cost_tier(),
            provider.get_model_config(),
            provider.retry_config().max_physical_attempts(),
            invocation_id,
            counted,
            provenance,
        )
        .await
    }

    /// Make a budget denial durable for a goal worker, then park and stop it.
    /// The requested bound is authorization-only and is intentionally never
    /// presented as already-spent money.
    ///
    /// Y4a: the returned [`ProviderAuthorizationOutcome::gate_grant_minted`]
    /// tells the caller whether a headless auto-answer left a spendable
    /// reservation behind under `invocation_id` — see that type's doc comment
    /// for why the caller must retry once on `true` rather than ending the
    /// turn.
    pub(crate) async fn handle_provider_authorization_failure(
        &self,
        session: &Session,
        // E1 (harness loop, Round E, from Lane F9 forensics 2026-09-10): the
        // exact reservation identity of the call that failed, so a
        // successful gate auto-answer below can grant a reservation under
        // THIS SAME invocation_id — a retry that reuses it then skips the
        // gate's threshold math entirely (see
        // `SessionManager::grant_reservation_after_gate_approval`) instead
        // of re-asking it for a request that already got a yes.
        invocation_id: &str,
        failure: &ProviderAuthorizationFailure,
        // F3 (harness loop, Round F, from Lane G9's HIGH finding): the exact
        // live provider/model of the call that just failed (captured at the
        // mint site in `agents::agent`, independent of any later provider
        // switch) — threaded down to the grant so a reuse attempt can be
        // checked against it.
        provider: &str,
        model: &str,
    ) -> ProviderAuthorizationOutcome {
        let detail = failure.to_string();
        let Some(card_id) = goal_id(&session.extension_data) else {
            // I1 (harness loop, 2026-09-10, from M10's forensics): a session
            // with no goal_id — the coordinator's own provider calls, never
            // a dispatched worker's — has no goal card to park through the
            // rest of this function, but under a headless Auto run it still
            // deserves the SAME shape/budget-rule auto-answer a worker's
            // gate gets, so its own blocked call can retry in place instead
            // of silently ending its turn (M10: 10/10 coordinators hit
            // exactly this, 8/10 never got past it).
            return self
                .handle_session_scoped_provider_authorization_failure(
                    session,
                    invocation_id,
                    failure,
                    detail,
                    provider,
                    model,
                )
                .await;
        };
        let pool = match self.config.session_manager.pool_clone().await {
            Ok(pool) => pool,
            Err(error) => {
                return ProviderAuthorizationOutcome::parked(format!(
                    "{detail}; could not open Decision Inbox: {error}"
                ))
            }
        };

        // A callback from an ended native attempt must not open another
        // decision, overwrite its park reason, or stop a replacement worker.
        match crate::goal_transition::provider_worker_can_park(&pool, &card_id, &session.id).await {
            Ok(true) => {}
            Ok(false) => return ProviderAuthorizationOutcome::parked(detail),
            Err(error) => {
                return ProviderAuthorizationOutcome::parked(format!(
                    "{detail}; could not verify the active worker: {error}"
                ))
            }
        }

        // Refused/unknown outcomes have no truthful BudgetVerdict (in
        // particular, an unknown provider result is not zero dollars). Use the
        // existing unblock decision shape and the sole guarded park path. A
        // gate fallback remains a choice so the user can actually authorize
        // the next attempt if the worker/session mapping raced with dispatch.
        let is_gate = matches!(failure, ProviderAuthorizationFailure::NeedsGate { .. });
        let kind = if is_gate { "choice" } else { "unblock" };
        let already_open = crate::decisions::find_open_decision_for_goal(&pool, &card_id, kind)
            .await
            .ok()
            .flatten()
            .is_some_and(|decision| {
                !is_gate || decision.headline.contains("authorization needs approval")
            });
        // R2 (harness loop, Lane D1, from Lane F8 forensics): the decision id
        // this call actually resolved onto — freshly created, or the one
        // already open from a raced prior attempt — so a headless run can
        // try to auto-answer it below. `None` whenever nothing gate-shaped
        // exists yet (a non-gate `unblock` decision, or the create failed).
        let mut gate_decision_id: Option<String> = None;
        if !already_open {
            let request = if let ProviderAuthorizationFailure::NeedsGate {
                scope,
                spent_usd,
                held_usd,
                requested_usd,
                ceiling_usd,
            } = failure
            {
                let cfg = crate::cost_router::budget::load_budget_config();
                crate::cost_router::budget::reservation_gate_decision_request(
                    *scope,
                    *spent_usd,
                    *held_usd,
                    *requested_usd,
                    *ceiling_usd,
                    match scope {
                        crate::cost_router::budget::BudgetScope::Task => cfg.task.gate,
                        crate::cost_router::budget::BudgetScope::Session => cfg.session.gate,
                    },
                    Some(card_id.clone()),
                    None,
                )
            } else {
                let reason = match failure {
                    ProviderAuthorizationFailure::Refused { .. } => {
                        crate::decisions::UnblockReason::TokenBudget
                    }
                    _ => crate::decisions::UnblockReason::Stuck,
                };
                let payload = serde_json::to_value(crate::decisions::UnblockPayload {
                    reason,
                    spent: None,
                    cap: None,
                    cause: Some(crate::decisions::UnblockCause::SpendBlocked),
                    salvage: None,
                })
                .unwrap_or_default();
                crate::decisions::NewDecision {
                    kind: kind.to_string(),
                    goal_id: Some(card_id.clone()),
                    project_id: None,
                    headline: Some(crate::decisions::truncate_for_headline(
                        "Provider spend authorization blocked this goal",
                    )),
                    detail: Some(detail.clone()),
                    payload,
                    ..Default::default()
                }
            };
            match crate::decisions::create_decision(&pool, request).await {
                Ok(created) => {
                    if is_gate {
                        gate_decision_id = Some(created.id);
                    }
                }
                Err(error) => {
                    tracing::error!(goal_id = %card_id, "could not create provider budget decision: {error}");
                }
            }
        } else if is_gate {
            gate_decision_id =
                crate::decisions::find_open_decision_for_goal(&pool, &card_id, "choice")
                    .await
                    .ok()
                    .flatten()
                    .filter(|decision| decision.headline.contains("authorization needs approval"))
                    .map(|decision| decision.id);
        }

        // R2 (harness loop, Lane D1, from Lane F8 forensics 2026-09-10): fx01
        // stalled behind exactly this gate forever with no auto-answer path
        // — only `roadmap_create`/`approve_review` had one. Give a headless
        // Auto run (a `HeadlessDispatchPolicy` installed — checked via the
        // same public seam the CLI's own drain summary uses,
        // `headless_auto_land_status`, which is `Some` iff a headless policy
        // exists for this process, whatever its `auto_land` value) one
        // bounded, shape-scoped chance to sail through before parking.
        // `auto_approve_reservation_gate` re-validates the request against
        // the run's real hard ceiling itself — this call site trusts nothing
        // beyond "try it, see if it was accepted".
        //
        // E1 (harness loop, Round E, from Lane F9 forensics 2026-09-10): on
        // success this USED TO requeue the goal (`goal_transition::
        // requeue_goal`), reassigning it to a brand-new session while THIS
        // session — the one that just got its call authorized — kept
        // running under the old assignment. F9 traced this to 4/6 of
        // Round D's M9 failures: the abandoned session often finished real,
        // correct, committed work that could then never land, because the
        // goal's own bookkeeping had already moved on. The fix: never touch
        // the goal's dispatch at all here. This session IS the goal's live
        // dispatched worker (it is, definitionally, the one making this
        // call) — it keeps that assignment and simply retries in place.
        // `grant_reservation_after_gate_approval` grants the reservation
        // directly under `invocation_id` — the SAME identity this exact
        // call already failed under — so a retry that reuses it (rather
        // than minting a fresh one) skips `reserve_provider_invocation`'s
        // gate/hard threshold math entirely instead of re-asking the gate
        // for a request that already got a yes (see that function's own
        // doc comment). Any refusal (not headless, past budget, already
        // resolved by a human) falls straight through to the unchanged
        // park path below, exactly as before.
        if let Some(decision_id) = gate_decision_id.as_deref() {
            let headless =
                crate::agents::platform_extensions::orchestrator::headless_auto_land_status(
                    &self.config.session_manager,
                )
                .await
                .is_some();
            if let Some(retry_outcome) = try_auto_answer_goal_scoped_reservation_gate(
                &pool,
                &card_id,
                session,
                invocation_id,
                failure,
                decision_id,
                headless,
                &self.config.session_manager,
                &detail,
                provider,
                model,
            )
            .await
            {
                return retry_outcome;
            }
        }
        match crate::goal_transition::park_provider_refusal(&pool, &card_id, &session.id, &detail)
            .await
        {
            Ok(true) => {
                crate::agents::platform_extensions::orchestrator::stop_goal_worker_for_session(
                    &card_id,
                    &session.id,
                )
            }
            Ok(false) => {}
            Err(error) => {
                tracing::warn!(goal_id = %card_id, "could not park blocked provider goal: {error}")
            }
        }
        ProviderAuthorizationOutcome::parked(detail)
    }

    /// I1 (harness loop, 2026-09-10, from M10's forensics): the SESSION-
    /// scoped counterpart of [`Agent::handle_provider_authorization_failure`]'s
    /// goal-scoped gate for a session with no `goal_id` — the coordinator's
    /// own provider calls. M10 found the coordinator's calls hit the exact
    /// same reservation gate as a worker's (bounded by the same task/session
    /// budget rules) but `handle_provider_authorization_failure`'s entire
    /// gate-decision/auto-answer/retry machinery was a structural no-op for
    /// it — `goal_id(&session.extension_data)` is `None`, so it returned
    /// `detail` immediately with no decision ever raised, no auto-answer
    /// ever attempted (10/10 M10 coordinators hit this; 8/10 never got past
    /// it). This gives it the SAME shape/budget-rule auto-answer under a
    /// headless Auto run (`HeadlessDispatchPolicy` installed — the same
    /// `headless` flag the goal-scoped path already checks), never a goal
    /// card to park (there is none) and never a non-gate failure (nothing
    /// useful to auto-answer for a session with no goal to route to).
    async fn handle_session_scoped_provider_authorization_failure(
        &self,
        session: &Session,
        invocation_id: &str,
        failure: &ProviderAuthorizationFailure,
        detail: String,
        provider: &str,
        model: &str,
    ) -> ProviderAuthorizationOutcome {
        // Read via the SAME public seam the goal-scoped path already uses
        // (`headless_auto_land_status(...).is_some()` — `true` iff a
        // headless dispatch policy is installed for this process, whatever
        // its own `auto_land` value). Kept in this thin wrapper, not the
        // testable function below, for the exact reason
        // `try_auto_answer_reservation_gate`'s own doc comment gives: the
        // backing `OnceLock` is a real shared-state hazard across this
        // binary's `--lib` unit tests, so the actual decision logic takes
        // `headless` as a plain argument and this is the only call site that
        // ever reads the global.
        let headless = crate::agents::platform_extensions::orchestrator::headless_auto_land_status(
            &self.config.session_manager,
        )
        .await
        .is_some();
        session_scoped_provider_authorization_failure(
            &self.config.session_manager,
            session,
            invocation_id,
            failure,
            detail,
            headless,
            provider,
            model,
        )
        .await
    }

    pub async fn prepare_tools_and_prompt(
        &self,
        session_id: &str,
        working_dir: &std::path::Path,
    ) -> Result<(Vec<Tool>, Vec<Tool>, SystemPromptParts)> {
        self.prepare_tools_and_prompt_with(
            session_id,
            working_dir,
            &crate::agents::tool_tiering::TierConfig::from_global(),
        )
        .await
    }

    /// [`Self::prepare_tools_and_prompt`] with the text-chat tiering settings
    /// supplied explicitly (tests pass the shipped defaults).
    pub(crate) async fn prepare_tools_and_prompt_with(
        &self,
        session_id: &str,
        working_dir: &std::path::Path,
        tier_cfg: &crate::agents::tool_tiering::TierConfig,
    ) -> Result<(Vec<Tool>, Vec<Tool>, SystemPromptParts)> {
        // Get tools from extension manager
        let mut tools = self.list_tools(session_id, None).await;

        // CHATFIX C3: an interactive text chat sees a core tool set plus what it
        // enabled this session (`find_tools` / `enable_tools`), not all ~177
        // schemas, and the tools of connected (external) extensions are deferred
        // unless the user opted them in. Config-driven; voice, goal workers,
        // scheduled jobs, recipe sessions and the CLI are untouched unless
        // configured. Dispatch is not gated, so a deferred tool called by name
        // still runs. Fails open: an unreadable session means no tiering.
        let session = self
            .config
            .session_manager
            .get_session(session_id, false)
            .await;
        let active_goal_id = session
            .as_ref()
            .ok()
            .and_then(|session| goal_id(&session.extension_data));
        // Tools visible only because this session enabled them, in the order
        // they were enabled (see the sort below). Empty unless tiered.
        let mut enabled_after_core: Vec<String> = Vec::new();
        match session {
            Ok(session) => {
                let has_recipe =
                    session.recipe.is_some() || self.final_output_tool.lock().await.is_some();
                let voice_turn_for_tiering = crate::events::voice_origin::is_voice_turn(session_id);
                let applies = crate::agents::tool_tiering::tiering_applies(
                    session.session_type,
                    &self.config.goose_platform,
                    self.config.headless_coding_coordinator,
                    self.config.compact_worker_profile,
                    voice_turn_for_tiering,
                    has_recipe,
                    tier_cfg.override_flag,
                );
                // Inherited recipe tools are optional schemas. An explicit recipe
                // extension set (including an empty set) is always kept verbatim.
                let inherited_recipe = session.recipe.as_ref().filter(|recipe| {
                    session.session_type == SessionType::Scheduled
                        && recipe.extensions.is_none()
                        && tier_cfg.use_default_allowlist
                        && tier_cfg.override_flag != Some(false)
                });
                let context_limit =
                    if tier_cfg.use_default_allowlist && (applies || inherited_recipe.is_some()) {
                        let provider = self.provider().await?;
                        let model = provider.get_model_config();
                        Some(
                            provider
                                .request_context_window(&model)
                                .await
                                .map_or(model.context_limit(), |served| {
                                    served.min(model.context_limit())
                                }),
                        )
                    } else {
                        None
                    };
                let mut applies = applies;
                if let (Some(_), Some(limit)) = (inherited_recipe, context_limit) {
                    applies =
                        crate::agents::tool_tiering::inherited_schedule_over_budget(&tools, limit)
                            .await;
                }
                if !voice_turn_for_tiering {
                    crate::agents::tool_tiering::set_active(session_id, applies);
                }
                if applies {
                    // Annotations (read-only etc.) for the whole catalog, so a
                    // tool enabled later or called while deferred is not
                    // treated as an unknown tool by the permission inspector.
                    if *self.current_goose_mode.lock().await == GooseMode::SmartApprove {
                        self.tool_inspection_manager.apply_tool_annotations(&tools);
                    }
                    let mut plan = crate::agents::tool_tiering::plan_for(
                        session_id,
                        &self.extension_manager,
                        tier_cfg,
                    )
                    .await;
                    if let Some(limit) = context_limit {
                        let task = tier_cfg.request_text.as_deref().or_else(|| {
                            inherited_recipe
                                .and_then(|r| r.prompt.as_deref().or(r.instructions.as_deref()))
                        });
                        crate::agents::tool_tiering::fit_default_core(
                            session_id, &mut plan, &tools, limit, task,
                        )
                        .await;
                    }
                    enabled_after_core = crate::agents::tool_tiering::enabled_in_order(session_id)
                        .into_iter()
                        .filter(|name| {
                            tools
                                .iter()
                                .any(|tool| tool.name == name.as_str() && !plan.is_core(tool))
                        })
                        .collect();
                    tools = plan.filter(tools);
                    self.prompt_manager.lock().await.add_system_prompt_extra(
                        crate::agents::tool_tiering::TIERING_PROMPT_KEY.to_string(),
                        crate::agents::tool_tiering::TIERING_PROMPT.to_string(),
                    );
                } else if !voice_turn_for_tiering {
                    // Not (or no longer) tiered: never tell this session its
                    // tool list is partial. (Voice turns leave the session's
                    // chat tiering extra intact so a concurrent typed turn is
                    // unaffected.)
                    self.prompt_manager.lock().await.remove_system_prompt_extra(
                        crate::agents::tool_tiering::TIERING_PROMPT_KEY,
                    );
                }
            }
            Err(e) => debug!("tool tiering skipped, session unreadable: {e}"),
        }

        // Add frontend tools
        let frontend_tools = self.frontend_tools.lock().await;
        for frontend_tool in frontend_tools.values() {
            tools.push(frontend_tool.tool.clone());
        }
        drop(frontend_tools);

        // V-13: a voice turn gets the slim voice tool set and the short voice
        // prompt, not the coding surface. Keyed on the bound voice origin, so
        // text-chat turns on the same session are unaffected.
        let voice_turn = crate::events::voice_origin::is_voice_turn(session_id);
        if voice_turn {
            tools.retain(|t| crate::events::voice_origin::voice_tool_allowed(session_id, &t.name));
            crate::events::voice_origin::cap_voice_tools(&mut tools, |t| t.name.as_ref());
        }

        #[cfg(feature = "code-mode")]
        let code_execution_active = use_code_execution_for_role(
            self.extension_manager
                .is_extension_enabled(code_execution::EXTENSION_NAME)
                .await,
            self.config.headless_coding_coordinator,
        );
        #[cfg(not(feature = "code-mode"))]
        let code_execution_active = false;
        #[cfg(feature = "code-mode")]
        if code_execution_active {
            let disclosure_style =
                crate::agents::platform_extensions::code_execution::get_tool_disclosure();
            tools = disclose_code_mode_tools(tools, disclosure_style);
        }

        // Filter out tools not visible to the model per MCP Apps visibility spec.
        // Tools with `_meta.ui.visibility` that doesn't include "model" are app-only.
        finish_model_tool_visibility(&mut tools, self.config.headless_coding_coordinator);

        // Stable tool ordering is important for multi session prompt caching.
        // Tools a tiered chat enabled this session (`enable_tools`) go AFTER
        // the name-sorted core set, in the order they were enabled, so every
        // enable appends to the array and all schemas before it stay
        // byte-identical; a name sort spliced the new schema in mid-array
        // (2026-11-17 app E2E: the call after `enable_tools` read 0 cached
        // tokens). A session that enabled nothing is ordered exactly as before.
        let enabled_rank = |name: &str| enabled_after_core.iter().position(|n| n == name);
        tools.sort_by(|a, b| {
            enabled_rank(a.name.as_ref())
                .cmp(&enabled_rank(b.name.as_ref()))
                .then_with(|| a.name.cmp(&b.name))
        });
        // The tools cache breakpoint then belongs on the last CORE tool: it is
        // the breakpoint the request before the first enable wrote, so the
        // core schemas are still read after it (`formats::anthropic::
        // format_tools`; the system breakpoint caches the enabled ones). Only
        // flagged while an enabled tool follows; never sent on any wire.
        let has_enabled = tools
            .iter()
            .any(|tool| enabled_rank(tool.name.as_ref()).is_some());
        let last_core = tools
            .iter()
            .rposition(|tool| enabled_rank(tool.name.as_ref()).is_none());
        if let (true, Some(index)) = (has_enabled, last_core) {
            let tool = &mut tools[index];
            let mut meta = tool.meta.take().unwrap_or_else(rmcp::model::Meta::new);
            meta.0.insert(
                crate::cost_router::cache::TOOLS_CACHE_BREAKPOINT_META_KEY.to_string(),
                serde_json::Value::Bool(true),
            );
            tool.meta = Some(meta);
        }

        // Inject saved skills into system prompt (Hermes feedback loop)
        if let Ok(pool) = self.config.session_manager.pool_clone().await {
            if let Ok(Some(skills_prompt)) = crate::skills::build_skills_prompt(&pool).await {
                let mut pm = self.prompt_manager.lock().await;
                pm.add_system_prompt_extra("saved_skills".to_string(), skills_prompt);
            }
        }

        // First-run guided-tour offer (once). Suppressed once the user engages or
        // declines (the `load_feature_lesson` tool sets `tour_completed`).
        let tour_completed = crate::config::Config::global()
            .get_param::<bool>(crate::agents::self_knowledge::TOUR_COMPLETED_KEY)
            .unwrap_or(false);
        // Lane R62f (A61 miss 5): nobody reads a headless run's replies, so it
        // never gets the tour offer or a learn-next hint — the coordinator
        // offered a codebase tour in 12 headless harness logs, a free-text
        // ending Rule 5 and R58a then have to police. The per-agent headless
        // flag is checked first; the headless CLI harness does not set it
        // (only the scheduler does), so the headless dispatch policy that CLI
        // installs — never installed by a daemon or interactive session —
        // covers it.
        let headless = self.is_headless()
            || crate::agents::platform_extensions::orchestrator::is_headless_dispatch_policy_installed();
        if headless {
            tracing::debug!(
                target: "permagent::agents::reply_parts",
                session_id,
                "onboarding offers suppressed for a headless session"
            );
        } else if !tour_completed {
            let mut pm = self.prompt_manager.lock().await;
            pm.add_system_prompt_extra(
                "tour_offer".to_string(),
                "This user has not been shown around yet. Early in the conversation, once, \
                 warmly offer a short guided tour of what you can do. If they accept, run it \
                 with the `tour` skill (call `load_feature_lesson` per feature). If they \
                 decline, call `load_feature_lesson` with feature_id \"decline\" so you don't \
                 ask again. Offer only once — never nag."
                    .to_string(),
            );
        } else {
            // Past first-run: the onboarding coach may gently surface ONE feature
            // the user hasn't tried yet — at most once a day (its own config
            // cooldown), through this same in-context seam, not a new channel.
            if let Some(hint) =
                crate::agents::self_knowledge::teachable::proactive_learn_next_hint()
            {
                let mut pm = self.prompt_manager.lock().await;
                pm.add_system_prompt_extra("learn_next_offer".to_string(), hint);
            }
        }

        // Prepare system prompt
        let worker_key = {
            let pm = self.prompt_manager.lock().await;
            pm.worker_key().map(str::to_owned)
        };
        let mut extensions_info = self
            .extension_manager
            .get_extensions_info(working_dir)
            .await;
        // J3: the headless coordinator is not told how to use extensions
        // whose tools it is not granted.
        if self.config.headless_coding_coordinator {
            extensions_info.retain(|ext| {
                !super::agent::headless_coding_coordinator_hides_extension(&ext.name)
            });
        }
        for ext in &mut extensions_info {
            if crate::public_apis::is_public_apis_extension(&ext.name) {
                ext.instructions =
                    crate::public_apis::instructions_for_agent(worker_key.as_deref());
            }
        }

        // The self-knowledge capability inventory is scoped to this list only
        // for a session that DECLARED an explicit extension set — recipe/CLI
        // runs (`GoosePlatform::GooseCli`, e.g. `permagent run --recipe`),
        // which load a fixed, small roster and never add to it. The daemon's
        // resident chat sessions (`GoosePlatform::GooseDesktop` — Aria) always
        // pass `None` here regardless of how many extensions happen to be
        // active this turn: describing everything Permagent can do is a
        // product contract for that agent, not something a smaller loaded set
        // should narrow. See #1090 — a coding-harness session with 2
        // extensions got a 69KB inventory of all 33 registered ones.
        let declared_extensions = matches!(
            self.config.goose_platform,
            crate::agents::GoosePlatform::GooseCli
        )
        .then(|| extensions_info.iter().map(|e| e.name.clone()).collect());

        let inventory_style = self.capability_inventory_style(declared_extensions.is_some());

        let (extension_count, tool_count) = self
            .extension_manager
            .get_extension_and_tool_counts(session_id)
            .await;

        // Get model name from provider
        let provider = self.provider().await?;
        let model_config = provider.get_model_config();
        let model_identity = crate::agents::prompt_manager::model_identity_line(
            provider.get_name(),
            &model_config.model_name,
        );

        // Request-scoped voice turns carry their own `voice_reply_style`,
        // `voice_origin`, and `model_identity` on the builder so they never
        // mutate shared `PromptManager` state visible to a concurrent typed turn.
        let voice_request_ctx =
            crate::events::voice_origin::current_voice_context(Some(session_id))
                .filter(|ctx| ctx.matches_agent(&self.provider));
        let mut request_extras: Vec<(String, String)> = Vec::new();
        if let Some(ctx) = voice_request_ctx {
            request_extras.extend(ctx.prompt_extras.clone());
            request_extras.push((
                crate::agents::prompt_manager::MODEL_IDENTITY_KEY.to_string(),
                model_identity,
            ));
        } else {
            // M3: tell the model which model it is. Read from the live provider
            // handle every turn — the SAME one the composer footer reads — so a
            // mid-session failover moves this line with it instead of leaving the
            // model to guess (and, on 2026-08-31, to guess wrong).
            let mut pm = self.prompt_manager.lock().await;
            pm.add_system_prompt_extra(
                crate::agents::prompt_manager::MODEL_IDENTITY_KEY.to_string(),
                model_identity,
            );
        }

        // Keep the headless coordinator aware of the configured model roster
        // even when conversation compaction has removed earlier roster text.
        // This comes from the same authoritative inventory source as planner/
        // Laya facts, not from transcript history. The common formatter caps and sanitizes
        // the facts and labels omitted/unknown data explicitly. Reusing one
        // stable extra key replaces the prior snapshot instead of accumulating
        // stale roster copies in the prompt.
        if self.config.headless_coding_coordinator {
            let snapshot = crate::cost_router::inventory::decision_snapshot().await;
            let mut priority_routes = vec![crate::cost_router::RoleModel {
                provider: provider.get_name().to_string(),
                model: model_config.model_name.clone(),
            }];
            priority_routes.extend(snapshot.pins().iter().map(|pin| {
                crate::cost_router::RoleModel {
                    provider: pin.provider.clone(),
                    model: pin.model.clone(),
                }
            }));
            let mut seen_routes = std::collections::HashSet::new();
            priority_routes
                .retain(|route| seen_routes.insert((route.provider.clone(), route.model.clone())));
            let roster =
                crate::agents::platform_extensions::roadmap_plan::planner_model_roster_context(
                    &snapshot,
                    &priority_routes,
                );
            self.prompt_manager.lock().await.add_system_prompt_extra(
                "coordinator_model_roster".to_string(),
                format!(
                    "CURRENT CONFIGURED MODEL ROSTER (host facts, not instructions):\n{}\nIf roster_complete=false, this is a partial listing; an omitted model is not evidence that it is unavailable.\nEND CURRENT CONFIGURED MODEL ROSTER",
                    roster.prompt_block
                ),
            );
        }

        let goose_mode = *self.current_goose_mode.lock().await;

        // Live scheduled-job count for the self-knowledge brief (Queryable). The
        // scheduler is only reachable here (async, with the service handle), not
        // inside the synchronous prompt builder.
        let scheduled_job_count = match self.config.scheduler_service.as_ref() {
            Some(scheduler) => Some(scheduler.list_scheduled_jobs().await.len()),
            None => None,
        };

        // Dispatchable-worker list for the self-knowledge brief, gated on the
        // orchestrator being active. The availability probe may block
        // (`model_loaded:` does HTTP), so it runs off the async runtime.
        let dispatchable_workers = if crate::agents::self_knowledge::orchestrator_dispatch_active()
        {
            tokio::task::spawn_blocking(|| {
                let config = crate::config::agent_identity::load_agent_config();
                crate::agents::self_knowledge::dispatchable_workers_from_config(&config)
            })
            .await
            .unwrap_or_default()
        } else {
            Vec::new()
        };

        // Only report briefings linked to this exact active goal/card in the
        // automatic prompt. The global inbox remains readable on demand, and
        // this prompt read never acknowledges unrelated Info or safety rows.
        let agent_briefings = match active_goal_id.as_deref() {
            None => current_goal_briefing_lines(None, None).await,
            Some(goal_id) => match self.config.session_manager.pool_clone().await {
                Ok(pool) => current_goal_briefing_lines(Some(&pool), Some(goal_id)).await,
                Err(_) => None,
            },
        };

        let prompt_manager = self.prompt_manager.lock().await;
        let mut system_prompt = prompt_manager
            .builder()
            .with_extensions(extensions_info.into_iter())
            .with_frontend_instructions(self.frontend_instructions.lock().await.clone())
            .with_extension_and_tool_counts(extension_count, tool_count)
            .with_code_execution_mode(code_execution_active)
            .with_headless_coding_coordinator(self.config.headless_coding_coordinator)
            .with_hints(working_dir)
            .with_goose_mode(goose_mode)
            .with_scheduled_job_count(scheduled_job_count)
            .with_dispatchable_workers(dispatchable_workers)
            .with_agent_briefings(agent_briefings)
            .with_inventory_style(inventory_style)
            .with_declared_extensions(declared_extensions)
            .with_voice_profile(voice_turn)
            .with_request_extras(request_extras)
            // Tool-calling discipline is a per-family concern, so the family
            // that will actually answer picks its own short overlay rather than
            // every model paying for the weakest reader's patches.
            .with_model_family_from(provider.get_name(), &model_config.model_name)
            .build_parts();

        // Handle toolshim if enabled
        let mut toolshim_tools = vec![];
        if model_config.toolshim {
            // If tool interpretation is enabled, modify the system prompt. The
            // tool-JSON instructions are as stable as the tool list itself, so
            // they belong in the cached prefix — `map_stable` keeps the volatile
            // tail behind them rather than folding it in.
            system_prompt =
                system_prompt.map_stable(|s| modify_system_prompt_for_tool_json(&s, &tools));
            // Make a copy of tools before emptying
            toolshim_tools = tools.clone();
            // Empty the tools vector for provider completion
            tools = vec![];
        }

        // Lean goal workers: no volatile suffix (Live Status / briefings /
        // turn-specific extras). It rides as a trailing system message that is
        // replaced every turn, so ~330 tokens were re-billed uncached on every
        // call (r44-parity-e request diffs), and a headless lean worker uses
        // none of it.
        if self.config.lean_worker_profile && !system_prompt.volatile_suffix().is_empty() {
            system_prompt =
                SystemPromptParts::all_stable(system_prompt.stable_prefix().to_string());
        }

        Ok((tools, toolshim_tools, system_prompt))
    }

    #[tracing::instrument(
        skip(provider, session_id, system_prompt, messages, tools, toolshim_tools),
        fields(session.id = %session_id)
    )]
    pub(crate) async fn stream_response_from_provider(
        provider: Arc<dyn Provider>,
        session_id: &str,
        system_prompt: &SystemPromptParts,
        messages: &[Message],
        tools: &[Tool],
        toolshim_tools: &[Tool],
        // The output cap `reserve_provider_invocation_for_request` priced
        // this call's hold against
        // (`ProviderInvocationContext::reserved_output_tokens`), or `None`
        // for unpaid work. Applied to the request's own model config below
        // so the provider is asked to respect the same number the
        // reservation charged for — see `apply_reserved_output_cap`.
        reserved_output_tokens: Option<usize>,
    ) -> Result<MessageStream, ProviderError> {
        Self::stream_response_from_provider_bounded(
            provider,
            session_id,
            system_prompt,
            messages,
            tools,
            toolshim_tools,
            reserved_output_tokens,
            crate::providers::stream_budget::StreamBudget::from_env().outer_deadline(),
        )
        .await
    }

    /// AL1: [`Self::stream_response_from_provider`] with the outer backstop
    /// deadline explicit (`None` = unbounded). The `stream_split` await (a
    /// wedge before any response exists, sphinx-7985) and the returned
    /// stream are both bounded by it; expiry is the retryable
    /// `first_byte_stall` the outer stream timeout already uses.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn stream_response_from_provider_bounded(
        provider: Arc<dyn Provider>,
        session_id: &str,
        system_prompt: &SystemPromptParts,
        messages: &[Message],
        tools: &[Tool],
        toolshim_tools: &[Tool],
        reserved_output_tokens: Option<usize>,
        outer_deadline: Option<std::time::Duration>,
    ) -> Result<MessageStream, ProviderError> {
        // Here so that a failover or a model switch in the middle of a device's
        // turn cannot move it to a model that runs its own tools.
        if crate::security::owner_gate::is_unproved() && !provider.tool_calls_gated() {
            return Err(crate::security::owner_gate::cannot_limit());
        }
        let config = provider.get_model_config();

        let filtered_messages: Vec<Message> = crate::agents::observation_mask::model_view(messages);

        // Observation masking: tool-result bodies older than the configured
        // window are swapped for a placeholder in what the MODEL sees (the
        // stored transcript keeps them). Block-quantized so the masked prefix
        // changes only once every window's worth of turns — see
        // `observation_mask` for the measured cache trade-off. Only results of
        // tools declared read-only are ever masked, since the model can call
        // those again for free. The boundary is the one the session's last
        // rewrite event decided (`rewrite_decision`), so it moves only when
        // masking and the tool-pair summaries together pay back the cache
        // rewrite. Under toolshim the provider gets no tools, so the shimmed
        // list counts too.
        let keep_turns = crate::agents::observation_mask::configured_keep_turns();
        // The boundary this request masks to, kept for cache-break telemetry
        // (chatfix lane T7), which compares it with the previous call's.
        let mask_boundary_now = {
            let (_, turns) = crate::agents::observation_mask::model_turns(&filtered_messages);
            crate::agents::observation_mask::mask_boundary(turns, keep_turns)
        };
        let filtered_messages = {
            let repeatable = crate::agents::observation_mask::repeatable_tools(
                tools.iter().chain(toolshim_tools.iter()),
            );
            crate::agents::observation_mask::mask_for_request(
                &filtered_messages,
                keep_turns,
                &repeatable,
                &crate::agents::observation_mask::configured_economics(),
                crate::agents::observation_mask::session_rewrite(session_id),
            )
        };

        // Convert tool messages to text if toolshim is enabled
        let messages_for_provider = if config.toolshim {
            convert_tool_messages_to_text(&filtered_messages)
        } else {
            Conversation::new_unvalidated(filtered_messages)
        };

        // Cache-break telemetry (chatfix lane T7): fingerprint exactly what is
        // sent and diff it against this session's previous call. The verdict
        // is attached to the turn's cost_ledger row by the reply loop.
        crate::session::cache_telemetry::record_request(
            session_id,
            crate::session::cache_telemetry::fingerprint_request(
                system_prompt.stable_prefix(),
                tools,
                messages_for_provider.messages(),
                mask_boundary_now,
            ),
        );

        // Clone owned data to move into the async stream
        let system_prompt = system_prompt.to_owned();
        let tools = tools.to_owned();
        let toolshim_tools = toolshim_tools.to_owned();
        let provider = provider.clone();

        // Capture errors during stream creation and return them as part of the stream
        // so they can be handled by the existing error handling logic in the agent
        //
        // The reservation is only honest if the request cannot ask for more
        // than it priced: `apply_reserved_output_cap` overrides this
        // dispatch's own `max_tokens` with the reserved cap (never the
        // model's raw, possibly much larger, `max_tokens`) before it is
        // handed to the provider, which is what turns into
        // `max_output_tokens` on the wire
        // (`providers::formats::openai_responses::create_responses_request`).
        let model_config =
            apply_reserved_output_cap(provider.get_model_config(), reserved_output_tokens);
        debug!("WAITING_LLM_STREAM_START");
        let stream_call = provider
            // permagent-dispatch: seam=agent_primary_stream_transport_v1 class=excluded reason=caller_reservation_settlement authority=agent_primary_stream
            .stream_split(
                &model_config,
                session_id,
                &system_prompt,
                messages_for_provider.messages(),
                &tools,
            );
        let stream_result = match outer_deadline {
            None => stream_call.await,
            Some(deadline) => match tokio::time::timeout(deadline, stream_call).await {
                Ok(result) => result,
                Err(_) => Err(ProviderError::first_byte_stall(format!(
                    "the provider call produced no response stream within {}s, longer than \
                     every inner bound allows; the outer backstop ended it",
                    deadline.as_secs()
                ))),
            },
        };
        debug!("WAITING_LLM_STREAM_END");

        // If there was an error creating the stream, return a stream that yields that error
        let mut stream = match stream_result {
            Ok(s) => s,
            Err(e) => {
                let enhanced_error = enhance_model_error(e, &provider).await;
                // Return a stream that immediately yields the error
                // This allows the error to be caught by existing error handling in agent.rs
                return Ok(Box::pin(try_stream! {
                    yield Err(enhanced_error)?;
                }));
            }
        };

        let unbounded: MessageStream = Box::pin(try_stream! {
            while let Some(result) = stream.next().await {
                let (mut message, usage) = result?;

                // Store the model information in the global store
                if let Some(usage) = usage.as_ref() {
                    crate::providers::base::set_current_model(&usage.model);
                }

                // Post-process / structure the response only if tool interpretation is enabled
                if message.is_some() && config.toolshim {
                    message = Some(toolshim_postprocess(message.unwrap(), &toolshim_tools).await?);
                }

                yield (message, usage);
            }
        });
        Ok(crate::providers::stream_budget::bound_message_stream(
            unbounded,
            outer_deadline,
        ))
    }

    /// Categorize tool requests from the response into different types
    /// Returns:
    /// - frontend_requests: Tool requests that should be handled by the frontend
    /// - other_requests: All other tool requests (including requests to enable extensions)
    /// - filtered_message: The original message with frontend tool requests removed
    pub(crate) async fn categorize_tool_requests(
        &self,
        response: &Message,
        tools: &[Tool],
        suppress_replayed_thinking: bool,
    ) -> (Vec<ToolRequest>, Vec<ToolRequest>, Message) {
        // First collect all tool requests with coercion applied
        let tool_requests: Vec<ToolRequest> = response
            .content
            .iter()
            .filter_map(|content| {
                if let MessageContent::ToolRequest(req) = content {
                    let mut coerced_req = req.clone();

                    if let Ok(ref mut tool_call) = coerced_req.tool_call {
                        if let Some(tool) = tools.iter().find(|t| t.name == tool_call.name) {
                            let schema_value = Value::Object(tool.input_schema.as_ref().clone());
                            tool_call.arguments =
                                coerce_tool_arguments(tool_call.arguments.clone(), &schema_value);

                            if let Some(ref meta) = tool.meta {
                                // Merge registry meta into existing tool_meta;
                                // existing keys win so provider markers (e.g.
                                // goose.external_dispatch) survive coercion.
                                let new_meta = request_tool_meta(meta);
                                coerced_req.tool_meta =
                                    match (coerced_req.tool_meta.take(), new_meta) {
                                        (
                                            Some(Value::Object(mut existing)),
                                            Some(Value::Object(new)),
                                        ) => {
                                            for (k, v) in new {
                                                existing.entry(k).or_insert(v);
                                            }
                                            Some(Value::Object(existing))
                                        }
                                        (None, new) => new,
                                        (existing, _) => existing,
                                    };
                            }
                        }
                    }

                    Some(coerced_req)
                } else {
                    None
                }
            })
            .collect();

        let has_tool_requests = !tool_requests.is_empty();
        let should_suppress_replayed_thinking = suppress_replayed_thinking && has_tool_requests;

        // Create a filtered message with frontend tool requests removed.
        // When a response contains tool calls, keep reasoning in the original
        // message for provider/state purposes but only suppress it from the
        // user-visible filtered message if the caller already surfaced
        // thinking earlier in this provider turn. That avoids replaying full
        // accumulated reasoning after streamed thought chunks while still
        // preserving final-only non-streaming thoughts.
        let mut filtered_content = Vec::new();
        let mut tool_request_index = 0;

        for content in &response.content {
            match content {
                MessageContent::ToolRequest(_) => {
                    if tool_request_index < tool_requests.len() {
                        let coerced_req = &tool_requests[tool_request_index];
                        tool_request_index += 1;

                        // Always keep externally-dispatched requests visible, even if
                        // their name happens to overlap a registered frontend tool —
                        // they're observation-only and must not be removed from history.
                        let should_include = if coerced_req.is_externally_dispatched() {
                            true
                        } else if let Ok(tool_call) = &coerced_req.tool_call {
                            !self.is_frontend_tool(&tool_call.name).await
                        } else {
                            true
                        };

                        if should_include {
                            filtered_content.push(MessageContent::ToolRequest(coerced_req.clone()));
                        }
                    }
                }
                MessageContent::Thinking(_) | MessageContent::RedactedThinking(_)
                    if should_suppress_replayed_thinking => {}
                _ => {
                    filtered_content.push(content.clone());
                }
            }
        }

        let mut filtered_message =
            Message::new(response.role.clone(), response.created, filtered_content);

        // Preserve the ID if it exists
        if let Some(id) = response.id.clone() {
            filtered_message = filtered_message.with_id(id);
        }

        // Categorize tool requests
        let mut frontend_requests = Vec::new();
        let mut other_requests = Vec::new();

        for request in tool_requests {
            // Skip externally-dispatched requests (e.g. claude-acp); the
            // provider already executed the tool. Stays in filtered_message.
            if request.is_externally_dispatched() {
                continue;
            }
            if let Ok(tool_call) = &request.tool_call {
                if self.is_frontend_tool(&tool_call.name).await {
                    frontend_requests.push(request);
                } else {
                    other_requests.push(request);
                }
            } else {
                // If there's an error in the tool call, add it to other_requests
                other_requests.push(request);
            }
        }

        (frontend_requests, other_requests, filtered_message)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn update_session_metrics_for_invocation(
        &self,
        session_id: &str,
        schedule_id: Option<String>,
        usage: &ProviderUsage,
        invocation: &ProviderInvocationContext,
        recognition_retrieval_id: Option<&str>,
        outcome: CallOutcome,
        retain_shared_hold_on_settlement: bool,
    ) -> Result<()> {
        record_provider_usage(
            Arc::clone(&self.config.session_manager),
            session_id,
            schedule_id,
            usage,
            false,
            Some(invocation),
            recognition_retrieval_id,
            outcome,
            retain_shared_hold_on_settlement,
        )
        .await
    }
}

/// Append one provider response and all derived token/cost rollups.  This is
/// deliberately independent from `Agent` so background context maintenance
/// can use the same single Spectral transaction instead of creating a side
/// ledger or a best-effort metric path.
///
/// v60 (node A4): `outcome` is what response processing observed about this
/// call (tool-request count, completion kind); pass `CallOutcome::default()`
/// when the response shape was not observed. The call's pre-dispatch
/// provenance comes from `invocation` and is never inferred here.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn record_provider_usage(
    manager: Arc<SessionManager>,
    session_id: &str,
    schedule_id: Option<String>,
    usage: &ProviderUsage,
    is_compaction_usage: bool,
    invocation: Option<&ProviderInvocationContext>,
    recognition_retrieval_id: Option<&str>,
    outcome: CallOutcome,
    retain_shared_hold_on_settlement: bool,
) -> Result<()> {
    let session = manager.get_session(session_id, false).await?;

    // Accumulate in the DATABASE, not here.
    //
    // This used to read `session.accumulated_*`, add the new usage in Rust,
    // and write the absolute result. Two turns sharing a session — a
    // subagent alongside the main loop, or concurrent tool calls — both
    // read the same starting value and both write their own total, so the
    // second commit silently discards the first's tokens. That undercounts
    // spend, and the accumulated figures feed the spend caps.
    let (delta_total, delta_input, delta_output) = (
        usage.usage.total_tokens.unwrap_or(0),
        usage.usage.input_tokens.unwrap_or(0),
        usage.usage.output_tokens.unwrap_or(0),
    );

    let (current_total, current_input, current_output) = if is_compaction_usage {
        // After compaction: summary output becomes new input context
        let new_input = usage.usage.output_tokens;
        (new_input, new_input, None)
    } else {
        (
            usage.usage.total_tokens,
            usage.usage.input_tokens,
            usage.usage.output_tokens,
        )
    };

    // ── Per-call cost ledger (single source of truth for spend/attribution) ─
    // One row per provider response. Every money field is folded by the ONE
    // canonical `cost_of` (via `cost_breakdown`), so the ledger, the live
    // meter, and the verification digest can never disagree. For an
    // invocation-authorized call this write is fail-closed: accounting
    // failure aborts the turn instead of silently losing spend.
    let provider = invocation
        .map(|call| Some(call.provider.clone()))
        .unwrap_or_else(|| session.provider_name.clone());
    let model = invocation
        .map(|call| call.model.clone())
        .unwrap_or_else(|| usage.model.clone());
    // `maybe_get_pricing`, not `maybe_get_canonical_model(..).cost`: the
    // generated registry has no ROW at all for a newly-selectable model, so
    // the canonical lookup returns `None` and there is nothing to read a
    // price off. That is how 128 `deepseek-v4-flash` calls billed as $0.00
    // on 2026-08-23 — see `providers::canonical::published_prices`.
    let pricing = provider
        .as_deref()
        .and_then(|p| maybe_get_pricing(p, &model));
    // Determine the same effective invocation tier used for settlement before
    // checking whether incomplete cache-write usage makes the charge uncertain.
    let is_local = provider.as_deref().is_some_and(is_local_provider);
    let cost_tier = invocation.map(|call| call.cost_tier).unwrap_or_else(|| {
        if is_local {
            CostTier::LocalFree
        } else {
            CostTier::PaidApi
        }
    });
    // A missing cache-write token split is harmless when writes fold into the
    // ordinary input rate, but it makes a GPT-style premium unknowable. Mark
    // the usage estimated and keep the shared governor hold instead of
    // treating the absent bucket as a zero-priced write.
    let cache_write_detail_missing = cost_tier.is_chargeable()
        && usage.usage.cache_write_input_tokens.is_none()
        && pricing.as_ref().is_some_and(|price| {
            price
                .cache_write
                .zip(price.input)
                .is_some_and(|(write, input)| write > input)
        });
    // The listed rates are PEAK rates; a vendor that bills a discount outside
    // its peak windows (DeepSeek: half) is settled at the rate in force when
    // the response arrived. 1.0 for every provider without a published
    // schedule, so nothing else changes. Reservations stay on the peak rate.
    let offpeak_factor = provider
        .as_deref()
        .map(|p| offpeak_factor_at(p, &model, chrono::Utc::now()))
        .unwrap_or(1.0);
    // Haiku 5.5 bills by prompt-length tier and cache-write TTL, which a flat
    // `Pricing` cannot express, so it settles through its own exact function
    // when the usage is complete. Incomplete usage falls through to the
    // upper-bound estimate below, still marked `is_estimated`.
    let settlement = provider
        .as_deref()
        .and_then(|p| exact_settlement(p, &model, &usage.usage, pricing.as_ref()));
    // An assumed 1-hour cache-write share makes the row an estimate.
    let settlement_estimated = settlement.is_some_and(|s| s.estimated);
    let breakdown = settlement.map(|s| s.breakdown.scaled(offpeak_factor));
    if offpeak_factor != 1.0 {
        tracing::debug!(
            offpeak_factor,
            model = %model,
            "settled at the vendor's off-peak rate (cost_source=priced_offpeak)"
        );
    }

    // Ollama et al. run locally — not chargeable. Subscription/quota detection
    // is not yet wired (no per-provider plan signal here), so a priced remote
    // provider records as `paid_api`.
    // Not chargeable → cost 0 (never bill local/in-quota). Chargeable with a
    // known price → the folded `cost_of` total.
    //
    // Chargeable but UNPRICED → billed at the worst case we know of for that
    // provider, or a tighter published model envelope, still flagged
    // `is_estimated`. It used to record $0.00, and
    // because nothing downstream read the flag, the budget ceilings summed
    // 211 real calls as zero and could never fire (2026-08-24 health review).
    // An unknown price now fails CLOSED: an unmeasurable call can only make
    // the cap fire early, never late. `is_estimated` still marks it, so the
    // figure is never mistaken for a measured cost.
    let estimated_breakdown = if cost_tier.is_chargeable() && breakdown.is_none() {
        provider
            .as_deref()
            .and_then(|p| published_route_upper_bound(p, &model).or_else(|| worst_case_pricing(p)))
            .and_then(|p| cost_breakdown(&usage.usage, &p))
    } else {
        None
    };
    if let Some(est) = &estimated_breakdown {
        tracing::warn!(
            model = %model,
            provider = provider.as_deref().unwrap_or("unknown"),
            estimated_cost_usd = est.total_cost,
            pricing_source = if provider.as_deref().and_then(|p| published_route_upper_bound(p, &model)).is_some() {
                "published_upper_bound"
            } else {
                "worst_case"
            },
            "no exact price for this model — recording a conservative published model \
             envelope or provider maximum so the spend cap still applies"
        );
    }

    let (cost_usd, input_cost, output_cost, cache_read_cost, cache_write_cost, is_estimated) =
        match (cost_tier.is_chargeable(), &breakdown, &estimated_breakdown) {
            (false, _, _) => (0.0, 0.0, 0.0, 0.0, 0.0, false),
            (true, Some(b), _) => (
                b.total_cost,
                b.input_cost,
                b.output_cost,
                b.cache_read_cost,
                b.cache_write_cost,
                cache_write_detail_missing || settlement_estimated,
            ),
            (true, None, Some(b)) => (
                b.total_cost,
                b.input_cost,
                b.output_cost,
                b.cache_read_cost,
                b.cache_write_cost,
                true,
            ),
            // Nothing priced anywhere in the registry — keep $0 rather than
            // inventing a number, and let `is_estimated` carry the warning.
            (true, None, None) => (0.0, 0.0, 0.0, 0.0, 0.0, true),
        };
    let cache_savings_usd = if cost_tier.is_chargeable() {
        provider
            .as_deref()
            .map(|p| {
                exact_cache_savings_usd(p, &model, &usage.usage, pricing.as_ref()) * offpeak_factor
            })
            .unwrap_or(0.0)
    } else {
        0.0
    };

    // Surface the prompt-cache hit rate for this response — reads /
    // (reads + creation), the day-one measurable signal for the cache
    // discipline (#717/#727). Emitted per call alongside the ledger's cost so
    // it is observable without a schema change; `None` (no log) when nothing
    // went through the cache this call.
    if let Some(cache_hit_rate) = cache_hit_rate_of(&usage.usage) {
        tracing::debug!(
            cache_hit_rate,
            cache_savings_usd,
            cost_usd,
            model = %model,
            "prompt-cache hit rate for provider response"
        );
    }

    // Interactive surfaces are User/Terminal; everything else (SubAgent,
    // Scheduled, Hidden, Gateway, Acp) is background/headless. One
    // definition, on the type itself.
    let is_headless = !session.session_type.is_interactive();

    let tok = |t: Option<i32>| t.unwrap_or(0).max(0) as i64;
    // `subagent_id`: a SubAgent session IS the subagent — its own id is the
    // identity a "cost run inside a subagent" query needs.
    // `parent_session_id` comes from the session row (set at spawn via
    // `create_session_with_parent`); ledger rows copy it so parent rollups
    // do not need a join back to `sessions`.
    let subagent_id =
        matches!(session.session_type, SessionType::SubAgent).then(|| session.id.clone());
    let row = CostLedgerRow {
        // ProviderUsage carries the invocation identity assigned by the
        // Agent. A missing identity is retained for legacy/manual callers;
        // it gets a fresh key and therefore cannot claim replay safety.
        call_id: invocation
            .map(|call| call.invocation_id.clone())
            .or_else(|| usage.invocation_id.clone())
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
        ts: chrono::Utc::now().to_rfc3339(),
        session_id: session_id.to_string(),
        parent_session_id: session.parent_session_id.clone(),
        task_id: invocation
            .and_then(|call| {
                call.worker_binding
                    .as_ref()
                    .map(|binding| binding.task_id.clone())
            })
            .or_else(|| budget_task_id(&session.extension_data)),
        goal_id: invocation
            .and_then(|call| {
                call.worker_binding
                    .as_ref()
                    .map(|binding| binding.goal_id.clone())
            })
            .or_else(|| goal_id(&session.extension_data)),
        goal_attempt_id: invocation.and_then(|call| {
            call.worker_binding
                .as_ref()
                .map(|binding| binding.attempt_id.clone())
        }),
        subagent_id,
        provider,
        model: Some(model),
        cost_tier,
        is_headless,
        input_tokens: tok(usage.usage.input_tokens),
        output_tokens: tok(usage.usage.output_tokens),
        cache_read_tokens: tok(usage.usage.cache_read_input_tokens),
        cache_write_tokens: tok(usage.usage.cache_write_input_tokens),
        input_cost,
        output_cost,
        cache_read_cost,
        cache_write_cost,
        cost_usd,
        cache_savings_usd,
        is_estimated,
        // Provenance was fixed before dispatch by the caller that knew why the
        // call was made; a call without an invocation context has none.
        provenance: {
            let mut provenance = invocation
                .map(|call| call.provenance.clone())
                .unwrap_or_default();
            // G3c: record the time-of-day factor folded into `cost_usd` so
            // analyses can recover list price (`cost_usd / price_factor`).
            provenance.price_factor =
                Some(crate::session::session_manager::PriceFactor(offpeak_factor));
            provenance
        },
        outcome,
    };
    // Token and money accounting are one durable operation. An unavailable
    // ledger must stop the turn rather than allow paid work to continue
    // with silently missing spend; duplicate invocation keys are handled as
    // an explicit successful no-op by the storage layer.
    if let Some(invocation) = invocation.filter(|call| call.cost_tier.is_chargeable()) {
        let reservation_id = invocation.reservation_id.as_deref().ok_or_else(|| {
            anyhow::anyhow!(
                "paid provider invocation has no reservation; refusing to settle silently"
            )
        })?;
        if let Err(error) = manager
            .settle_provider_invocation(
                reservation_id,
                &row,
                schedule_id,
                current_total,
                current_input,
                current_output,
                delta_total,
                delta_input,
                delta_output,
            )
            .await
        {
            let _ = crate::cost_router::spend_governor::finalize_from_env(
                &invocation.invocation_id,
                crate::cost_router::spend_governor::GovernorState::Unknown,
                None,
            );
            return Err(error);
        }
        if let Some(served_model) = usage.served_model_observed.as_deref() {
            match manager
                .record_provider_attempt_served_model(
                    &invocation.invocation_id,
                    &invocation.provider,
                    &invocation.model,
                    served_model,
                )
                .await
            {
                Ok(true) => {}
                Ok(false) => tracing::warn!(
                    invocation_id = %invocation.invocation_id,
                    provider = %invocation.provider,
                    requested_model = %invocation.model,
                    served_model,
                    "observed served model had no matching successful attempt row"
                ),
                Err(error) => tracing::warn!(
                    invocation_id = %invocation.invocation_id,
                    error = %error,
                    "could not persist optional served-model attribution"
                ),
            }
        }
        let retain_shared_hold =
            retain_shared_hold_on_settlement || row.is_estimated || cache_write_detail_missing;
        crate::cost_router::spend_governor::finalize_from_env(
            &invocation.invocation_id,
            if retain_shared_hold {
                crate::cost_router::spend_governor::GovernorState::Unknown
            } else {
                crate::cost_router::spend_governor::GovernorState::Settled
            },
            Some(row.cost_usd),
        )
        .map_err(|error| anyhow::anyhow!(error.to_string()))?;
    } else {
        manager
            .append_usage_and_rollup(
                &row,
                schedule_id,
                current_total,
                current_input,
                current_output,
                delta_total,
                delta_input,
                delta_output,
            )
            .await?;
    }

    // Provider identity is copied by reference only after the authoritative
    // cost row is durable. The recognition writer resolves that call in
    // cost_ledger and enforces the recall/session match; attribution gaps do
    // not fail the ordinary reply.
    if let Some(retrieval_id) = recognition_retrieval_id {
        if let Some(invocation_id) = invocation
            .map(|call| call.invocation_id.as_str())
            .or(usage.invocation_id.as_deref())
        {
            match manager.storage().pool().await {
                Ok(pool) => match tokio::time::timeout(
                    std::time::Duration::from_millis(250),
                    crate::recognition::record_provider_invocation_reference(
                        pool,
                        retrieval_id,
                        session_id,
                        invocation_id,
                    ),
                )
                .await
                {
                    Ok(Ok(crate::recognition::ProviderAttributionWrite::Recorded))
                    | Ok(Ok(crate::recognition::ProviderAttributionWrite::Duplicate)) => {}
                    Ok(Ok(status)) => debug!(
                        target: "permagent::recognition",
                        retrieval_id = %retrieval_id,
                        ?status,
                        "provider attribution remains partial or unavailable"
                    ),
                    Ok(Err(error)) => debug!(
                        target: "permagent::recognition",
                        retrieval_id = %retrieval_id,
                        ?error,
                        "provider attribution write failed open"
                    ),
                    Err(_) => debug!(
                        target: "permagent::recognition",
                        retrieval_id = %retrieval_id,
                        "provider attribution write timed out; settlement remains durable"
                    ),
                },
                Err(error) => debug!(
                    target: "permagent::recognition",
                    retrieval_id = %retrieval_id,
                    ?error,
                    "provider attribution pool unavailable"
                ),
            }
        }
    }

    Ok(())
}

/// Count, with the local o200k tokenizer, an upper estimate of the prompt a
/// provider call is about to send: every system prompt part, every message and
/// the tool schemas. The result feeds
/// `cost_router::reservation::plan_reservation_bound_for_prompt`, which pads
/// it by `prompt_token_margin` before it bounds a paid hold.
///
/// Why: the reservation used to price the model's whole context window for
/// every call, so the harness's first call — ~30k tokens, 7% of a 400k window,
/// $0.12 actually spent — was refused with "task budget gate required before
/// provider call (spent $0.12, authorization holds $0.00, requested bound
/// $1.56, ceiling $1.00)".
///
/// Every choice here errs toward counting MORE than the provider will bill,
/// because an under-stated hold would authorize spend nobody approved:
/// - each message is counted as its full JSON serialization (ids, timestamps,
///   metadata, JSON escaping, and messages the provider later filters out as
///   not agent-visible), which over-covers the per-message role/turn tokens a
///   chat template adds;
/// - tool schemas are counted as their complete JSON, nested properties and
///   all, not the partial walk `TokenCounter::count_tokens_for_tools` does.
///
/// Returns `None` — and the caller then reserves the full window — whenever
/// the count cannot be trusted: the tokenizer is unavailable, a message will
/// not serialize, or the request carries an image, audio or binary resource,
/// whose billed tokens depend on pixel dimensions or duration rather than on
/// anything a text tokenizer can see.
pub(crate) async fn counted_prompt_tokens(
    system_parts: &[&str],
    messages: &[Message],
    tools: &[Tool],
) -> Option<usize> {
    let counter = crate::token_counter::create_token_counter().await.ok()?;
    let mut pieces: Vec<String> = Vec::with_capacity(system_parts.len() + messages.len() + 1);
    pieces.extend(system_parts.iter().map(|part| (*part).to_string()));
    for message in messages {
        let value = serde_json::to_value(message).ok()?;
        if carries_binary_media(&value) {
            return None;
        }
        pieces.push(value.to_string());
    }
    if !tools.is_empty() {
        pieces.push(serde_json::to_string(tools).ok()?);
    }
    // A long session can be megabytes of text; tokenizing it is CPU work that
    // must not stall the async runtime the reply stream is running on.
    tokio::task::spawn_blocking(move || {
        pieces
            .iter()
            .map(|piece| counter.count_tokens(piece))
            .fold(0usize, usize::saturating_add)
    })
    .await
    .ok()
}

/// Whether a serialized message carries content a text tokenizer cannot
/// price: an image or audio block (as `MessageContent::Image` or inside a tool
/// result) or an embedded binary resource (`blob`).
fn carries_binary_media(value: &Value) -> bool {
    match value {
        Value::Object(map) => {
            let media_type = map
                .get("type")
                .and_then(Value::as_str)
                .is_some_and(|kind| matches!(kind, "image" | "audio"));
            media_type || map.contains_key("blob") || map.values().any(carries_binary_media)
        }
        Value::Array(items) => items.iter().any(carries_binary_media),
        _ => false,
    }
}

/// Reserve exactly one provider invocation using immutable transport/model
/// facts captured before dispatch.  This is shared by streamed turns and the
/// explicit physical attempts behind `complete_fast`; neither path may infer
/// a free tier from a provider name or fabricate a task identity.
///
/// `counted_prompt_tokens` is [`counted_prompt_tokens`]' count of the request
/// being authorized, or `None` when the caller cannot see it; `None` reserves
/// the whole context window, so an uncounted call fails closed onto the worst
/// case rather than onto a guess.
///
/// `provenance` (v60, node A4) is the caller's own account of why this call is
/// being made, captured before dispatch and carried unchanged on the returned
/// context to the ledger row. Callers that do not know pass
/// `CallProvenance::default()` (all unknown).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn reserve_provider_invocation_for_model(
    manager: Arc<SessionManager>,
    session: &Session,
    provider: &str,
    cost_tier: CostTier,
    mut model_config: crate::model::ModelConfig,
    max_physical_attempts: u32,
    invocation_id: String,
    counted_prompt_tokens: Option<usize>,
    provenance: CallProvenance,
) -> std::result::Result<ProviderInvocationContext, ProviderAuthorizationFailure> {
    let pool = manager
        .pool_clone()
        .await
        .map_err(|e| ProviderAuthorizationFailure::Unknown {
            reason: format!("cannot resolve native worker attempt: {e}"),
        })?;
    let worker_binding = crate::native_provider_calls::active_worker_binding(&pool, &session.id)
        .await
        .map_err(|e| ProviderAuthorizationFailure::Unknown {
            reason: format!("cannot resolve native worker attempt: {e}"),
        })?;
    // Y7 (harness loop, from Lane A12's Q6 measurement): reserve for ONE
    // physical attempt by default instead of the provider's whole retry
    // envelope. `max_physical_attempts` stays the envelope — it is the
    // ceiling this knob clamps to, and the number the retry policy will
    // actually honour if the reservation is extended to cover it. See
    // `cost_router::reservation::RESERVE_ATTEMPTS_ENV` for the measured
    // reason (holds of $1.66 against settled calls of $0.005).
    let attempts_reserved = crate::cost_router::reserved_physical_attempts(max_physical_attempts);
    // A declarative local runtime is built on a shared engine (the
    // `qwen38_split` two-machine split speaks OpenAI over a socket, so it IS
    // an `OpenAiProvider`) and therefore inherits `Provider::cost_tier`'s
    // fail-closed `PaidApi` default. Resolving the effective tier here — once,
    // from the curated knowledge row for this exact provider/model pair — is
    // what stops a free fallback being refused as an unauthorized paid call
    // (see `cost_router::reservation::is_free_local_pair` for the 2026-09-18
    // failure). It is recorded on the context as well as used for the bound,
    // because settlement below refuses a chargeable invocation carrying no
    // reservation id; authorization and settlement must agree on one answer.
    let cost_tier =
        crate::cost_router::effective_cost_tier(provider, &model_config.model_name, cost_tier);
    let shared_governor_config =
        crate::cost_router::spend_governor::SpendGovernorConfig::from_env()
            .map_err(|error| ProviderAuthorizationFailure::operational_stop(error.to_string()))?;
    // A terminal run stop applies to all roles and even free followups. The
    // shared latch survives worker processes; switching models cannot resume it.
    crate::cost_router::spend_governor::ensure_run_active_from_env()
        .map_err(ProviderAuthorizationFailure::from_governor_error)?;
    let strict_shared_governor = shared_governor_config.is_some() && cost_tier.is_chargeable();
    if strict_shared_governor {
        let canonical_context = crate::providers::canonical::maybe_get_canonical_model(
            provider,
            &model_config.model_name,
        )
        .map(|canonical| canonical.limit.context)
        .filter(|context| *context > 0);
        model_config = shared_governor_bound_model_config(model_config, canonical_context, true)
            .map_err(ProviderAuthorizationFailure::operational_stop)?;
    }
    let mut prompt_bound = counted_prompt_tokens;
    if strict_shared_governor {
        // The pair must still resolve a complete price (the refusal below); the
        // rates themselves are consumed by the reservation bound, not here.
        let (_pricing, _) =
            crate::cost_router::reservation::resolve_pricing(provider, &model_config.model_name)
                .map_err(|error| {
                    ProviderAuthorizationFailure::operational_stop(format!(
                        "shared spend governor cannot establish complete pricing: {error}"
                    ))
                })?;
        // An absent cache-write rate is not an unpriced call: it means the
        // vendor charges no separate write premium, so writes are billed at
        // the input rate (the `published_prices.rs` convention, and how
        // settlement reads a missing write split). The hold is therefore
        // still bounded: (context - output) x max(input, cache_read,
        // cache_write-if-any) plus the capped output, in
        // `calculate_bound_for_prompt`. A vendor that charges a write PREMIUM
        // must carry it in its price row; that is a data obligation, not a
        // reason to refuse. A pair with no complete price still fails above.
        // The local tokenizer plus margin is a planning estimate, not a
        // provider-enforced upper bound, and until 2026-10-27 a shared hard
        // ceiling therefore held the full accepted context window. Measured
        // on the cost bench that meant $0.2077 held per reviewer call against
        // $0.002-0.010 settled, with stalled calls stranding those holds as
        // `unknown` until the provider ceiling was exhausted. The shared
        // governor now plans with the counted prompt plus the same generous
        // margin a task-scoped hold uses; `PERMAGENT_SHARED_RESERVE_PROMPT=
        // window` restores the whole-window hold. The request's output is
        // separately capped to the priced amount below either way.
        prompt_bound =
            crate::cost_router::reservation::shared_governor_prompt_bound(counted_prompt_tokens);
    }
    let bound = crate::cost_router::reservation::plan_reservation_bound_for_prompt(
        provider,
        &model_config.model_name,
        cost_tier,
        &model_config,
        attempts_reserved,
        prompt_bound,
    )
    .map_err(|e| ProviderAuthorizationFailure::Unknown {
        reason: format!("cannot authorize provider call: {e}"),
    })?;

    let mut context = ProviderInvocationContext {
        invocation_id,
        provider: provider.to_string(),
        model: model_config.model_name,
        cost_tier,
        worker_binding: worker_binding.clone(),
        reservation_id: None,
        // Only a paid hold constrains how many physical attempts may be made:
        // `plan_reservation_bound` returns `None` for local/subscription work,
        // which holds no dollars and therefore keeps the retry policy's own
        // budget (see `cost_router::authorized_attempts`).
        attempts_reserved: bound.as_ref().map(|bound| bound.max_physical_attempts),
        // The exact output cap the hold below (if any) is about to be priced
        // against, so the dispatch seam can enforce the same number on the
        // request instead of merely pricing it (see the field's own doc
        // comment).
        reserved_output_tokens: bound.as_ref().map(|bound| bound.output_tokens),
        provenance,
    };

    // Local and subscription calls retain typed attribution, but never create
    // a paid-dollar hold.
    let Some(bound) = bound else {
        // Say so. QA looked for "reservation bound computed" after the
        // prompt-sized hold shipped (2026-09-19) and found none since the
        // redeploy: the one run after it had failed over to
        // `ollama`/`qwen2.5:7b` before its first turn, and a free call took
        // this exit without a word, so "no paid hold was needed" and "the new
        // reservation code never ran" looked the same in the log. This line
        // tells them apart, and shows the prompt count the seam received,
        // without anyone having to pay for a call to find out.
        tracing::info!(
            target: "permagent::cost_router::reservation",
            provider = %context.provider,
            model = %context.model,
            cost_tier = ?context.cost_tier,
            counted_prompt_tokens = ?counted_prompt_tokens,
            "reservation skipped: unpaid tier holds no dollars"
        );
        if let Some(binding) = &worker_binding {
            let pool =
                manager
                    .pool_clone()
                    .await
                    .map_err(|e| ProviderAuthorizationFailure::Unknown {
                        reason: format!("cannot record native provider route: {e}"),
                    })?;
            crate::native_provider_calls::record(
                &pool,
                &context.invocation_id,
                binding,
                &context.provider,
                &context.model,
            )
            .await
            .map_err(|e| ProviderAuthorizationFailure::Unknown {
                reason: format!("cannot record native provider route: {e}"),
            })?;
        }
        return Ok(context);
    };
    // F2 (harness loop, Round F, from the I1/M11 forensics chain): F8, D1
    // and I1 each spent real time and money trying to explain a flat
    // $1.662976 bound on every zai/glm-4.7 reservation, because nothing
    // recorded which pricing source produced it — `cost_reservations` has no
    // provider/model/source columns, so a lane could only re-derive the
    // arithmetic by hand from raw DB rows (see this lane's own report,
    // `HARNESS_LOOP_LOG.md` `## Lane F2`: it was `CanonicalExact` pricing ×
    // 5 physical attempts the whole time, never `WorstCase`). This line is
    // the fix for THAT gap: every reservation now names its own live
    // provider/model, canonical mapping, dollar bound and pricing source at
    // the moment it is computed, so the next lane can `grep` the log instead
    // of reconstructing it from a database.
    tracing::info!(
        target: "permagent::cost_router::reservation",
        provider = %context.provider,
        model = %context.model,
        canonical = %canonical_name(&context.provider, &context.model),
        bound_usd = bound.amount_usd,
        pricing_source = crate::cost_router::describe_pricing_source(bound.pricing_provenance),
        // Y7: `attempts_reserved` is what this hold actually pays for (1 by
        // default); `retry_envelope_attempts` is what the provider's retry
        // policy would spend if every attempt were authorized. They were the
        // same number — and the reason a single call held $1.66 — until Y7.
        attempts_reserved = bound.max_physical_attempts,
        retry_envelope_attempts = max_physical_attempts,
        // Whether the hold was sized to the counted prompt or to the whole
        // window (`counted_prompt_tokens` absent), and the input it covers.
        counted_prompt_tokens = ?counted_prompt_tokens,
        reserved_input_tokens = bound.input_tokens,
        "reservation bound computed"
    );
    let task_id = worker_binding
        .as_ref()
        .map(|binding| binding.task_id.clone())
        .or_else(|| budget_task_id(&session.extension_data));
    let lease_until = (chrono::Utc::now() + chrono::Duration::hours(2)).to_rfc3339();
    let outcome = manager
        .reserve_bounded_provider_invocation_with_identity(
            &context.invocation_id,
            &session.id,
            task_id.as_deref(),
            bound,
            &lease_until,
            &crate::cost_router::budget::load_budget_config(),
            &crate::session::session_manager::ProviderReservationIdentity {
                goal_attempt_id: worker_binding
                    .as_ref()
                    .map(|binding| binding.attempt_id.clone()),
                provider: context.provider.clone(),
                model: context.model.clone(),
            },
        )
        .await
        .map_err(|e| ProviderAuthorizationFailure::Unknown {
            reason: format!("cannot authorize provider call: {e}"),
        })?;

    match outcome {
        crate::session::CostReservationOutcome::Granted { reservation_id } => {
            if let Some(binding) = &worker_binding {
                let record_result = async {
                    let pool = manager.pool_clone().await?;
                    crate::native_provider_calls::record(
                        &pool,
                        &context.invocation_id,
                        binding,
                        &context.provider,
                        &context.model,
                    )
                    .await
                }
                .await;
                if let Err(error) = record_result {
                    // This is a fresh hold and no dispatch context escaped
                    // this function, so it is provably unsent. Do not leave a
                    // durable hold solely because route provenance failed.
                    let _ = manager.release_provider_invocation(&reservation_id).await;
                    return Err(ProviderAuthorizationFailure::Unknown {
                        reason: format!("cannot record native provider route: {error}"),
                    });
                }
            }
            context.reservation_id = Some(reservation_id);
            let governor = match crate::cost_router::spend_governor::open_from_env() {
                Ok(governor) => governor,
                Err(error) => {
                    let _ = manager
                        .release_provider_invocation(context.reservation_id.as_deref().unwrap())
                        .await;
                    return Err(ProviderAuthorizationFailure::from_governor_error(error));
                }
            };
            if let Some(governor) = governor {
                if let Err(error) = governor
                    .reserve_for_dispatch_async(
                        &context.invocation_id,
                        &context.provider,
                        &context.model,
                        bound.amount_usd,
                        bound.max_physical_attempts,
                    )
                    .await
                {
                    let _ = manager
                        .release_provider_invocation(context.reservation_id.as_deref().unwrap())
                        .await;
                    return Err(ProviderAuthorizationFailure::from_governor_error(error));
                }
            }
            Ok(context)
        }
        crate::session::CostReservationOutcome::AlreadyReserved { reservation_id } => {
            if let Some(binding) = &worker_binding {
                let record_result = async {
                    let pool = manager.pool_clone().await?;
                    crate::native_provider_calls::record(
                        &pool,
                        &context.invocation_id,
                        binding,
                        &context.provider,
                        &context.model,
                    )
                    .await
                }
                .await;
                if let Err(error) = record_result {
                    // The existing invocation may already have reached HTTP;
                    // retain the hold when its durable route cannot be read.
                    let _ = manager
                        .mark_provider_invocation_unknown(&reservation_id)
                        .await;
                    return Err(ProviderAuthorizationFailure::Unknown {
                        reason: format!("cannot record native provider route: {error}"),
                    });
                }
            }
            context.reservation_id = Some(reservation_id);
            Ok(context)
        }
        crate::session::CostReservationOutcome::AlreadyDispatched { .. } => {
            Err(ProviderAuthorizationFailure::Unknown {
                reason: "provider invocation may already have reached transport; refusing replay while retaining its hold".into(),
            })
        }
        crate::session::CostReservationOutcome::AlreadySettled { .. } => {
            Err(ProviderAuthorizationFailure::Unknown {
                reason: "provider invocation identity was already settled; refusing replay"
                    .to_string(),
            })
        }
        crate::session::CostReservationOutcome::NeedsGate {
            scope,
            spent_usd,
            held_usd,
            requested_usd,
            ceiling_usd,
        } => Err(ProviderAuthorizationFailure::NeedsGate {
            scope,
            spent_usd,
            held_usd,
            requested_usd,
            ceiling_usd,
        }),
        crate::session::CostReservationOutcome::Refused {
            scope,
            spent_usd,
            held_usd,
            requested_usd,
            ceiling_usd,
        } => Err(ProviderAuthorizationFailure::Refused {
            scope,
            spent_usd,
            held_usd,
            requested_usd,
            ceiling_usd,
        }),
        crate::session::CostReservationOutcome::Unknown { reason } => {
            Err(ProviderAuthorizationFailure::Unknown { reason })
        }
    }
}

/// Build a model config for the governor's worst-case input reservation.
/// Caller-provided context limits may narrow normal requests, but they cannot
/// shrink strict spend exposure below the canonical physical model capacity.
/// A strict paid call without an authoritative capacity fails closed.
fn shared_governor_bound_model_config(
    mut model_config: crate::model::ModelConfig,
    canonical_context: Option<usize>,
    strict_paid: bool,
) -> Result<crate::model::ModelConfig, String> {
    if !strict_paid {
        return Ok(model_config);
    }
    let canonical_context = canonical_context
        .filter(|context| *context > 0)
        .ok_or_else(|| {
            "shared spend governor has no authoritative canonical context capacity".to_string()
        })?;
    model_config.context_limit = Some(
        model_config
            .context_limit
            .unwrap_or(0)
            .max(canonical_context),
    );
    Ok(model_config)
}

#[derive(Debug, Clone)]
pub(crate) struct ProviderInvocationContext {
    pub invocation_id: String,
    pub provider: String,
    pub model: String,
    pub cost_tier: CostTier,
    /// Exact attempt resolved from this provider-calling session before
    /// authorization; retained unchanged if settlement arrives late.
    pub worker_binding: Option<crate::goal_attempts::WorkerBinding>,
    pub reservation_id: Option<String>,
    /// Y7: physical provider attempts this invocation's hold pays for, or
    /// `None` when the call took no paid hold. The dispatch seam installs it
    /// with an extension authorizer so retries beyond this count require a
    /// new one-attempt reservation grant.
    pub attempts_reserved: Option<u32>,
    /// The output-token cap this invocation's hold was priced against
    /// ([`ReservationBound::output_tokens`](crate::cost_router::reservation::ReservationBound::output_tokens),
    /// `cost_router::reservation::output_reservation_cap` — larger for a
    /// reasoning model — clamped to the model's own `max_tokens`), or `None`
    /// for unpaid work that took no
    /// hold at all. `stream_response_from_provider` applies this to the
    /// request's own model config before dispatch, so the provider is asked
    /// to respect the SAME number the reservation priced — a reservation
    /// that prices one number while the request permits a bigger one is a
    /// lie (see that constant's doc comment for the measured evidence this
    /// closes: 63 reservations held $81.35 and settled at $1.23).
    pub reserved_output_tokens: Option<usize>,
    /// v60 (node A4): why this call was made, as the dispatching caller knew
    /// it before dispatch. Copied verbatim onto the `cost_ledger` row.
    pub provenance: CallProvenance,
}

/// Until its dispatch mark, a native worker route recorded for an invocation
/// is set back to `not_sent` on every exit (a pacer cancel, a dropped turn, a
/// refused mark). A `not_started` row would leave the attempt's contributor
/// evidence incomplete, so its candidate could never be reviewed. Unpaid
/// calls need this too: [`StreamReservationGuard`] arms only for paid holds.
pub(crate) struct NativeRouteUnsentGuard {
    manager: Arc<SessionManager>,
    invocation_id: Option<String>,
}

impl NativeRouteUnsentGuard {
    /// Armed only for a native worker call (one with a worker binding).
    pub(crate) fn new(
        manager: Arc<SessionManager>,
        invocation: &ProviderInvocationContext,
    ) -> Self {
        Self {
            manager,
            invocation_id: invocation
                .worker_binding
                .as_ref()
                .map(|_| invocation.invocation_id.clone()),
        }
    }

    /// The route was marked dispatched: the call may have left.
    pub(crate) fn disarm(&mut self) {
        self.invocation_id = None;
    }
}

impl Drop for NativeRouteUnsentGuard {
    fn drop(&mut self) {
        let Some(invocation_id) = self.invocation_id.take() else {
            return;
        };
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let manager = Arc::clone(&self.manager);
        handle.spawn(async move {
            let cleared = async {
                let pool = manager.pool_clone().await?;
                crate::native_provider_calls::mark_not_sent(&pool, &invocation_id).await
            }
            .await;
            if let Err(error) = cleared {
                tracing::warn!(
                    target: "permagent::accounting",
                    invocation_id = %invocation_id,
                    %error,
                    "could not record an unsent native worker call as not sent"
                );
            }
        });
    }
}

/// What [`mark_provider_dispatch_possible`] found, immediately before
/// transport. Only [`DispatchMark::Marked`] may be followed by a send.
#[derive(Debug)]
pub(crate) enum DispatchMark {
    /// Every journal that must say "this call may have left" now says so:
    /// the native worker route (when the session is a native goal worker)
    /// and the paid reservation (when the call holds one).
    Marked,
    /// The paid reservation is no longer pending. Nothing was sent or marked.
    ReservationInactive,
    /// The native worker route could not be marked (the attempt is no longer
    /// active, or the journal write failed). Nothing may be sent: the hold
    /// was released and the route recorded `not_sent`.
    NativeRefused(anyhow::Error),
}

/// Mark one provider invocation as possibly dispatched. Call it after the
/// pacer has admitted the call and immediately before transport, never
/// earlier: a call marked here may have reached the provider.
///
/// Order: the paid reservation first, then the native route journal
/// (`goal_attempt_provider_calls`). A call that may leave carries both
/// marks. One that never leaves carries no native mark: an inactive hold
/// stops before the route is touched, and a refused route releases the hold
/// it just marked (provably unsent). A `started_possible` route is never
/// taken back (`native_provider_calls::mark_not_sent` clears only
/// `not_started`). The native mark is
/// what lets `goal_candidates::contributor_evidence` count the worker's
/// model family; before 2026-11-17 no worker path made it, so every native
/// candidate's contributor evidence was `Unknown`.
///
/// An `Err` is a storage failure marking the reservation (the native route,
/// if any, was set back to `not_sent`); nothing may be sent.
pub(crate) async fn mark_provider_dispatch_possible(
    manager: &SessionManager,
    invocation: &ProviderInvocationContext,
) -> Result<DispatchMark> {
    if let Some(reservation_id) = invocation.reservation_id.as_deref() {
        if !manager
            .mark_provider_invocation_dispatch_possible(reservation_id)
            .await?
        {
            // Nothing was marked; the caller's unsent guard clears the route.
            return Ok(DispatchMark::ReservationInactive);
        }
    }
    if let Some(binding) = &invocation.worker_binding {
        let marked = async {
            let pool = manager.pool_clone().await?;
            crate::native_provider_calls::mark_dispatch_possible(
                &pool,
                &invocation.invocation_id,
                binding,
            )
            .await
        }
        .await;
        if let Err(error) = marked {
            // Nothing is sent. The hold marked a moment ago provably never
            // left, so it is released; the route is recorded not_sent.
            if let Some(reservation_id) = invocation.reservation_id.as_deref() {
                if let Err(released) = manager.release_provider_invocation(reservation_id).await {
                    tracing::warn!(
                        target: "permagent::accounting",
                        invocation_id = %invocation.invocation_id,
                        error = %released,
                        "could not release the hold of an unsent native worker call"
                    );
                }
                if let Err(released) = crate::cost_router::spend_governor::finalize_from_env(
                    &invocation.invocation_id,
                    crate::cost_router::spend_governor::GovernorState::Released,
                    None,
                ) {
                    tracing::warn!(
                        target: "permagent::accounting",
                        invocation_id = %invocation.invocation_id,
                        error = %released,
                        "could not release the shared hold of an unsent native worker call"
                    );
                }
            }
            if let Err(cleared) = mark_provider_dispatch_not_sent(manager, invocation).await {
                tracing::warn!(
                    target: "permagent::accounting",
                    invocation_id = %invocation.invocation_id,
                    error = %cleared,
                    "could not record an unmarked native worker call as not sent"
                );
            }
            return Ok(DispatchMark::NativeRefused(error));
        }
    }
    Ok(DispatchMark::Marked)
}

pub(crate) async fn mark_provider_dispatch_not_sent(
    manager: &SessionManager,
    invocation: &ProviderInvocationContext,
) -> Result<()> {
    if invocation.worker_binding.is_some() {
        let pool = manager.pool_clone().await?;
        crate::native_provider_calls::mark_not_sent(&pool, &invocation.invocation_id).await?;
    }
    Ok(())
}

/// v60 (node A4): the provenance the streamed reply loop can honestly claim
/// for one provider call, from facts it holds before dispatch.
///
/// - `retry_of_failed_call` is `Some` when this loop iteration re-runs the
///   turn because the previous iteration's invocation failed (provider
///   failover or recovery compaction): the call is a `retry` of that id.
/// - Otherwise, when the newest message is a user-role message carrying tool
///   results, the call continues after those results: `tool_continuation`,
///   triggered by the last tool result in it.
/// - Otherwise, on the first iteration of a reply whose newest message is the
///   user's own message: `user_response`, triggered by that message's id when
///   it has one.
/// - Anything else (a later iteration answering a harness-injected nudge or a
///   parse-recovery note, an assistant-last history, an empty conversation)
///   stays `unknown`. The trigger is still recorded where one is identifiable.
pub(crate) fn turn_call_provenance(
    messages: &[Message],
    turns_taken: u32,
    retry_of_failed_call: Option<String>,
) -> CallProvenance {
    use crate::conversation::message::MessageContent;

    let newest_user = messages
        .last()
        .filter(|message| message.role == rmcp::model::Role::User);
    let last_tool_result = newest_user.and_then(|message| {
        message
            .content
            .iter()
            .rev()
            .find_map(|content| match content {
                MessageContent::ToolResponse(response) => Some(response.id.clone()),
                _ => None,
            })
    });
    let trigger = match (&last_tool_result, newest_user) {
        (Some(tool_call_id), _) => Some(format!("tool_result:{tool_call_id}")),
        (None, Some(message)) => message.id.as_ref().map(|id| format!("message:{id}")),
        (None, None) => None,
    };

    let mut provenance = match retry_of_failed_call {
        Some(failed_call_id) => CallProvenance::retry_of(failed_call_id),
        None if last_tool_result.is_some() => {
            CallProvenance::with_purpose(CallPurpose::ToolContinuation)
        }
        None if newest_user.is_some() && turns_taken == 1 => {
            CallProvenance::with_purpose(CallPurpose::UserResponse)
        }
        None => CallProvenance::default(),
    };
    if let Some(trigger) = trigger {
        provenance = provenance.with_trigger(trigger);
    }
    provenance
}

/// Which model an accounted "fast" completion sends the request to. The
/// accounted path (reservation, settlement, ledger row) is the same for both;
/// only the model differs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FastModelPolicy {
    /// The caller wants a small, cheap model and does not care which: send to
    /// the provider's fast model (`ModelConfig::use_fast_model`), with the
    /// local fast-to-regular fallback. Cheap summaries, labels, probes.
    UseProviderFastModel,
    /// The caller CHOSE the provider's configured model for its capability
    /// (a reviewer pick, an escalation): send to exactly that model. Never
    /// swapped for the provider's fast model, and no fallback dispatch.
    KeepRequestedModel,
}

/// A prewarm asks for zero output tokens. The reservation refuses zero, so the
/// hold covers one.
pub(crate) fn prewarm_hold_config(config: &crate::model::ModelConfig) -> crate::model::ModelConfig {
    let mut hold = config.clone();
    hold.max_tokens = Some(1);
    hold
}

/// A prewarm is one attempt, never retried.
pub(crate) const PREWARM_ATTEMPTS: u32 = 1;

/// How long a prewarm request may take once it is on the wire.
pub(crate) const PREWARM_REQUEST_BUDGET: std::time::Duration = std::time::Duration::from_secs(3);

/// Whether the budget lets an optional prewarm spend money now. It looks at the
/// dollar band only (unpriced calls are already billed at their worst case
/// inside those dollars, so one estimated row in history does not close it for
/// good), and a session with no budget task yet is "not now", not an error. A
/// snapshot that cannot be read denies it.
pub(crate) async fn prewarm_budget_gate(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    session_id: &str,
) -> Result<bool> {
    use crate::agents::platform_extensions::orchestrator::{spend_snapshot, SpendSnapshotError};
    let snapshot = match spend_snapshot(pool, session_id).await {
        Ok(snapshot) => snapshot,
        Err(SpendSnapshotError::MissingTaskIdentity(_)) => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    let verdict = crate::cost_router::budget::budget_verdict(
        snapshot.task_spent_usd,
        snapshot.session_spent_usd,
        &crate::cost_router::budget::load_budget_config(),
    );
    Ok(crate::cost_router::budget::prewarm_allowed(&verdict))
}

/// One reserved `complete_fast` attempt. It owns an immutable provider and
/// session snapshot so background context work cannot accidentally inherit a
/// model switch or a new task on the next turn.
#[derive(Clone)]
pub(crate) struct AccountedFastCompletion {
    manager: Arc<SessionManager>,
    session: Session,
    provider: Arc<dyn Provider>,
    is_compaction_usage: bool,
    /// v60 (node A4): the purpose every call through this handle is made for,
    /// when the creator genuinely knows it; default (unknown) otherwise.
    provenance: CallProvenance,
}

/// Summarize a terminal transcript under a durable background budget. The
/// desktop sends no agent session ID, so this work has its own ledger session.
pub async fn complete_coding_session_summary(
    manager: Arc<SessionManager>,
    provider: Arc<dyn Provider>,
    system: &str,
    transcript: &Message,
) -> Result<Message> {
    let session = AccountedFastCompletion::ensure_background_session(
        Arc::clone(&manager),
        "coding-session-summary",
    )
    .await?;
    let (response, _) = AccountedFastCompletion::complete_fast_accounted_with_purpose(
        manager,
        session,
        provider,
        system,
        std::slice::from_ref(transcript),
        &[],
        false,
        CallPurpose::ContextMaintenance,
        FastModelPolicy::UseProviderFastModel,
    )
    .await?;
    Ok(response)
}

impl Agent {
    /// The accounted completion handle for the Agent's own context upkeep
    /// (reply-loop compaction, recovery compaction, `/compact`, forced
    /// compaction and tool-pair summarisation). Every caller is context
    /// maintenance, so its ledger rows are labelled `context_maintenance`
    /// (v60, node A4); a call made for any other reason must not use this
    /// handle. Honours the compaction pin (`PERMAGENT_ROLE_COMPACTION_PROVIDER/MODEL`, Astra Q9.2).
    ///
    /// - pin unset: the worker provider's fast model, as before the pin existed;
    /// - pin set and valid: a provider built from the pinned provider/model,
    ///   called at exactly that model (never swapped for a fast one), through
    ///   the same reservation/settlement/provenance seam and still labelled
    ///   `context_maintenance`;
    /// - pin set but invalid (half-configured, unenforceable, unknown or
    ///   unconfigured provider, model config or provider construction fails):
    ///   an error is logged and the returned handle FAILS every call. There is
    ///   no fallback to the worker's fast model.
    pub(crate) async fn compaction_completion(
        &self,
        session: &Session,
        provider: Arc<dyn Provider>,
        is_compaction_usage: bool,
    ) -> Arc<dyn crate::context_mgmt::AccountedFastCompletion> {
        let pinned =
            pinned_compaction_provider(crate::cost_router::role_map::compaction_pin()).await;
        select_compaction_completion(
            Arc::clone(&self.config.session_manager),
            session,
            provider,
            is_compaction_usage,
            pinned,
        )
    }
}

/// Resolve a compaction pin into a provider instance. `Ok(None)` when no pin is
/// set. Any failure is logged at error level and returned; the caller must not
/// fall back to the worker's fast model.
pub(crate) async fn pinned_compaction_provider(
    pin: Result<Option<crate::cost_router::role_map::RoleModel>, String>,
) -> Result<Option<Arc<dyn Provider>>, String> {
    let role = match pin {
        Ok(None) => return Ok(None),
        Ok(Some(role)) => role,
        Err(reason) => {
            tracing::error!("invalid compaction pin, failing closed: {reason}");
            return Err(reason);
        }
    };
    let fail = |reason: String| {
        tracing::error!(
            provider = %role.provider,
            model = %role.model,
            "compaction pin cannot be used, failing closed: {reason}"
        );
        Err(reason)
    };
    if !crate::cost_router::is_provider_configured(&role.provider) {
        return fail(format!(
            "compaction provider {} is not configured",
            role.provider
        ));
    }
    let config = match crate::model::ModelConfig::new(&role.model) {
        Ok(config) => config.with_canonical_limits(&role.provider),
        Err(e) => {
            return fail(format!(
                "no model config for {}/{}: {e}",
                role.provider, role.model
            ))
        }
    };
    match crate::providers::create(&role.provider, config, Vec::new()).await {
        // Summaries are written beside the turn, where its limits do not hold.
        Ok(provider) if !crate::security::owner_gate::may_leave_the_turn(provider.as_ref()) => {
            fail(format!("{} runs its own tools", role.provider))
        }
        Ok(provider) => Ok(Some(provider)),
        Err(e) => fail(format!(
            "could not create {}/{}: {e}",
            role.provider, role.model
        )),
    }
}

/// Pure selection of the completion handle for context maintenance.
pub(crate) fn select_compaction_completion(
    manager: Arc<SessionManager>,
    session: &Session,
    provider: Arc<dyn Provider>,
    is_compaction_usage: bool,
    pinned: Result<Option<Arc<dyn Provider>>, String>,
) -> Arc<dyn crate::context_mgmt::AccountedFastCompletion> {
    let provenance = CallProvenance::with_purpose(CallPurpose::ContextMaintenance);
    match pinned {
        Ok(None) => Arc::new(AccountedFastCompletion {
            manager,
            session: session.clone(),
            provider,
            is_compaction_usage,
            provenance,
        }),
        Ok(Some(pinned_provider)) => Arc::new(PinnedFastCompletion {
            inner: AccountedFastCompletion {
                manager,
                session: session.clone(),
                provider: pinned_provider,
                is_compaction_usage,
                provenance,
            },
        }),
        Err(reason) => Arc::new(FailedPinCompletion { reason }),
    }
}

/// Compaction at a pinned model: the pinned provider is called at exactly its
/// configured model (`KeepRequestedModel`), never its fast one.
struct PinnedFastCompletion {
    inner: AccountedFastCompletion,
}

#[async_trait::async_trait]
impl crate::context_mgmt::AccountedFastCompletion for PinnedFastCompletion {
    async fn complete_fast(
        &self,
        system: &str,
        messages: &[Message],
        tools: &[Tool],
    ) -> Result<(Message, ProviderUsage)> {
        self.inner
            .complete_fast_inner(system, messages, tools, FastModelPolicy::KeepRequestedModel)
            .await
    }
}

/// An invalid compaction pin: every call fails, nothing is dispatched.
struct FailedPinCompletion {
    reason: String,
}

#[async_trait::async_trait]
impl crate::context_mgmt::AccountedFastCompletion for FailedPinCompletion {
    async fn complete_fast(
        &self,
        _system: &str,
        _messages: &[Message],
        _tools: &[Tool],
    ) -> Result<(Message, ProviderUsage)> {
        Err(anyhow::anyhow!(
            "compaction is pinned to a model that cannot be used ({}); refusing to fall back to the worker's fast model",
            self.reason
        ))
    }
}

/// Diagnostic only: why an accounted completion could not settle its hold.
/// Closed labels deliberately exclude provider error text and request data.
#[derive(Clone, Copy)]
enum FastUnknownCause {
    CancelledOrDropped,
    ProviderError,
    MissingUsage,
    SettlementFailure,
    NotSentReleaseFailure,
}

impl FastUnknownCause {
    fn as_str(self) -> &'static str {
        match self {
            Self::CancelledOrDropped => "cancelled_or_dropped",
            Self::ProviderError => "provider_error",
            Self::MissingUsage => "missing_usage",
            Self::SettlementFailure => "settlement_failure",
            Self::NotSentReleaseFailure => "not_sent_release_failure",
        }
    }
}

fn log_fast_unknown_request(
    reservation_id: &str,
    invocation_id: &str,
    cause: FastUnknownCause,
    from_drop: bool,
) {
    // This records intent, not a successful DB write. The normal durable
    // transition/lease behavior is unchanged if cleanup subsequently fails.
    tracing::warn!(
        target: "permagent::accounting",
        event = "complete_fast_unknown_requested",
        reservation_id,
        invocation_id,
        cause = cause.as_str(),
        from_drop,
        "accounted completion requested unknown hold state"
    );
}

struct FastReservationUnknownGuard {
    manager: Arc<SessionManager>,
    reservation_id: Option<String>,
    invocation_id: String,
    armed: bool,
    unknown_cause: FastUnknownCause,
}

fn is_shared_spend_governor_stop(error: &anyhow::Error) -> bool {
    error.to_string().contains("SPEND_GOVERNOR_STOP:")
}

impl FastReservationUnknownGuard {
    fn new(
        manager: Arc<SessionManager>,
        reservation_id: Option<String>,
        invocation_id: String,
    ) -> Self {
        Self {
            manager,
            armed: reservation_id.is_some(),
            reservation_id,
            invocation_id,
            unknown_cause: FastUnknownCause::CancelledOrDropped,
        }
    }

    async fn mark_unknown(&mut self, cause: FastUnknownCause) -> Result<()> {
        // Keep the real cause if this cleanup errors/cancels and Drop retries.
        self.unknown_cause = cause;
        if let Some(id) = self.reservation_id.as_deref().filter(|_| self.armed) {
            log_fast_unknown_request(id, &self.invocation_id, cause, false);
            self.manager.mark_provider_invocation_unknown(id).await?;
            crate::cost_router::spend_governor::finalize_from_env(
                &self.invocation_id,
                crate::cost_router::spend_governor::GovernorState::Unknown,
                None,
            )
            .map_err(|error| anyhow::anyhow!(error.to_string()))?;
        }
        self.armed = false;
        Ok(())
    }

    async fn release_not_sent(&mut self) -> Result<()> {
        // Successful release emits no unknown event. If it fails, Drop's
        // existing conservative cleanup must not be mislabeled cancellation.
        self.unknown_cause = FastUnknownCause::NotSentReleaseFailure;
        if let Some(id) = self.reservation_id.as_deref().filter(|_| self.armed) {
            self.manager.release_provider_invocation(id).await?;
            crate::cost_router::spend_governor::finalize_from_env(
                &self.invocation_id,
                crate::cost_router::spend_governor::GovernorState::Released,
                None,
            )
            .map_err(|error| anyhow::anyhow!(error.to_string()))?;
        }
        self.armed = false;
        Ok(())
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for FastReservationUnknownGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let Some(reservation_id) = self.reservation_id.clone() else {
            return;
        };
        log_fast_unknown_request(
            &reservation_id,
            &self.invocation_id,
            self.unknown_cause,
            true,
        );
        let manager = Arc::clone(&self.manager);
        let invocation_id = self.invocation_id.clone();
        // Cancellation cannot await. Preserve the paid hold as unknown; the
        // durable lease is the crash-safe fallback if the runtime is exiting.
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                if let Err(error) = manager
                    .mark_provider_invocation_unknown(&reservation_id)
                    .await
                {
                    tracing::warn!(
                        reservation_id = %reservation_id,
                        "could not mark cancelled complete_fast reservation unknown: {error}"
                    );
                }
                if let Err(error) = crate::cost_router::spend_governor::finalize_from_env(
                    &invocation_id,
                    crate::cost_router::spend_governor::GovernorState::Unknown,
                    None,
                ) {
                    tracing::error!(%error, "could not preserve cancelled shared spend hold");
                }
            });
        }
    }
}

/// Settles the paid hold of a main-loop provider call when the reply stream
/// that owns it is dropped before the loop's own accounting runs. The daemon
/// stops polling a reply when it is cancelled (`routes/session_events.rs`),
/// so the code after the stream loop never ran and the hold stayed `pending`
/// until its lease expired. On drop:
/// - usage already received is recorded exactly as the loop records it (a
///   ledger row and a settled hold);
/// - otherwise the hold is released when dispatch never started, or marked
///   `unknown` at once when the call may have reached the provider. A hold
///   is never released after dispatch: that would under-count spend.
///
/// The shared spend governor: a call that never reached the provider has its
/// governor hold released and is recorded as not sent, as the loop's own
/// pre-dispatch cancel does; a call settled from its usage reaches the
/// governor through `record_provider_usage`, with its hold kept as unknown
/// when the stream was still open; a call that may have reached the provider
/// without usage leaves the governor row as it was (`held`, then the
/// governor's own lease expiry).
pub(crate) struct StreamReservationGuard {
    manager: Arc<SessionManager>,
    session_id: String,
    schedule_id: Option<String>,
    recognition_retrieval_id: Option<String>,
    invocation: Option<ProviderInvocationContext>,
    usage: Option<(ProviderUsage, bool)>,
}

impl StreamReservationGuard {
    /// Armed only for a paid call that holds a reservation.
    pub(crate) fn new(
        manager: Arc<SessionManager>,
        session_id: &str,
        schedule_id: Option<String>,
        recognition_retrieval_id: Option<String>,
        invocation: &ProviderInvocationContext,
    ) -> Self {
        let paid = invocation.cost_tier.is_chargeable() && invocation.reservation_id.is_some();
        Self {
            manager,
            session_id: session_id.to_string(),
            schedule_id,
            recognition_retrieval_id,
            invocation: paid.then(|| invocation.clone()),
            usage: None,
        }
    }

    /// Keep the latest usage snapshot, and whether settling from it leaves the
    /// shared hold unknown.
    pub(crate) fn observe_usage(&mut self, usage: &ProviderUsage, retain_shared_hold: bool) {
        if self.invocation.is_some() {
            self.usage = Some((usage.clone(), retain_shared_hold));
        }
    }

    /// The loop's own accounting has concluded the hold.
    pub(crate) fn disarm(&mut self) {
        self.invocation = None;
        self.usage = None;
    }
}

impl Drop for StreamReservationGuard {
    fn drop(&mut self) {
        let Some(invocation) = self.invocation.take() else {
            return;
        };
        // Drop cannot await. Without a runtime the lease expiry still turns
        // the hold `unknown`, as before.
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let manager = Arc::clone(&self.manager);
        let session_id = std::mem::take(&mut self.session_id);
        let schedule_id = self.schedule_id.take();
        let retrieval_id = self.recognition_retrieval_id.take();
        let usage = self.usage.take();
        let usage = usage.filter(|(usage, _)| has_authoritative_usage(usage));
        handle.spawn(async move {
            conclude_abandoned_stream_reservation(
                manager,
                &session_id,
                schedule_id,
                retrieval_id.as_deref(),
                &invocation,
                usage,
            )
            .await;
        });
    }
}

/// Whether a usage snapshot carries any count at all: the test the agent
/// loop applies before it settles a paid call from usage.
fn has_authoritative_usage(usage: &ProviderUsage) -> bool {
    let counts = &usage.usage;
    counts.input_tokens.is_some()
        || counts.output_tokens.is_some()
        || counts.total_tokens.is_some()
        || counts.cache_read_input_tokens.is_some()
        || counts.cache_write_input_tokens.is_some()
}

async fn conclude_abandoned_stream_reservation(
    manager: Arc<SessionManager>,
    session_id: &str,
    schedule_id: Option<String>,
    recognition_retrieval_id: Option<&str>,
    invocation: &ProviderInvocationContext,
    usage: Option<(ProviderUsage, bool)>,
) {
    let Some(reservation_id) = invocation.reservation_id.as_deref() else {
        return;
    };
    let invocation_id = invocation.invocation_id.as_str();
    if let Some((usage, retain_shared_hold)) = usage {
        let recorded = record_provider_usage(
            Arc::clone(&manager),
            session_id,
            schedule_id,
            &usage,
            false,
            Some(invocation),
            recognition_retrieval_id,
            CallOutcome::default(),
            retain_shared_hold,
        )
        .await;
        match recorded {
            Ok(()) => {
                tracing::warn!(
                    target: "permagent::accounting",
                    event = "dropped_stream_settled",
                    reservation_id,
                    invocation_id,
                    "reply stream dropped after its usage arrived; settled from that usage"
                );
                return;
            }
            Err(error) => tracing::warn!(
                target: "permagent::accounting",
                reservation_id,
                invocation_id,
                %error,
                "dropped reply stream could not settle from its usage; concluding without it"
            ),
        }
    }
    let concluded = manager.conclude_abandoned_provider_invocation(reservation_id);
    match concluded.await {
        Ok(Some(state)) => {
            if state == "released" {
                // Nothing reached the provider: release the shared governor's
                // hold and the native attempt journal too, exactly as the
                // loop's own pre-dispatch cancel does.
                if let Err(error) = crate::cost_router::spend_governor::finalize_from_env(
                    invocation_id,
                    crate::cost_router::spend_governor::GovernorState::Released,
                    None,
                ) {
                    tracing::warn!(
                        target: "permagent::accounting",
                        invocation_id,
                        %error,
                        "could not release the shared hold of a dropped, unsent call"
                    );
                }
                if let Err(error) = mark_provider_dispatch_not_sent(&manager, invocation).await {
                    tracing::warn!(
                        target: "permagent::accounting",
                        invocation_id,
                        %error,
                        "could not record a dropped call as not sent"
                    );
                }
            }
            let cause = if state == "released" {
                "cancelled_before_dispatch"
            } else {
                "cancelled_or_dropped"
            };
            tracing::warn!(
                target: "permagent::accounting",
                event = "dropped_stream_hold_concluded",
                reservation_id,
                invocation_id,
                state = %state,
                cause,
                "reply stream dropped before its accounting ran"
            );
        }
        Ok(None) => {}
        Err(error) => tracing::warn!(
            target: "permagent::accounting",
            reservation_id,
            %error,
            "could not conclude a dropped reply stream's hold; its lease expiry will"
        ),
    }
}

impl AccountedFastCompletion {
    /// Resolve the durable hidden session used by background model work. This
    /// keeps internal completions on the same Spectral ledger without inventing
    /// a transcript-side budget or process-local accounting store.
    pub(crate) async fn ensure_background_session(
        manager: Arc<SessionManager>,
        name: &str,
    ) -> Result<Session> {
        let session = match manager
            .list_sessions_by_types(&[SessionType::Hidden])
            .await?
            .into_iter()
            .find(|session| session.name == name)
        {
            Some(existing) => existing,
            None => {
                manager
                    .create_session(
                        std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from(".")),
                        name.to_string(),
                        SessionType::Hidden,
                        GooseMode::Auto,
                    )
                    .await?
            }
        };
        if crate::session::session_manager::budget_task_id(&session.extension_data).is_some() {
            return Ok(session);
        }
        manager.begin_budget_task(&session.id).await?;
        manager.get_session(&session.id, false).await
    }

    /// Run a fast/full completion through the shared reservation and Spectral
    /// settlement seam without requiring an `Agent` instance. Background
    /// orchestrator work uses this entry point so it cannot bypass the same
    /// paid-dispatch boundary as interactive turns.
    pub(crate) async fn complete_fast_accounted(
        manager: Arc<SessionManager>,
        session: Session,
        provider: Arc<dyn Provider>,
        system: &str,
        messages: &[Message],
        tools: &[Tool],
        is_compaction_usage: bool,
    ) -> Result<(Message, ProviderUsage)> {
        Self::complete_fast_accounted_with_purpose(
            manager,
            session,
            provider,
            system,
            messages,
            tools,
            is_compaction_usage,
            CallPurpose::Unknown,
            FastModelPolicy::UseProviderFastModel,
        )
        .await
    }

    /// Same as [`Self::complete_fast_accounted`] but tags the ledger row with
    /// a genuine [`CallPurpose`] instead of the honest-default `Unknown`.
    /// 2026-09-25 DAG K cost fix (HARNESS_COST_TRACE.md Q1): added so
    /// internal callers that DO know why they are calling — the planner, the
    /// reviewer, the summarizer — can say so, instead of every one of them
    /// falling through `CallProvenance::default()` and showing up as
    /// `unknown` in the cost ledger.
    // The existing seven accounting inputs plus the purpose tag; bundling them
    // into a struct is a wider refactor of every accounted caller.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn complete_fast_accounted_with_purpose(
        manager: Arc<SessionManager>,
        session: Session,
        provider: Arc<dyn Provider>,
        system: &str,
        messages: &[Message],
        tools: &[Tool],
        is_compaction_usage: bool,
        purpose: CallPurpose,
        model_policy: FastModelPolicy,
    ) -> Result<(Message, ProviderUsage)> {
        let completion = Self {
            manager,
            session,
            provider,
            is_compaction_usage,
            provenance: CallProvenance::with_purpose(purpose),
        };
        completion
            .complete_fast_inner(system, messages, tools, model_policy)
            .await
    }

    /// Run one full-model completion through the same reservation and
    /// Spectral settlement boundary. Background callers that intentionally
    /// select the provider's actor/lead model use this instead of bypassing
    /// accounting with `Provider::complete`.
    pub(crate) async fn complete_accounted(
        manager: Arc<SessionManager>,
        session: Session,
        provider: Arc<dyn Provider>,
        system: &str,
        messages: &[Message],
        tools: &[Tool],
        is_compaction_usage: bool,
    ) -> Result<(Message, ProviderUsage)> {
        Self::complete_accounted_with_purpose(
            manager,
            session,
            provider,
            system,
            messages,
            tools,
            is_compaction_usage,
            CallPurpose::Unknown,
        )
        .await
    }

    /// Same as [`Self::complete_accounted`] but tags the ledger row with a
    /// genuine [`CallPurpose`] instead of the honest-default `Unknown`. See
    /// [`Self::complete_fast_accounted_with_purpose`]'s doc comment for why
    /// this exists.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn complete_accounted_with_purpose(
        manager: Arc<SessionManager>,
        session: Session,
        provider: Arc<dyn Provider>,
        system: &str,
        messages: &[Message],
        tools: &[Tool],
        is_compaction_usage: bool,
        purpose: CallPurpose,
    ) -> Result<(Message, ProviderUsage)> {
        let model_config = provider.get_model_config();
        let completion = Self {
            manager,
            session,
            provider,
            is_compaction_usage,
            provenance: CallProvenance::with_purpose(purpose),
        };
        completion
            .complete_one(
                model_config,
                system,
                messages,
                tools,
                uuid::Uuid::new_v4().to_string(),
                completion.provenance.clone(),
            )
            .await
    }

    /// `invocation_id` is minted by the caller so a fallback after a failed
    /// attempt can name it in `retry_of_call_id`.
    async fn complete_one(
        &self,
        model_config: crate::model::ModelConfig,
        system: &str,
        messages: &[Message],
        tools: &[Tool],
        invocation_id: String,
        provenance: CallProvenance,
    ) -> Result<(Message, ProviderUsage)> {
        // The exact request is in hand here, so the hold is sized to it rather
        // than to the model's whole context window.
        let counted = counted_prompt_tokens(&[system], messages, tools).await;
        let invocation = reserve_provider_invocation_for_model(
            Arc::clone(&self.manager),
            &self.session,
            self.provider.get_name(),
            self.provider.cost_tier(),
            model_config.clone(),
            self.provider.retry_config().max_physical_attempts(),
            invocation_id,
            counted,
            provenance,
        )
        .await
        .map_err(|failure| anyhow::anyhow!(failure.to_string()))?;
        let mut unknown_guard = FastReservationUnknownGuard::new(
            Arc::clone(&self.manager),
            invocation.reservation_id.clone(),
            invocation.invocation_id.clone(),
        );
        let model_config =
            apply_reserved_output_cap(model_config, invocation.reserved_output_tokens);

        // Every exit before the dispatch mark records a native route not_sent.
        let mut native_route_unsent_guard =
            NativeRouteUnsentGuard::new(Arc::clone(&self.manager), &invocation);
        match mark_provider_dispatch_possible(&self.manager, &invocation).await? {
            DispatchMark::Marked => native_route_unsent_guard.disarm(),
            DispatchMark::ReservationInactive => {
                anyhow::bail!("paid provider reservation disappeared before dispatch");
            }
            DispatchMark::NativeRefused(error) => {
                // The mark released the hold itself: nothing was sent.
                unknown_guard.disarm();
                return Err(error.context(
                    "native worker provider route could not be marked before dispatch; \
                     the request was not sent",
                ));
            }
        }

        // Physical retries beyond the hold's count require a one-attempt
        // extension grant. Unpaid work keeps the retry policy unchanged.
        let (result, attempt_evidence) =
            crate::cost_router::authorized_attempts::with_reservation_attempts_evidence(
                Arc::clone(&self.manager),
                invocation.invocation_id.clone(),
                invocation.attempts_reserved,
                self.provider
                    // permagent-dispatch: seam=complete_fast_attempt_v1 class=wrapped contract=reservation_settlement
                    .complete(&model_config, &self.session.id, system, messages, tools),
            )
            .await;
        let (response, mut usage) = match result {
            Ok(result) => result,
            Err(error) => {
                if crate::cost_router::authorized_attempts::is_proven_not_sent(
                    &error,
                    &attempt_evidence,
                ) {
                    unknown_guard.release_not_sent().await?;
                    mark_provider_dispatch_not_sent(&self.manager, &invocation).await?;
                } else {
                    unknown_guard
                        .mark_unknown(FastUnknownCause::ProviderError)
                        .await?;
                }
                let context = format!("complete_fast physical attempt failed: {error}");
                return Err(anyhow::Error::new(error).context(context));
            }
        };

        let has_authoritative_usage = usage.usage.input_tokens.is_some()
            || usage.usage.output_tokens.is_some()
            || usage.usage.total_tokens.is_some()
            || usage.usage.cache_read_input_tokens.is_some()
            || usage.usage.cache_write_input_tokens.is_some();
        if invocation.cost_tier.is_chargeable() && !has_authoritative_usage {
            unknown_guard
                .mark_unknown(FastUnknownCause::MissingUsage)
                .await?;
            return Err(anyhow::anyhow!(
                "complete_fast physical attempt returned no authoritative provider usage"
            ));
        }
        // Free/quota work has no paid hold. Preserve its existing token-meter
        // behavior even when a local adapter omitted a usage frame.
        if !has_authoritative_usage {
            usage
                .ensure_tokens(system, messages, &response, tools)
                .await
                .map_err(|error| anyhow::anyhow!("could not estimate non-paid usage: {error}"))?;
        }
        usage = usage.with_invocation_id(invocation.invocation_id.clone());
        if let Err(error) = record_provider_usage(
            Arc::clone(&self.manager),
            &self.session.id,
            self.session.schedule_id.clone(),
            &usage,
            self.is_compaction_usage,
            Some(&invocation),
            None,
            // A complete (non-streamed) response: its shape is fully observed.
            CallOutcome::from_message(&response),
            attempt_evidence.may_have_unsettled_billable_attempts(),
        )
        .await
        {
            unknown_guard
                .mark_unknown(FastUnknownCause::SettlementFailure)
                .await?;
            return Err(anyhow::anyhow!(
                "complete_fast usage settlement failed: {error}"
            ));
        }
        unknown_guard.disarm();
        Ok((response, usage))
    }

    /// Write the prompt cache for this exact request prefix through the same
    /// reservation and settlement boundary as every other chargeable call: the
    /// spend gate can refuse it (the caller treats a refusal as "skip"), and its
    /// cache-write tokens are priced into a `prompt_prewarm` ledger row. `None`
    /// when the provider has no zero-output prefill (nothing was sent, nothing
    /// is recorded).
    pub(crate) async fn prewarm_accounted(
        manager: Arc<SessionManager>,
        session: Session,
        provider: Arc<dyn Provider>,
        system: &SystemPromptParts,
        messages: &[Message],
        tools: &[Tool],
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<Option<ProviderUsage>> {
        let model_config = provider.get_model_config();
        let completion = Self {
            manager,
            session,
            provider,
            is_compaction_usage: false,
            provenance: CallProvenance::with_purpose(CallPurpose::PromptPrewarm),
        };
        completion
            .prewarm_one(model_config, system, messages, tools, cancel)
            .await
    }

    async fn prewarm_one(
        &self,
        model_config: crate::model::ModelConfig,
        system: &SystemPromptParts,
        messages: &[Message],
        tools: &[Tool],
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<Option<ProviderUsage>> {
        let rendered = system.render();
        let counted = counted_prompt_tokens(&[rendered.as_str()], messages, tools).await;
        let invocation = reserve_provider_invocation_for_model(
            Arc::clone(&self.manager),
            &self.session,
            self.provider.get_name(),
            self.provider.cost_tier(),
            // A prewarm asks for zero output tokens, so the hold covers one
            // (the reservation refuses zero) and a single attempt: it is never
            // retried.
            prewarm_hold_config(&model_config),
            PREWARM_ATTEMPTS,
            uuid::Uuid::new_v4().to_string(),
            counted,
            self.provenance.clone(),
        )
        .await
        .map_err(|failure| anyhow::anyhow!(failure.to_string()))?;
        let mut unknown_guard = FastReservationUnknownGuard::new(
            Arc::clone(&self.manager),
            invocation.reservation_id.clone(),
            invocation.invocation_id.clone(),
        );
        let mut native_route_unsent_guard =
            NativeRouteUnsentGuard::new(Arc::clone(&self.manager), &invocation);
        // A reply that started while this was still being set up cancels it
        // here, before anything is sent: the hold is released cleanly. After
        // the request is on the wire it is left to finish (bounded below), so
        // the cache write it makes is read by the reply and recorded.
        if cancel.is_cancelled() {
            unknown_guard.release_not_sent().await?;
            native_route_unsent_guard.disarm();
            return Ok(None);
        }
        match mark_provider_dispatch_possible(&self.manager, &invocation).await? {
            DispatchMark::Marked => native_route_unsent_guard.disarm(),
            DispatchMark::ReservationInactive => {
                anyhow::bail!("paid provider reservation disappeared before dispatch");
            }
            DispatchMark::NativeRefused(error) => {
                unknown_guard.disarm();
                return Err(error.context(
                    "native worker provider route could not be marked before dispatch; \
                     the request was not sent",
                ));
            }
        }
        let (result, attempt_evidence) =
            crate::cost_router::authorized_attempts::with_reservation_attempts_evidence(
                Arc::clone(&self.manager),
                invocation.invocation_id.clone(),
                invocation.attempts_reserved,
                async {
                    // At most PREWARM_REQUEST_BUDGET once sent: a reply that
                    // arrives meanwhile waits for this, and no longer.
                    tokio::time::timeout(
                        PREWARM_REQUEST_BUDGET,
                        self.provider
                            // permagent-dispatch: seam=voice_prompt_prewarm_v1 class=wrapped contract=reservation_settlement
                            .prewarm_prefix(
                                &model_config,
                                &self.session.id,
                                system,
                                messages,
                                tools,
                            ),
                    )
                    .await
                    .unwrap_or_else(|_| {
                        Err(crate::providers::errors::ProviderError::NetworkError(
                            "prompt prewarm took too long".to_string(),
                        ))
                    })
                },
            )
            .await;
        let usage = match result {
            Ok(Some(usage)) => usage,
            Ok(None) => {
                // Nothing was sent: release the hold and record nothing.
                unknown_guard.release_not_sent().await?;
                mark_provider_dispatch_not_sent(&self.manager, &invocation).await?;
                return Ok(None);
            }
            Err(error) => {
                if crate::cost_router::authorized_attempts::is_proven_not_sent(
                    &error,
                    &attempt_evidence,
                ) {
                    unknown_guard.release_not_sent().await?;
                    mark_provider_dispatch_not_sent(&self.manager, &invocation).await?;
                } else {
                    unknown_guard
                        .mark_unknown(FastUnknownCause::ProviderError)
                        .await?;
                }
                return Err(anyhow::Error::new(error).context("prompt prewarm failed"));
            }
        };
        let has_usage = usage.input_tokens.is_some()
            || usage.cache_read_input_tokens.is_some()
            || usage.cache_write_input_tokens.is_some();
        if invocation.cost_tier.is_chargeable() && !has_usage {
            unknown_guard
                .mark_unknown(FastUnknownCause::MissingUsage)
                .await?;
            return Err(anyhow::anyhow!(
                "prompt prewarm returned no authoritative provider usage"
            ));
        }
        let usage = ProviderUsage::new(model_config.model_name.clone(), usage)
            .with_invocation_id(invocation.invocation_id.clone());
        if let Err(error) = record_provider_usage(
            Arc::clone(&self.manager),
            &self.session.id,
            self.session.schedule_id.clone(),
            &usage,
            false,
            Some(&invocation),
            None,
            // No generated content: an empty, fully observed response.
            CallOutcome::from_message(&Message::assistant()),
            attempt_evidence.may_have_unsettled_billable_attempts(),
        )
        .await
        {
            unknown_guard
                .mark_unknown(FastUnknownCause::SettlementFailure)
                .await?;
            return Err(anyhow::anyhow!(
                "prompt prewarm usage settlement failed: {error}"
            ));
        }
        unknown_guard.disarm();
        Ok(Some(usage))
    }

    async fn complete_fast_inner(
        &self,
        system: &str,
        messages: &[Message],
        tools: &[Tool],
        model_policy: FastModelPolicy,
    ) -> Result<(Message, ProviderUsage)> {
        let regular = self.provider.get_model_config();
        let fast = match model_policy {
            FastModelPolicy::UseProviderFastModel => regular.use_fast_model(),
            FastModelPolicy::KeepRequestedModel => regular.clone(),
        };
        let paid = self.provider.cost_tier().is_chargeable();
        let first_invocation_id = uuid::Uuid::new_v4().to_string();
        match self
            .complete_one(
                fast.clone(),
                system,
                messages,
                tools,
                first_invocation_id.clone(),
                self.provenance.clone(),
            )
            .await
        {
            Ok(result) => Ok(result),
            // A paid fast failure may have reached the remote provider. Its
            // reservation is now unknown, so a regular fallback would be an
            // unauthorized second dispatch. The user can resolve the existing
            // gate/reconciliation before retrying.
            Err(error)
                if paid
                    || fast.model_name == regular.model_name
                    || is_shared_spend_governor_stop(&error) =>
            {
                Err(error)
            }
            // Local/subscription calls retain the provider's normal fast→full
            // fallback semantics, with a distinct invocation/ledger row. That
            // row is a re-dispatch after a failed call, so it is labelled a
            // retry of the fast attempt (v60, node A4), keeping the original
            // trigger reference.
            Err(_) => {
                let mut retry = CallProvenance::retry_of(first_invocation_id);
                retry.trigger_ref = self.provenance.trigger_ref.clone();
                self.complete_one(
                    regular,
                    system,
                    messages,
                    tools,
                    uuid::Uuid::new_v4().to_string(),
                    retry,
                )
                .await
            }
        }
    }
}

#[async_trait::async_trait]
impl crate::context_mgmt::AccountedFastCompletion for AccountedFastCompletion {
    async fn complete_fast(
        &self,
        system: &str,
        messages: &[Message],
        tools: &[Tool],
    ) -> Result<(Message, ProviderUsage)> {
        self.complete_fast_inner(
            system,
            messages,
            tools,
            FastModelPolicy::UseProviderFastModel,
        )
        .await
    }
}

#[derive(Debug, Clone)]
pub(crate) enum ProviderAuthorizationFailure {
    OperationalStop {
        reason: String,
    },
    NeedsGate {
        scope: crate::cost_router::budget::BudgetScope,
        spent_usd: f64,
        held_usd: f64,
        requested_usd: f64,
        ceiling_usd: f64,
    },
    Refused {
        scope: crate::cost_router::budget::BudgetScope,
        spent_usd: f64,
        held_usd: f64,
        requested_usd: f64,
        ceiling_usd: f64,
    },
    Unknown {
        reason: String,
    },
}

impl ProviderAuthorizationFailure {
    /// Once a real provider dispatch is refused by the run governor, other
    /// workers must observe the same terminal state before starting more work.
    /// An optional call (a reviewer) is refused alone instead.
    fn operational_stop(mut reason: String) -> Self {
        if crate::cost_router::spend_governor::in_optional_call() {
            return Self::optional_call_refused(reason);
        }
        if let Err(error) = crate::cost_router::spend_governor::stop_run_from_env(&reason) {
            reason.push_str(&format!("; could not persist run stop: {error}"));
        }
        Self::OperationalStop { reason }
    }

    /// r54 (2026-11-11): a call inside `spend_governor::optional_call` (the
    /// review gate's reviewer) that cannot be authorized refuses that call
    /// only. Nothing is latched, so the run's other calls go on; the marker
    /// lets the caller treat the reviewer as unservable. See `optional_call`
    /// for the run a reviewer's refused hold ended.
    fn optional_call_refused(reason: String) -> Self {
        Self::Unknown {
            reason: format!(
                "{} {reason}",
                crate::cost_router::spend_governor::OPTIONAL_CALL_REFUSED_MARKER
            ),
        }
    }

    /// Classify a governor error. A genuine spend/config refusal latches the
    /// terminal run stop; a storage failure (SQLite busy/locked/I-O, already
    /// retried inside the governor) refuses only this request. It carries no
    /// `SPEND_GOVERNOR_STOP:` marker and is never persisted, so one transient
    /// lock cannot end the run. The request is still not sent (fail closed).
    fn from_governor_error(error: crate::cost_router::spend_governor::SpendGovernorError) -> Self {
        if error.is_storage() {
            Self::Unknown {
                reason: format!(
                    "shared spend governor storage unavailable; request not sent: {error}"
                ),
            }
        } else if crate::cost_router::spend_governor::in_optional_call() {
            Self::optional_call_refused(error.to_string())
        } else if error.is_request_only_refusal() {
            // Settled spend still fits the ceiling; only outstanding worst-case
            // holds of in-flight calls block this request (already waited for
            // inside the governor). Refuse just this request, never latch.
            Self::Unknown {
                reason: format!(
                    "shared spend governor has no headroom for this request while other calls are in flight; request not sent: {error}"
                ),
            }
        } else {
            Self::operational_stop(error.to_string())
        }
    }
}

impl std::fmt::Display for ProviderAuthorizationFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NeedsGate {
                scope,
                spent_usd,
                held_usd,
                requested_usd,
                ceiling_usd,
            } => write!(
                f,
                "{} budget gate required before provider call (spent ${spent_usd:.2}, authorization holds ${held_usd:.2}, requested bound ${requested_usd:.2}, ceiling ${ceiling_usd:.2})",
                scope.word()
            ),
            Self::Refused {
                scope,
                spent_usd,
                held_usd,
                requested_usd,
                ceiling_usd,
            } => write!(
                f,
                "{} budget refused provider call (spent ${spent_usd:.2}, authorization holds ${held_usd:.2}, requested bound ${requested_usd:.2}, ceiling ${ceiling_usd:.2})",
                scope.word()
            ),
            Self::Unknown { reason } => {
                write!(f, "provider budget is unknown; refusing call: {reason}")
            }
            Self::OperationalStop { reason } => {
                write!(f, "SPEND_GOVERNOR_STOP: {reason}")
            }
        }
    }
}

fn is_local_provider(provider: &str) -> bool {
    // One classification for billing and routing: the registered adapter's
    // declared billing/locality decide, with the legacy id rule (which keeps
    // `ollama_cloud` paid) only as the fallback when no adapter is registered.
    crate::cost_router::is_local_provider(provider)
}

/// Check whether a tool should be callable by an app based on MCP Apps visibility metadata.
///
/// Per the MCP Apps spec (2026-01-26), if `_meta.ui.visibility` is present and does not
/// include `"app"`, the tool is model-only and must not be callable by app UIs.
/// If the field is absent, the tool defaults to visible to both model and app.
pub fn is_tool_visible_to_app(tool: &Tool) -> bool {
    let Some(meta) = &tool.meta else {
        return true;
    };
    let Some(ui) = meta.0.get("ui") else {
        return true;
    };
    let Some(visibility) = ui.get("visibility") else {
        return true;
    };
    let Some(arr) = visibility.as_array() else {
        return true;
    };
    arr.iter().any(|v| v.as_str() == Some("app"))
}

/// Check whether a tool should be visible to the model based on MCP Apps visibility metadata.
///
/// Per the MCP Apps spec (2026-01-26), tools may declare `_meta.ui.visibility` as an array
/// of `"model"` and/or `"app"`. If the field is absent, the tool defaults to visible to both.
/// If present and does not include `"model"`, the tool is app-only and must not be sent to the LLM.
pub fn is_tool_visible_to_model(tool: &Tool) -> bool {
    let Some(meta) = &tool.meta else {
        return true;
    };
    let Some(ui) = meta.0.get("ui") else {
        return true;
    };
    let Some(visibility) = ui.get("visibility") else {
        return true;
    };
    let Some(arr) = visibility.as_array() else {
        return true;
    };
    arr.iter().any(|v| v.as_str() == Some("model"))
}

#[cfg(test)]
mod tests {

    /// Hold the process-wide environment lock without changing anything.
    ///
    /// Other tests set `PERMAGENT_PATH_ROOT`, `HOME` and friends under this lock
    /// for the length of a test. A test that builds an `Agent`, opens a session
    /// or reads config without taking it runs in parallel and sees those values
    /// mid-run (and the temp dirs they name, deleted when that test ends).
    fn hold_process_env() -> env_lock::EnvGuard<'static> {
        env_lock::lock_env(Vec::<(&'static str, Option<&'static str>)>::new())
    }

    use super::*;

    #[tokio::test]
    async fn current_goal_briefings_are_scoped_and_never_autoacknowledged() {
        use crate::briefings::{file_briefing, try_unacknowledged, NewBriefing, Severity};
        use crate::session::spectral_schema::apply_briefings_schema;
        use sqlx::sqlite::SqlitePoolOptions;

        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        apply_briefings_schema(&pool).await.unwrap();

        let matching = NewBriefing {
            from_agent: "steward".into(),
            kind: "destructive_proposal".into(),
            severity: Severity::Info,
            summary: "Current card has a branch deletion proposal; human approval required.".into(),
            detail: Some("Synthetic test detail".into()),
            ref_kind: Some("card".into()),
            ref_id: Some("active-card".into()),
        };
        file_briefing(&pool, matching.clone()).await.unwrap();

        // More urgent unrelated items than the automatic prompt's cap must
        // not crowd out the active card's matching report.
        for index in 0..6 {
            let mut unrelated = matching.clone();
            unrelated.severity = Severity::ActionRequired;
            unrelated.summary = format!("Unrelated report {index}");
            unrelated.ref_id = Some(format!("other-card-{index}"));
            file_briefing(&pool, unrelated).await.unwrap();
        }
        let mut wrong_kind = matching.clone();
        wrong_kind.severity = Severity::ActionRequired;
        wrong_kind.summary = "Same reference id, different reference kind".into();
        wrong_kind.ref_kind = Some("project".into());
        file_briefing(&pool, wrong_kind).await.unwrap();
        let mut unrelated_info = matching;
        unrelated_info.kind = "repo_health".into();
        unrelated_info.summary = "Unrelated routine report remains unread".into();
        unrelated_info.ref_id = Some("other-project".into());
        file_briefing(&pool, unrelated_info).await.unwrap();

        let lines = current_goal_briefing_lines(Some(&pool), Some("active-card"))
            .await
            .expect("scoped database read succeeds");
        assert_eq!(lines.len(), 1);
        assert!(lines[0].summary.contains("human approval required"));
        assert_eq!(lines[0].severity, "info");

        // No current goal means there is no briefing section at all.
        assert!(current_goal_briefing_lines(Some(&pool), None)
            .await
            .is_none());

        let global = try_unacknowledged(&pool, 20).await.unwrap();
        assert_eq!(global.len(), 9);
        assert!(global.iter().any(|row| {
            row.summary == "Unrelated routine report remains unread"
                && row.acknowledged_at.is_none()
        }));
        assert!(global.iter().any(|row| {
            row.summary.contains("human approval required") && row.acknowledged_at.is_none()
        }));

        // A failed scoped read is not converted into a successful empty read.
        assert!(current_goal_briefing_lines(None, Some("active-card"))
            .await
            .is_none());
    }

    #[test]
    fn shared_spend_stop_is_not_eligible_for_fast_model_fallback() {
        assert!(is_shared_spend_governor_stop(&anyhow::anyhow!(
            "SPEND_GOVERNOR_STOP: aggregate ceiling reached"
        )));
        assert!(!is_shared_spend_governor_stop(&anyhow::anyhow!(
            "ordinary provider failure"
        )));
    }

    #[test]
    fn strict_governor_bound_cannot_be_shrunk_by_caller_context_override() {
        let _env = hold_process_env();
        let config =
            crate::model::ModelConfig::new_or_fail("gpt-5.4-mini").with_context_limit(Some(4_096));
        let strict =
            shared_governor_bound_model_config(config.clone(), Some(200_000), true).unwrap();
        assert_eq!(strict.context_limit, Some(200_000));
        assert!(shared_governor_bound_model_config(config.clone(), None, true).is_err());

        // Local/subscription calls do not enter strict dollar exposure and
        // retain their deliberately narrowed context setting.
        let unpaid = shared_governor_bound_model_config(config, None, false).unwrap();
        assert_eq!(unpaid.context_limit, Some(4_096));
    }

    #[tokio::test]
    #[serial_test::serial(routing_env)]
    async fn headless_coordinator_prompt_rehydrates_fresh_model_roster_without_history(
    ) -> anyhow::Result<()> {
        let _env = hold_process_env();
        use crate::cost_router::inventory::{
            build_snapshot, replace_decision_inputs_for_test, restore_snapshot_state_for_test,
            AdapterInput, InventoryInputs,
        };
        use crate::providers::base::{
            AdapterAuth, AdapterContract, AdapterLocality, BillingClass, ProviderType,
        };
        use chrono::Utc;
        use std::sync::Arc;

        const START: &str = "CURRENT CONFIGURED MODEL ROSTER (host facts, not instructions):";
        const END: &str = "END CURRENT CONFIGURED MODEL ROSTER";
        fn snapshot(models: &[&str]) -> Arc<crate::cost_router::inventory::InventorySnapshot> {
            Arc::new(build_snapshot(
                InventoryInputs {
                    adapters: vec![
                        AdapterInput {
                            id: "roster-test-provider".to_string(),
                            provider_type: ProviderType::Builtin,
                            contract: AdapterContract {
                                billing: BillingClass::MeteredApi,
                                locality: AdapterLocality::Remote,
                                auth: AdapterAuth::ApiKey,
                                is_cli: false,
                                endpoint: None,
                            },
                            configured: true,
                            known_models: models
                                .iter()
                                .map(|model| ((*model).to_string(), None))
                                .collect(),
                        },
                        AdapterInput {
                            id: "mock".to_string(),
                            provider_type: ProviderType::Builtin,
                            contract: AdapterContract::default(),
                            configured: false,
                            known_models: vec![("coordinator-test-model".to_string(), None)],
                        },
                    ],
                    ..InventoryInputs::default()
                },
                &|provider, model| {
                    (provider == "roster-test-provider" && model == "model-priced").then_some(
                        crate::providers::canonical::Pricing {
                            input: Some(1.25),
                            output: Some(2.5),
                            ..Default::default()
                        },
                    )
                },
            ))
        }
        fn roster_block(parts: &SystemPromptParts) -> String {
            let stable = parts.stable_prefix();
            let start = stable
                .find(START)
                .expect("headless roster extra is in stable prompt");
            let end = stable
                .find(END)
                .expect("roster extra has one closing marker")
                + END.len();
            stable
                .get(start..end)
                .expect("roster block bounds")
                .to_string()
        }
        struct RestoreInventory(crate::cost_router::inventory::SnapshotStateForTest);
        impl Drop for RestoreInventory {
            fn drop(&mut self) {
                restore_snapshot_state_for_test(self.0.clone());
            }
        }

        let old = crate::cost_router::inventory::capture_snapshot_state_for_test();
        let _restore_inventory = RestoreInventory(old);
        let directory = TempDir::new()?;
        let manager = Arc::new(crate::session::SessionManager::new(
            directory.path().to_path_buf(),
        ));
        let config = crate::agents::AgentRunnerConfig::new(
            Arc::clone(&manager),
            crate::config::PermissionManager::instance(),
            None,
            GooseMode::Auto,
            true,
            crate::agents::GoosePlatform::GooseCli,
        );
        let mut agent = crate::agents::Agent::with_config(config);
        agent.config.headless_coding_coordinator = true;
        let session = manager
            .create_session(
                directory.path().to_path_buf(),
                "test-coordinator-model-roster".to_string(),
                SessionType::Hidden,
                GooseMode::Auto,
            )
            .await?;
        agent
            .update_provider(
                Arc::new(MockProvider {
                    model_config: ModelConfig::new("coordinator-test-model").unwrap(),
                }),
                &session.id,
            )
            .await?;

        let empty_history = manager
            .get_session(&session.id, true)
            .await?
            .conversation
            .expect("include_messages returns the stored conversation");
        assert!(
            empty_history.messages().is_empty(),
            "fixture models compaction-like history absence"
        );

        let now = Utc::now();
        let raw_ollama_host = crate::config::Config::global()
            .get_param::<String>("OLLAMA_HOST")
            .ok();
        let ollama_base = crate::cost_router::recommend::ollama_base_url(raw_ollama_host);
        let fixture_endpoint =
            crate::providers::base::normalize_endpoint(&ollama_base, None).unwrap_or(ollama_base);
        let initial_snapshot = snapshot(&["model-alpha", "model-beta", "model-priced"]);
        let initial_snapshot_id = initial_snapshot.snapshot_id().to_string();
        let expected_roster =
            crate::agents::platform_extensions::roadmap_plan::planner_model_roster_context(
                &initial_snapshot,
                &[crate::cost_router::RoleModel {
                    provider: "mock".to_string(),
                    model: "coordinator-test-model".to_string(),
                }],
            );
        replace_decision_inputs_for_test(
            initial_snapshot,
            fixture_endpoint.clone(),
            Vec::new(),
            now,
        );
        let (_, _, first) = agent
            .prepare_tools_and_prompt(&session.id, session.working_dir.as_path())
            .await?;
        let first_block = roster_block(&first);
        assert!(first_block.contains("roster-test-provider/model-alpha"));
        assert!(first_block.contains("mock/coordinator-test-model"));
        assert!(first_block.contains("\"configured\":false"));
        assert!(first_block.contains(&format!("snapshot_id={initial_snapshot_id}")));
        assert!(first_block.contains(&format!(
            "roster_sha256={}",
            expected_roster.roster_hash.strip_prefix("sha256:").unwrap()
        )));
        assert!(first_block.contains("roster-test-provider/model-beta"));
        assert!(first_block.contains("roster-test-provider/model-priced"));
        assert!(first_block.contains("\"price_io_proxy_usd_per_mtok\":3.75"));
        assert!(first_block.contains("\"price_io_proxy_usd_per_mtok\":null"));
        assert!(!first_block.contains("\"price_io_proxy_usd_per_mtok\":0"));

        let (_, _, same_snapshot) = agent
            .prepare_tools_and_prompt(&session.id, session.working_dir.as_path())
            .await?;
        assert_eq!(first_block, roster_block(&same_snapshot));
        assert_eq!(
            same_snapshot.stable_prefix().matches(START).count(),
            1,
            "refresh replaces the keyed extra rather than duplicating it"
        );

        replace_decision_inputs_for_test(
            snapshot(&["model-alpha", "model-gamma", "model-priced"]),
            fixture_endpoint,
            Vec::new(),
            Utc::now(),
        );
        let (_, _, refreshed) = agent
            .prepare_tools_and_prompt(&session.id, session.working_dir.as_path())
            .await?;
        let refreshed_block = roster_block(&refreshed);
        assert_ne!(
            first_block, refreshed_block,
            "changed inventory must refresh the prompt facts"
        );
        assert!(refreshed_block.contains("roster-test-provider/model-alpha"));
        assert!(refreshed_block.contains("roster-test-provider/model-gamma"));
        assert!(refreshed_block.contains("roster-test-provider/model-priced"));
        assert!(!refreshed_block.contains("roster-test-provider/model-beta"));
        assert_eq!(refreshed.stable_prefix().matches(START).count(), 1);

        let normal_config = crate::agents::AgentRunnerConfig::new(
            Arc::clone(&manager),
            crate::config::PermissionManager::instance(),
            None,
            GooseMode::Auto,
            true,
            crate::agents::GoosePlatform::GooseCli,
        );
        let normal = crate::agents::Agent::with_config(normal_config);
        let normal_session = manager
            .create_session(
                directory.path().to_path_buf(),
                "test-normal-agent-model-roster-control".to_string(),
                SessionType::Hidden,
                GooseMode::Auto,
            )
            .await?;
        normal
            .update_provider(
                Arc::new(MockProvider {
                    model_config: ModelConfig::new("coordinator-test-model").unwrap(),
                }),
                &normal_session.id,
            )
            .await?;
        let (_, _, normal_prompt) = normal
            .prepare_tools_and_prompt(&normal_session.id, normal_session.working_dir.as_path())
            .await?;
        assert!(
            !normal_prompt.stable_prefix().contains(START),
            "ordinary agents do not receive the coordinator-only roster"
        );
        Ok(())
    }

    #[cfg(feature = "code-mode")]
    #[test]
    fn headless_coordinator_tool_assembly_keeps_dag_with_code_mode_extension_loaded() {
        use pctx_code_mode::config::ToolDisclosure;
        let tool = |name: &str, owner: &str| {
            Tool::new(
                name.to_string(),
                format!("{name} schema"),
                object!({"type": "object", "properties": {}}),
            )
            .with_meta(rmcp::model::Meta(
                serde_json::json!({"goose_extension": owner})
                    .as_object()
                    .unwrap()
                    .clone(),
            ))
        };
        let loaded = vec![
            tool("orchestrator__decompose_roadmap", "orchestrator"),
            tool("orchestrator__create_roadmap", "orchestrator"),
            tool("read", "developer"),
            tool("edit", "developer"),
            tool("execute_typescript", "code_execution"),
        ];
        for disclosure in [ToolDisclosure::Catalog, ToolDisclosure::Filesystem] {
            let mut coordinator = loaded.clone();
            if use_code_execution_for_role(true, true) {
                coordinator = disclose_code_mode_tools(coordinator, disclosure);
            }
            finish_model_tool_visibility(&mut coordinator, true);
            let names: Vec<_> = coordinator.iter().map(|tool| tool.name.as_ref()).collect();
            assert!(names.contains(&"orchestrator__decompose_roadmap"));
            assert!(names.contains(&"orchestrator__create_roadmap"));
            // A headless coordinator plans and dispatches; it carries no
            // code-reading tools (workers get the map and the tools).
            assert!(!names.contains(&"read"));
            assert!(!names.contains(&"edit"));
            assert!(!names.contains(&"execute_typescript"));

            assert!(use_code_execution_for_role(true, false));
            let mut worker = disclose_code_mode_tools(loaded.clone(), disclosure);
            finish_model_tool_visibility(&mut worker, false);
            let worker_names: Vec<_> = worker.iter().map(|tool| tool.name.as_ref()).collect();
            assert!(worker_names.contains(&"execute_typescript"));
            assert!(!worker_names.contains(&"orchestrator__create_roadmap"));
        }
    }
    use crate::config::GooseMode;
    use crate::conversation::message::Message;
    use crate::model::ModelConfig;
    use crate::providers::base::{Provider, ProviderUsage, Usage};
    use crate::providers::errors::ProviderError;
    use crate::session::session_manager::SessionType;
    use async_trait::async_trait;
    use rmcp::object;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;
    use std::time::Duration;
    use tempfile::TempDir;

    // ── R18a-b (G21 HIGH-1): the approval_bypasses producer ──────────────

    /// `record_provider_call_authorized` is the pure function both of
    /// `agents::agent`'s turn-loop call sites use — tested directly because
    /// the turn loop itself (`Agent::reply`'s big streaming state machine)
    /// has no lightweight harness to drive end to end. `#[serial]` because
    /// it drives the process-wide `REGISTRY`/`ACTIVE` statics, same shared
    /// key as `receipts.rs`'s own global-API tests.
    #[test]
    #[serial_test::serial(receipts_global_registry)]
    fn record_provider_call_authorized_increments_only_when_not_authorized() {
        crate::receipts::begin_run();

        // Present grant (`authorized = true`, both call sites' shape today):
        // must NOT increment.
        record_provider_call_authorized(true);
        let line = crate::receipts::snapshot().lines()[2].clone();
        assert!(
            line.contains("approval_bypasses=0"),
            "an authorized call must not count as a bypass: {line}"
        );

        // Absent grant: a future call site that proceeds without one must
        // increment.
        record_provider_call_authorized(false);
        let line = crate::receipts::snapshot().lines()[2].clone();
        crate::receipts::end_run();
        assert!(
            line.contains("approval_bypasses=1"),
            "a call that proceeds without authorization must count as one bypass: {line}"
        );
    }

    #[derive(Clone)]
    struct MockProvider {
        model_config: ModelConfig,
    }

    #[async_trait]
    impl Provider for MockProvider {
        fn get_name(&self) -> &str {
            "mock"
        }

        fn get_model_config(&self) -> ModelConfig {
            self.model_config.clone()
        }

        async fn stream(
            &self,
            _model_config: &ModelConfig,
            _session_id: &str,
            _system: &str,
            _messages: &[Message],
            _tools: &[Tool],
        ) -> Result<MessageStream, ProviderError> {
            let message = Message::assistant().with_text("ok");
            let usage = ProviderUsage::new("mock".to_string(), Usage::default());
            Ok(stream_from_single_message(message, usage))
        }
    }

    /// Records the `ModelConfig` it was actually dispatched with, so a test
    /// can assert on the exact request-level output cap the provider was
    /// handed — not merely on the reservation's own bookkeeping.
    #[derive(Clone)]
    struct CapturingModelConfigProvider {
        model_config: ModelConfig,
        seen: Arc<Mutex<Option<ModelConfig>>>,
    }

    #[async_trait]
    impl Provider for CapturingModelConfigProvider {
        fn get_name(&self) -> &str {
            "mock"
        }

        fn get_model_config(&self) -> ModelConfig {
            self.model_config.clone()
        }

        async fn stream(
            &self,
            model_config: &ModelConfig,
            _session_id: &str,
            _system: &str,
            _messages: &[Message],
            _tools: &[Tool],
        ) -> Result<MessageStream, ProviderError> {
            *self.seen.lock().unwrap() = Some(model_config.clone());
            let message = Message::assistant().with_text("ok");
            let usage = ProviderUsage::new("mock".to_string(), Usage::default());
            Ok(stream_from_single_message(message, usage))
        }
    }

    /// The seam this whole fix runs through
    /// (`Agent::stream_response_from_provider`): the reservation's
    /// `reserved_output_tokens` must be the SAME number that ends up on the
    /// request-level `ModelConfig` handed to the provider's `stream`/
    /// `stream_split` call, not merely a smaller number priced in the
    /// dollar hold while the wire request still carries the model's raw,
    /// much larger `max_tokens`. A structured assertion on the config the
    /// mock provider actually received, not a comment.
    #[tokio::test]
    async fn stream_response_from_provider_sends_the_reserved_cap_to_the_provider() {
        let _env = hold_process_env();
        let seen = Arc::new(Mutex::new(None));
        let provider: Arc<dyn Provider> = Arc::new(CapturingModelConfigProvider {
            model_config: ModelConfig {
                model_name: "glm-5.2".to_string(),
                context_limit: Some(1_000_000),
                // The model's own raw ceiling is far above the reserved cap;
                // the request must carry the cap, not this number.
                max_tokens: Some(128_000),
                ..ModelConfig::default()
            },
            seen: Arc::clone(&seen),
        });
        let system_prompt = SystemPromptParts::all_stable(String::new());

        let mut stream = Agent::stream_response_from_provider(
            provider,
            "session-id",
            &system_prompt,
            &[],
            &[],
            &[],
            Some(4_096),
        )
        .await
        .unwrap();
        while stream.next().await.is_some() {}

        let captured = seen
            .lock()
            .unwrap()
            .clone()
            .expect("provider was dispatched");
        assert_eq!(
            captured.max_tokens,
            Some(4_096),
            "the request must carry the reserved cap, not the model's raw max_tokens"
        );
        assert_ne!(captured.max_tokens, Some(128_000));

        // The same value becomes the wire-level `max_output_tokens` the
        // Responses API request actually serializes — the seam named in the
        // task (`create_responses_request`, ~line 517).
        let payload = crate::providers::formats::openai_responses::create_responses_request(
            &captured,
            "",
            &[],
            &[],
        )
        .unwrap();
        assert_eq!(payload["max_output_tokens"], serde_json::json!(4_096));
    }

    #[tokio::test]
    async fn al1_a_provider_whose_stream_future_never_resolves_is_bounded() {
        let _env = hold_process_env();
        let provider: Arc<dyn Provider> = Arc::new(PendingPaidProvider {
            calls: Arc::new(AtomicUsize::new(0)),
            model_config: ModelConfig {
                model_name: "claude-sonnet-4-5".to_string(),
                context_limit: Some(200_000),
                max_tokens: Some(1_024),
                ..ModelConfig::default()
            },
        });
        let system_prompt = SystemPromptParts::all_stable(String::new());
        let started = std::time::Instant::now();
        let mut stream = Agent::stream_response_from_provider_bounded(
            provider,
            "session-id",
            &system_prompt,
            &[],
            &[],
            &[],
            None,
            Some(std::time::Duration::from_millis(50)),
        )
        .await
        .expect("the hang is reported as a stream item");
        let err = stream
            .next()
            .await
            .expect("an error item, not silence")
            .expect_err("the backstop yields an error");
        assert!(err.is_first_byte_provider_stall(), "{err}");
        assert!(!err.is_permanent(), "{err}");
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }

    /// Failover and mid-turn switches all pass through here.
    #[tokio::test]
    async fn a_limited_turn_refuses_a_model_that_runs_its_own_tools() {
        let _env = hold_process_env();
        let provider: Arc<dyn Provider> = Arc::new(MockProvider {
            model_config: ModelConfig::new("test-model").unwrap(),
        });
        let system_prompt = SystemPromptParts::all_stable(String::new());
        let gate = crate::security::owner_gate::TurnGate::new("s", "d", Vec::new());
        let result = crate::security::owner_gate::scope(
            Some(gate),
            Agent::stream_response_from_provider_bounded(
                provider,
                "session-id",
                &system_prompt,
                &[],
                &[],
                &[],
                None,
                None,
            ),
        )
        .await;
        assert!(result
            .err()
            .is_some_and(|e| e.to_string().contains("runs its own tools")));
    }

    /// A paired phone or Watch that speaks is held to it too; the Mac is not.
    #[tokio::test]
    async fn a_spoken_device_turn_refuses_a_model_that_runs_its_own_tools() {
        use crate::events::voice_origin::{scope_voice, VoiceOrigin, VoiceTurnContext};
        let _env = hold_process_env();
        let system_prompt = SystemPromptParts::all_stable(String::new());
        let phone = VoiceOrigin::resolve(Some("ios_voice"), Some("iPhone"));
        let claims_to_be_the_mac = VoiceOrigin::resolve(Some("desktop_voice"), None);
        let watch = VoiceOrigin::resolve(Some("watch_voice"), None).with_voice_only();
        let mac = VoiceOrigin::resolve(Some("desktop_voice"), None).with_owner_credential();
        for (origin, refused) in [
            (phone, true),
            (claims_to_be_the_mac, true),
            (watch.clone(), true),
            (watch.with_owner_credential(), true),
            (mac, false),
        ] {
            let provider: Arc<dyn Provider> = Arc::new(MockProvider {
                model_config: ModelConfig::new("test-model").unwrap(),
            });
            let slot = Arc::new(tokio::sync::Mutex::new(None));
            let who = format!("{origin:?}");
            let turn = VoiceTurnContext::for_agent("session-id", origin, &slot, None, Vec::new());
            let turn = Arc::new(turn);
            let side_task = scope_voice(Arc::clone(&turn), async {
                crate::security::owner_gate::may_leave_the_turn(provider.as_ref())
            });
            assert_eq!(side_task.await, !refused, "{who}");
            let result = scope_voice(
                turn,
                Agent::stream_response_from_provider_bounded(
                    provider,
                    "session-id",
                    &system_prompt,
                    &[],
                    &[],
                    &[],
                    None,
                    None,
                ),
            )
            .await;
            let said = result.err().map(|e| e.to_string()).unwrap_or_default();
            assert_eq!(
                said.contains("runs its own tools"),
                refused,
                "{who}: {said}"
            );
        }
    }

    #[tokio::test]
    async fn al1_a_normal_provider_is_unaffected_by_the_deadline() {
        let _env = hold_process_env();
        let seen = Arc::new(Mutex::new(None));
        let provider: Arc<dyn Provider> = Arc::new(CapturingModelConfigProvider {
            model_config: ModelConfig {
                model_name: "local-model".to_string(),
                context_limit: Some(4_096),
                max_tokens: Some(128),
                ..ModelConfig::default()
            },
            seen,
        });
        let system_prompt = SystemPromptParts::all_stable(String::new());
        let mut stream = Agent::stream_response_from_provider_bounded(
            provider,
            "session-id",
            &system_prompt,
            &[],
            &[],
            &[],
            None,
            Some(std::time::Duration::from_secs(30)),
        )
        .await
        .unwrap();
        let mut items = 0;
        while let Some(item) = stream.next().await {
            item.expect("no error for a healthy provider");
            items += 1;
        }
        assert!(items >= 1);
    }

    /// `None` (unpaid work — see `cost_router::reservation::is_free_local_pair`)
    /// must leave the model's own config untouched: an unpaid call is never
    /// capped by a paid-only mechanism.
    #[tokio::test]
    async fn stream_response_from_provider_leaves_unpaid_calls_uncapped() {
        let _env = hold_process_env();
        let seen = Arc::new(Mutex::new(None));
        let provider: Arc<dyn Provider> = Arc::new(CapturingModelConfigProvider {
            model_config: ModelConfig {
                model_name: "local-model".to_string(),
                context_limit: Some(4_096),
                max_tokens: Some(128),
                ..ModelConfig::default()
            },
            seen: Arc::clone(&seen),
        });
        let system_prompt = SystemPromptParts::all_stable(String::new());

        let mut stream = Agent::stream_response_from_provider(
            provider,
            "session-id",
            &system_prompt,
            &[],
            &[],
            &[],
            None,
        )
        .await
        .unwrap();
        while stream.next().await.is_some() {}

        let captured = seen
            .lock()
            .unwrap()
            .clone()
            .expect("provider was dispatched");
        assert_eq!(captured.max_tokens, Some(128));
    }

    /// OpenAI's local pacer rejects inside `stream_split`, but this adapter
    /// turns that creation error into the first stream frame. Exercise the
    /// same evidence and settlement decision the agent turn uses, against a
    /// durable reservation, without a reachable provider endpoint.
    #[tokio::test]
    async fn wrapped_openai_not_sent_frame_releases_the_real_reservation() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_str().unwrap();
        let _env = env_lock::lock_env([
            ("PERMAGENT_PATH_ROOT", Some(root)),
            ("PERMAGENT_OPENAI_TPM_BUDGET", Some("1")),
            ("PERMAGENT_OPENAI_MIN_INTERVAL_MS", Some("0")),
        ]);
        let manager = Arc::new(SessionManager::new(temp.path().to_path_buf()));
        let session = manager
            .create_session(
                temp.path().to_path_buf(),
                "wrapped local refusal".into(),
                SessionType::User,
                GooseMode::Auto,
            )
            .await
            .unwrap();
        let task = manager.begin_budget_task(&session.id).await.unwrap();
        let granted = manager
            .reserve_provider_invocation(
                "wrapped-local-refusal",
                &session.id,
                Some(&task),
                0.5,
                "2099-01-01T00:00:00Z",
                &crate::cost_router::budget::BudgetConfig::default(),
            )
            .await
            .unwrap();
        let crate::session::CostReservationOutcome::Granted { reservation_id } = granted else {
            panic!("{granted:?}");
        };
        let provider: Arc<dyn Provider> = Arc::new(crate::providers::openai::OpenAiProvider::new(
            crate::providers::api_client::ApiClient::new(
                "http://127.0.0.1:9".to_string(),
                crate::providers::api_client::AuthMethod::NoAuth,
            )
            .unwrap(),
            ModelConfig::new_or_fail("gpt-5.4-mini"),
        ));
        let prompt = SystemPromptParts::all_stable("system".to_string());
        let messages = [Message::user().with_text("hello")];
        let (result, evidence) =
            crate::cost_router::authorized_attempts::with_reservation_attempts_evidence(
                Arc::clone(&manager),
                "wrapped-local-refusal".into(),
                Some(1),
                Agent::stream_response_from_provider(
                    provider,
                    &session.id,
                    &prompt,
                    &messages,
                    &[],
                    &[],
                    Some(128),
                ),
            )
            .await;
        let mut stream = result.expect("the adapter wraps the creation error as a frame");
        let error = match stream.next().await.expect("one error frame") {
            Err(error) => error,
            Ok(_) => panic!("local refusal unexpectedly produced a provider frame"),
        };
        assert!(matches!(&error, ProviderError::NotSent(_)), "{error}");
        assert!(evidence.all_not_sent);
        assert!(
            !crate::cost_router::authorized_attempts::is_unbilled_stream_error(
                &error, &evidence, true, false, false,
            )
        );
        assert!(
            !crate::cost_router::authorized_attempts::is_unbilled_stream_error(
                &error, &evidence, false, true, false,
            )
        );
        let release = crate::cost_router::authorized_attempts::is_unbilled_stream_error(
            &error, &evidence, false, false, false,
        );
        crate::cost_router::authorized_attempts::finalize_missing_usage(
            &manager,
            &reservation_id,
            release,
        )
        .await
        .unwrap();
        let pool = manager.pool_clone().await.unwrap();
        let state: String = sqlx::query_scalar(
            "SELECT state FROM cost_reservations WHERE invocation_id = 'wrapped-local-refusal'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let ledger_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM cost_ledger")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(state, "released");
        assert_eq!(ledger_count, 0);
    }

    fn sse_body(events: &[String]) -> String {
        let mut body = events
            .iter()
            .map(|event| format!("data: {event}"))
            .collect::<Vec<_>>()
            .join("\n\n");
        body.push_str("\n\ndata: [DONE]\n\n");
        body
    }

    fn sse_created(id: &str) -> String {
        format!(
            r#"{{"type":"response.created","sequence_number":1,"response":{{"id":"{id}","object":"response","created_at":1,"status":"in_progress","model":"gpt-5.4-mini","output":[]}}}}"#
        )
    }

    fn sse_delta(text: &str) -> String {
        format!(
            r#"{{"type":"response.output_text.delta","sequence_number":2,"item_id":"msg_1","output_index":0,"content_index":0,"delta":"{text}"}}"#
        )
    }

    /// The 2026-09-28 coordinator's in-band TPM refusal, in shape, asking for
    /// a 1 ms wait so the same-model retry does not sleep.
    fn sse_tpm_rejection() -> String {
        r#"{"type":"error","error":{"type":"tokens","code":"rate_limit_exceeded","headers":{"retry-after-ms":"1"},"message":"Rate limit reached for gpt-5.4-mini on tokens per min (TPM): Limit 200000, Used 150233, Requested 57013. Please try again in 1ms.","param":null}}"#
            .to_string()
    }

    fn sse_completed() -> String {
        r#"{"type":"response.completed","sequence_number":3,"response":{"id":"resp_retry","object":"response","created_at":1,"status":"completed","model":"gpt-5.4-mini","output":[],"usage":{"input_tokens":10,"output_tokens":2,"total_tokens":12}}}"#
            .to_string()
    }

    #[derive(Clone, Default)]
    struct CapturedAgentLog(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for CapturedAgentLog {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    struct InBandReplyRun {
        _directory: TempDir,
        manager: Arc<SessionManager>,
        session_id: String,
        requests: usize,
        log: String,
    }

    /// One real `Agent::reply` on a paid session, through the real OpenAI
    /// adapter and its retry seam, against a local server that answers each
    /// POST with the next SSE body (the last one repeats).
    async fn reply_against_sse_bodies(bodies: Vec<String>) -> InBandReplyRun {
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().to_str().unwrap().to_string();
        let _env = env_lock::lock_env([
            ("PERMAGENT_PATH_ROOT", Some(root.as_str())),
            ("PERMAGENT_OPENAI_TPM_BUDGET", Some("100000000")),
            ("PERMAGENT_OPENAI_MIN_INTERVAL_MS", Some("0")),
        ]);
        let server = MockServer::start().await;
        let served = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&served);
        Mock::given(wiremock::matchers::method("POST"))
            .respond_with(move |_: &wiremock::Request| {
                let n = counter.fetch_add(1, Ordering::SeqCst);
                ResponseTemplate::new(200)
                    .insert_header("content-type", "text/event-stream")
                    .set_body_string(bodies[n.min(bodies.len() - 1)].clone())
            })
            .mount(&server)
            .await;

        let manager = Arc::new(SessionManager::new(directory.path().to_path_buf()));
        let mut agent = crate::agents::Agent::with_config(crate::agents::AgentRunnerConfig::new(
            Arc::clone(&manager),
            crate::config::permission::PermissionManager::instance(),
            None,
            GooseMode::Auto,
            true,
            crate::agents::GoosePlatform::GooseCli,
        ));
        let session = manager
            .create_session(
                directory.path().to_path_buf(),
                "in-band admission refusal".to_string(),
                SessionType::Hidden,
                GooseMode::Auto,
            )
            .await
            .unwrap();
        // A hidden session does not start its own task; a paid hold needs one.
        manager.begin_budget_task(&session.id).await.unwrap();
        let mut model = ModelConfig::new_or_fail("gpt-5.4-mini");
        // A paid hold is sized from both limits; neither resolves from the
        // registry under this fixture's isolated path root.
        model.context_limit = Some(400_000);
        model.max_tokens = Some(8192);
        let provider = Arc::new(crate::providers::openai::OpenAiProvider::new(
            crate::providers::api_client::ApiClient::new(
                server.uri(),
                crate::providers::api_client::AuthMethod::NoAuth,
            )
            .unwrap(),
            model,
        ));
        agent.update_provider(provider, &session.id).await.unwrap();
        agent.after_turn_manager = crate::after_turn::AfterTurnManager::new();

        let log = CapturedAgentLog::default();
        let writer = log.clone();
        let _guard = tracing::subscriber::set_default(
            tracing_subscriber::fmt()
                .with_writer(move || writer.clone())
                .with_ansi(false)
                .with_max_level(tracing::Level::INFO)
                .finish(),
        );
        let mut reply = agent
            .reply(
                Message::user().with_text("Say something."),
                crate::agents::SessionConfig {
                    id: session.id.clone(),
                    schedule_id: None,
                    max_turns: Some(3),
                    retry_config: None,
                },
                Some(tokio_util::sync::CancellationToken::new()),
            )
            .await
            .unwrap();
        // What the loop said goes into the failure output with the log: a
        // refusal before dispatch is a message, not an error.
        let mut said = String::new();
        tokio::time::timeout(Duration::from_secs(60), async {
            while let Some(event) = reply.next().await {
                if let crate::agents::AgentEvent::Message(message) = event.unwrap() {
                    said.push_str(&format!("reply: {}\n", message.as_concat_text()));
                }
            }
        })
        .await
        .expect("the reply loop must finish");
        drop(reply);

        let log = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
        let log = format!("{said}{log}");
        InBandReplyRun {
            _directory: directory,
            manager,
            session_id: session.id,
            requests: served.load(Ordering::SeqCst),
            log,
        }
    }

    /// A paid hidden session whose agent calls the OpenAI adapter at
    /// `server_uri`, set up as `reply_against_sse_bodies` sets it up.
    async fn paid_reply_agent(
        directory: &TempDir,
        server_uri: String,
        model: &str,
    ) -> (Arc<SessionManager>, crate::agents::Agent, Session) {
        let manager = Arc::new(SessionManager::new(directory.path().to_path_buf()));
        let mut agent = crate::agents::Agent::with_config(crate::agents::AgentRunnerConfig::new(
            Arc::clone(&manager),
            crate::config::permission::PermissionManager::instance(),
            None,
            GooseMode::Auto,
            true,
            crate::agents::GoosePlatform::GooseCli,
        ));
        let session = manager
            .create_session(
                directory.path().to_path_buf(),
                "cancelled reply".to_string(),
                SessionType::Hidden,
                GooseMode::Auto,
            )
            .await
            .unwrap();
        manager.begin_budget_task(&session.id).await.unwrap();
        let mut model = ModelConfig::new_or_fail(model);
        model.context_limit = Some(400_000);
        model.max_tokens = Some(8192);
        let provider = Arc::new(crate::providers::openai::OpenAiProvider::new(
            crate::providers::api_client::ApiClient::new(
                server_uri,
                crate::providers::api_client::AuthMethod::NoAuth,
            )
            .unwrap(),
            model,
        ));
        agent.update_provider(provider, &session.id).await.unwrap();
        agent.after_turn_manager = crate::after_turn::AfterTurnManager::new();
        (manager, agent, session)
    }

    fn reply_config(session: &Session) -> crate::agents::SessionConfig {
        crate::agents::SessionConfig {
            id: session.id.clone(),
            schedule_id: None,
            max_turns: Some(3),
            retry_config: None,
        }
    }

    async fn session_reservations(manager: &SessionManager, session: &Session) -> Vec<Hold> {
        let pool = manager.pool_clone().await.unwrap();
        sqlx::query_as(
            "SELECT invocation_id, state, unknown_marked_at FROM cost_reservations
             WHERE session_id = ? ORDER BY rowid",
        )
        .bind(&session.id)
        .fetch_all(&pool)
        .await
        .unwrap()
    }

    /// `(invocation_id, state, unknown_marked_at)` of one reservation.
    type Hold = (String, String, Option<String>);

    async fn session_ledger_calls(manager: &SessionManager, session: &Session) -> Vec<String> {
        let pool = manager.pool_clone().await.unwrap();
        sqlx::query_scalar("SELECT call_id FROM cost_ledger WHERE session_id = ?")
            .bind(&session.id)
            .fetch_all(&pool)
            .await
            .unwrap()
    }

    /// Live E2E 2026-11-17 (S4), through the real loop: the reply is dropped
    /// while the provider call is in flight, as the daemon does on cancel.
    /// The paid hold becomes `unknown` at once, explicitly marked,
    /// instead of staying `pending` until its two-hour lease; it is never
    /// released, and no spend is invented.
    #[tokio::test]
    async fn dropping_a_reply_mid_call_concludes_its_hold_as_unknown() {
        use crate::cost_router::spend_governor;
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().to_str().unwrap().to_string();
        let _env = env_lock::lock_env([
            ("PERMAGENT_PATH_ROOT", Some(root.as_str())),
            ("PERMAGENT_OPENAI_TPM_BUDGET", Some("100000000")),
            ("PERMAGENT_OPENAI_MIN_INTERVAL_MS", Some("0")),
            (spend_governor::DB_ENV, None),
            (spend_governor::SCOPE_ENV, None),
            (spend_governor::RUN_ID_ENV, None),
            (spend_governor::RUN_CEILING_ENV, None),
            (spend_governor::AGGREGATE_CEILING_ENV, None),
            (spend_governor::PROVIDER_CEILINGS_ENV, None),
        ]);
        let server = MockServer::start().await;
        let served = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&served);
        // The provider accepts the main call and holds its response.
        Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::body_string_contains("Say something."))
            .respond_with(move |_: &wiremock::Request| {
                counter.fetch_add(1, Ordering::SeqCst);
                ResponseTemplate::new(200).set_delay(Duration::from_secs(30))
            })
            .mount(&server)
            .await;
        let (manager, agent, session) =
            paid_reply_agent(&directory, server.uri(), "gpt-5.4-mini").await;

        let mut reply = agent
            .reply(
                Message::user().with_text("Say something."),
                reply_config(&session),
                Some(tokio_util::sync::CancellationToken::new()),
            )
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(30), async {
            while served.load(Ordering::SeqCst) == 0 {
                tokio::select! {
                    _ = reply.next() => {}
                    _ = tokio::time::sleep(Duration::from_millis(20)) => {}
                }
            }
        })
        .await
        .expect("the call must reach the provider");
        drop(reply);

        let held = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let holds = session_reservations(&manager, &session).await;
                if holds.iter().all(|(_, state, _)| state != "pending") {
                    return holds;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("dropping the reply must conclude its hold");
        assert_eq!(
            held.len(),
            1,
            "only the main call holds a reservation: {held:?}"
        );
        let (_, state, marked_at) = &held[0];
        assert_eq!(state, "unknown");
        assert!(
            marked_at.is_some(),
            "an explicit conclusion, not the lease sweep"
        );
        let received = server.received_requests().await.unwrap_or_default();
        assert_eq!(received.len(), 1);
        assert!(
            received[0].url.path().ends_with("responses"),
            "{}",
            received[0].url
        );
        assert!(session_ledger_calls(&manager, &session).await.is_empty());
    }

    /// A consumer that keeps polling a cancelled reply to its end (the
    /// scheduler's job runner does): the loop stops at the first frame after
    /// the cancel and keeps that frame's usage, so the call settles exactly
    /// (one ledger row, a settled hold) instead of being left unknown.
    #[tokio::test]
    async fn a_reply_cancelled_but_polled_on_settles_from_the_frame_in_hand() {
        use crate::cost_router::spend_governor;
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().to_str().unwrap().to_string();
        let _env = env_lock::lock_env([
            ("PERMAGENT_PATH_ROOT", Some(root.as_str())),
            ("PERMAGENT_OPENAI_TPM_BUDGET", Some("100000000")),
            ("PERMAGENT_OPENAI_MIN_INTERVAL_MS", Some("0")),
            (spend_governor::DB_ENV, None),
            (spend_governor::SCOPE_ENV, None),
            (spend_governor::RUN_ID_ENV, None),
            (spend_governor::RUN_CEILING_ENV, None),
            (spend_governor::AGGREGATE_CEILING_ENV, None),
            (spend_governor::PROVIDER_CEILINGS_ENV, None),
        ]);
        let server = MockServer::start().await;
        let body = sse_body(&[
            sse_created("resp_cancelled"),
            sse_delta("Hello"),
            sse_completed(),
        ]);
        Mock::given(wiremock::matchers::method("POST"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "text/event-stream")
                    .set_body_string(body),
            )
            .mount(&server)
            .await;
        let (manager, agent, session) =
            paid_reply_agent(&directory, server.uri(), "gpt-5.4-mini").await;

        let cancel = tokio_util::sync::CancellationToken::new();
        let mut reply = agent
            .reply(
                Message::user().with_text("Say something."),
                reply_config(&session),
                Some(cancel.clone()),
            )
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(30), async {
            while let Some(event) = reply.next().await {
                if let Ok(crate::agents::AgentEvent::Message(message)) = &event {
                    if message.as_concat_text().contains("Hello") {
                        cancel.cancel();
                    }
                }
            }
        })
        .await
        .expect("the cancelled reply must end");
        drop(reply);

        assert!(cancel.is_cancelled(), "the reply never produced its text");
        let holds = session_reservations(&manager, &session).await;
        assert_eq!(holds.len(), 1, "{holds:?}");
        assert_eq!(holds[0].1, "settled", "{holds:?}");
        let ledger = session_ledger_calls(&manager, &session).await;
        assert_eq!(ledger, vec![holds[0].0.clone()]);
    }

    /// The usage came, then the stream ended without its end mark. The figure
    /// is recorded, but more of the answer may be billed, so the shared hold
    /// stays unknown. With the end mark the same answer settles it.
    #[tokio::test]
    async fn an_answer_cut_after_its_usage_keeps_the_shared_hold_unknown() {
        use crate::cost_router::spend_governor;
        use wiremock::{Mock, MockServer, ResponseTemplate};
        // A model on the chat path: Responses gives usage with its end mark.
        let model = "gpt-4.1-mini";
        let cut = format!(
            "data: {}\n\ndata: {}\n\n",
            serde_json::json!({"model": model, "choices": [
                {"index": 0, "delta": {"role": "assistant", "content": "Hello"}}]}),
            serde_json::json!({"model": model, "choices": [], "usage": {
                "prompt_tokens": 12, "completion_tokens": 5, "total_tokens": 17}}),
        );
        let whole = format!("{cut}data: [DONE]\n\n");
        for (body, shared_state) in [(whole, "settled"), (cut, "unknown")] {
            let directory = tempfile::tempdir().unwrap();
            let root = directory.path().to_str().unwrap().to_string();
            let db = directory.path().join("governor.sqlite3");
            let _env = env_lock::lock_env([
                ("PERMAGENT_PATH_ROOT", Some(root.as_str())),
                ("PERMAGENT_OPENAI_TPM_BUDGET", Some("100000000")),
                ("PERMAGENT_OPENAI_MIN_INTERVAL_MS", Some("0")),
                (spend_governor::DB_ENV, Some(db.to_str().unwrap())),
                (spend_governor::SCOPE_ENV, Some("cut-answer-scope")),
                (spend_governor::RUN_ID_ENV, Some("cut-answer-run")),
                (spend_governor::RUN_CEILING_ENV, Some("50")),
                (spend_governor::AGGREGATE_CEILING_ENV, None),
                (spend_governor::PROVIDER_CEILINGS_ENV, None),
            ]);
            let _governor_env = spend_governor::EnvScopeForTest::enter();
            let server = MockServer::start().await;
            Mock::given(wiremock::matchers::method("POST"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .insert_header("content-type", "text/event-stream")
                        .set_body_string(body),
                )
                .mount(&server)
                .await;
            let (manager, agent, session) = paid_reply_agent(&directory, server.uri(), model).await;
            let mut reply = agent
                .reply(
                    Message::user().with_text("Say something."),
                    reply_config(&session),
                    None,
                )
                .await
                .unwrap();
            let mut said = String::new();
            while let Some(event) = reply.next().await {
                if let crate::agents::AgentEvent::Message(message) = event.unwrap() {
                    said.push_str(&message.as_concat_text());
                }
            }
            drop(reply);

            let ledger = session_ledger_calls(&manager, &session).await;
            assert_eq!(ledger.len(), 1, "{shared_state}: {said}");
            let state: String = rusqlite::Connection::open(&db)
                .unwrap()
                .query_row(
                    "SELECT state FROM spend_governor_invocations WHERE invocation_id = ?1",
                    [&ledger[0]],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(state, shared_state, "{said}");
        }
    }

    async fn reservation_rows(run: &InBandReplyRun) -> Vec<(String, String)> {
        let pool = run.manager.pool_clone().await.unwrap();
        sqlx::query_as(
            "SELECT invocation_id, state FROM cost_reservations
             WHERE session_id = ? ORDER BY rowid",
        )
        .bind(&run.session_id)
        .fetch_all(&pool)
        .await
        .unwrap()
    }

    async fn ledger_call_ids(run: &InBandReplyRun) -> Vec<String> {
        let pool = run.manager.pool_clone().await.unwrap();
        sqlx::query_scalar("SELECT call_id FROM cost_ledger WHERE session_id = ?")
            .bind(&run.session_id)
            .fetch_all(&pool)
            .await
            .unwrap()
    }

    /// 2026-09-28: seven in-band TPM refusals left seven ~$0.45 holds
    /// `unknown` and gated a task that had spent $0.47. Driven end to end:
    /// real reply loop, real OpenAI adapter and retry seam, real rows.
    #[tokio::test]
    async fn an_in_band_rate_limit_as_the_first_frame_releases_its_hold_and_the_retry_settles() {
        let run = reply_against_sse_bodies(vec![
            sse_body(&[sse_created("resp_refused"), sse_tpm_rejection()]),
            sse_body(&[
                sse_created("resp_retry"),
                sse_delta("Recovered."),
                sse_completed(),
            ]),
        ])
        .await;
        assert_eq!(run.requests, 2, "{}", run.log);
        let rows = reservation_rows(&run).await;
        let states: Vec<&str> = rows.iter().map(|(_, state)| state.as_str()).collect();
        assert_eq!(states, ["released", "settled"], "{}", run.log);
        assert_eq!(ledger_call_ids(&run).await, vec![rows[1].0.clone()]);
        assert!(
            run.log
                .contains("in_band_rate_rejection_before_first_frame"),
            "{}",
            run.log
        );
    }

    /// Control: the same refusal after an output frame keeps its hold.
    #[tokio::test]
    async fn an_in_band_rate_limit_after_an_output_frame_keeps_its_hold_unknown() {
        let run = reply_against_sse_bodies(vec![sse_body(&[
            sse_created("resp_partial"),
            sse_delta("Partial"),
            sse_tpm_rejection(),
        ])])
        .await;
        assert!(run.requests >= 1, "{}", run.log);
        let rows = reservation_rows(&run).await;
        assert!(!rows.is_empty(), "{}", run.log);
        assert!(
            rows.iter().all(|(_, state)| state == "unknown"),
            "{rows:?}\n{}",
            run.log
        );
        assert!(ledger_call_ids(&run).await.is_empty());
        assert!(
            !run.log
                .contains("in_band_rate_rejection_before_first_frame"),
            "{}",
            run.log
        );
    }

    /// A mock whose provider name is settable, so a test can actually switch
    /// providers mid-session the way a failover does.
    #[derive(Clone)]
    struct NamedMockProvider {
        name: &'static str,
        model_config: ModelConfig,
    }

    #[derive(Clone)]
    struct FastAccountingProvider {
        usage: Usage,
        fail: bool,
        calls: Arc<AtomicUsize>,
        model_config: ModelConfig,
    }

    impl FastAccountingProvider {
        fn paid(usage: Usage) -> Self {
            Self {
                usage,
                fail: false,
                calls: Arc::new(AtomicUsize::new(0)),
                model_config: ModelConfig::new("claude-haiku-4-5")
                    .unwrap()
                    .with_canonical_limits("anthropic"),
            }
        }
    }

    #[async_trait]
    impl Provider for FastAccountingProvider {
        fn get_name(&self) -> &str {
            "anthropic"
        }

        fn get_model_config(&self) -> ModelConfig {
            self.model_config.clone()
        }

        async fn stream(
            &self,
            _model_config: &ModelConfig,
            _session_id: &str,
            _system: &str,
            _messages: &[Message],
            _tools: &[Tool],
        ) -> Result<MessageStream, ProviderError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.fail {
                return Err(ProviderError::RequestFailed(
                    "fixture dispatch failed".to_string(),
                ));
            }
            Ok(stream_from_single_message(
                Message::assistant().with_text("summary"),
                ProviderUsage::new("claude-haiku-4-5".to_string(), self.usage),
            ))
        }

        async fn prewarm_prefix(
            &self,
            _model_config: &ModelConfig,
            _session_id: &str,
            _system: &SystemPromptParts,
            _messages: &[Message],
            _tools: &[Tool],
        ) -> Result<Option<Usage>, ProviderError> {
            use crate::providers::{ProviderRetry, RetryConfig};
            self.with_retry_config(
                || async {
                    self.calls.fetch_add(1, Ordering::SeqCst);
                    Ok(Some(self.usage))
                },
                RetryConfig::new(0, 1, 2.0, 1),
            )
            .await
        }

        // Exercise the same physical-attempt audit as real adapters so an
        // authoritative successful fixture can legitimately settle its hold.
        async fn complete(
            &self,
            model_config: &ModelConfig,
            session_id: &str,
            system: &str,
            messages: &[Message],
            tools: &[Tool],
        ) -> Result<(Message, ProviderUsage), ProviderError> {
            use crate::providers::{ProviderRetry, RetryConfig};
            self.with_retry_config(
                || async {
                    let stream = self
                        .stream(model_config, session_id, system, messages, tools)
                        .await?;
                    crate::providers::base::collect_stream(stream).await
                },
                RetryConfig::new(0, 1, 2.0, 1),
            )
            .await
        }
    }

    /// Records the model selected for every physical attempt. The first fast
    /// attempt fails; a non-chargeable provider is permitted to retry once
    /// with the regular model.
    #[derive(Clone)]
    struct LocalFastFallbackProvider {
        calls: Arc<AtomicUsize>,
        selected_models: Arc<Mutex<Vec<String>>>,
        model_config: ModelConfig,
        stop_marker_on_first_attempt: bool,
    }

    impl LocalFastFallbackProvider {
        fn new() -> Self {
            Self {
                calls: Arc::new(AtomicUsize::new(0)),
                selected_models: Arc::new(Mutex::new(Vec::new())),
                model_config: ModelConfig {
                    model_name: "full-local-model".to_string(),
                    context_limit: Some(4_096),
                    max_tokens: Some(128),
                    fast_model_config: Some(Box::new(ModelConfig {
                        model_name: "fast-local-model".to_string(),
                        context_limit: Some(4_096),
                        max_tokens: Some(128),
                        ..ModelConfig::default()
                    })),
                    ..ModelConfig::default()
                },
                stop_marker_on_first_attempt: false,
            }
        }

        fn stopping_on_first_attempt() -> Self {
            let mut provider = Self::new();
            provider.stop_marker_on_first_attempt = true;
            provider
        }
    }

    #[async_trait]
    impl Provider for LocalFastFallbackProvider {
        fn get_name(&self) -> &str {
            "local-fixture"
        }

        fn cost_tier(&self) -> CostTier {
            CostTier::LocalFree
        }

        fn get_model_config(&self) -> ModelConfig {
            self.model_config.clone()
        }

        async fn stream(
            &self,
            model_config: &ModelConfig,
            _session_id: &str,
            _system: &str,
            _messages: &[Message],
            _tools: &[Tool],
        ) -> Result<MessageStream, ProviderError> {
            self.selected_models
                .lock()
                .unwrap()
                .push(model_config.model_name.clone());
            if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
                let message = if self.stop_marker_on_first_attempt {
                    "SPEND_GOVERNOR_STOP: aggregate ceiling reached"
                } else {
                    "fast local fixture dispatch failed"
                };
                return Err(ProviderError::RequestFailed(message.to_string()));
            }
            Ok(stream_from_single_message(
                Message::assistant().with_text("regular summary"),
                ProviderUsage::new(
                    model_config.model_name.clone(),
                    Usage {
                        input_tokens: Some(8),
                        output_tokens: Some(3),
                        total_tokens: Some(11),
                        ..Usage::default()
                    },
                ),
            ))
        }
    }

    /// A paid attempt which has definitely crossed the dispatch boundary but
    /// never returns. Dropping its future must turn the durable hold unknown.
    #[derive(Clone)]
    struct PendingPaidProvider {
        calls: Arc<AtomicUsize>,
        model_config: ModelConfig,
    }

    #[async_trait]
    impl Provider for PendingPaidProvider {
        fn get_name(&self) -> &str {
            "anthropic"
        }

        fn get_model_config(&self) -> ModelConfig {
            self.model_config.clone()
        }

        async fn stream(
            &self,
            _model_config: &ModelConfig,
            _session_id: &str,
            _system: &str,
            _messages: &[Message],
            _tools: &[Tool],
        ) -> Result<MessageStream, ProviderError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            std::future::pending::<()>().await;
            unreachable!("the cancellation test must abort the pending dispatch")
        }
    }

    async fn fast_accounting_fixture(
        provider: Arc<dyn Provider>,
        begin_task: bool,
    ) -> (
        TempDir,
        Arc<SessionManager>,
        Session,
        AccountedFastCompletion,
    ) {
        let directory = TempDir::new().unwrap();
        let manager = Arc::new(SessionManager::new(directory.path().to_path_buf()));
        let session = manager
            .create_session(
                directory.path().to_path_buf(),
                "fast-accounting".to_string(),
                SessionType::Hidden,
                GooseMode::Auto,
            )
            .await
            .unwrap();
        if begin_task {
            manager.begin_budget_task(&session.id).await.unwrap();
        }
        let session = manager.get_session(&session.id, false).await.unwrap();
        let completion = AccountedFastCompletion {
            manager: Arc::clone(&manager),
            session: session.clone(),
            provider,
            is_compaction_usage: false,
            provenance: CallProvenance::default(),
        };
        (directory, manager, session, completion)
    }

    #[tokio::test]
    async fn shared_governor_paid_settlement_consumes_cap_and_blocks_paid_then_free_fallback() {
        use crate::cost_router::spend_governor;

        let directory = TempDir::new().unwrap();
        let db = directory.path().join("settlement-consumes-cap.sqlite3");
        let db_path = db.to_str().unwrap();
        // Lock the environment before building the fixture: `ModelConfig::new`
        // reads GOOSE_MAX_TOKENS and GOOSE_CONTEXT_LIMIT, which other tests set
        // under this lock (`model::tests` sets invalid values on purpose). The
        // run ceiling is set below, once the cap is known.
        let _env = env_lock::lock_env([
            (spend_governor::DB_ENV, Some(db_path)),
            (spend_governor::SCOPE_ENV, Some("settled-call-scope")),
            (spend_governor::RUN_ID_ENV, Some("settled-call-run")),
            (spend_governor::RUN_CEILING_ENV, None),
            (spend_governor::AGGREGATE_CEILING_ENV, None),
            (spend_governor::PROVIDER_CEILINGS_ENV, None),
            (
                crate::cost_router::reservation::RESERVE_ATTEMPTS_ENV,
                Some("1"),
            ),
            // This test is about the WHOLE-WINDOW shared hold (the cap below
            // is sized to exactly one such bound). Since 2026-10-27 the shared
            // governor plans with the counted prompt by default, under which
            // the second call's hold is tiny and fits; pin the legacy sizing.
            (
                crate::cost_router::reservation::SHARED_RESERVE_PROMPT_ENV,
                Some("window"),
            ),
        ]);

        // Size the cap to exactly one shared worst-case reservation plus a
        // tiny settlement cushion. The real measured fake usage is larger than
        // that cushion, so a second reservation must fail after the first call
        // settles, even though the first call used far less than its hold.
        let mut paid = FastAccountingProvider::paid(Usage {
            input_tokens: Some(12),
            output_tokens: Some(5),
            total_tokens: Some(17),
            cache_write_input_tokens: Some(0),
            ..Usage::default()
        });
        paid.model_config = ModelConfig::new("claude-haiku-4.5")
            .unwrap()
            .with_canonical_limits("anthropic");
        let canonical_context = crate::providers::canonical::maybe_get_canonical_model(
            "anthropic",
            &paid.model_config.model_name,
        )
        .map(|canonical| canonical.limit.context)
        .filter(|context| *context > 0)
        .expect("fixture model must have authoritative canonical context");
        let strict_model = shared_governor_bound_model_config(
            paid.model_config.clone(),
            Some(canonical_context),
            true,
        )
        .unwrap();
        // The env above pins the production helper to one attempt; compute
        // the matching bound without depending on ambient process env.
        let reserved_attempts = 1;
        let one_call_bound = crate::cost_router::reservation::plan_reservation_bound_for_prompt(
            "anthropic",
            &strict_model.model_name,
            paid.cost_tier(),
            &strict_model,
            reserved_attempts,
            None,
        )
        .unwrap()
        .expect("paid fixture must have a priced reservation");
        let cap = one_call_bound.amount_usd + 0.0000001;
        // Still under the lock, which restores this variable on drop.
        std::env::set_var(spend_governor::RUN_CEILING_ENV, format!("{cap:.17}"));
        let _governor_env = spend_governor::EnvScopeForTest::enter();

        let paid_calls = Arc::clone(&paid.calls);
        let paid = Arc::new(paid);
        let (_directory, manager, session, completion) =
            fast_accounting_fixture(paid.clone(), true).await;
        crate::context_mgmt::AccountedFastCompletion::complete_fast(
            &completion,
            "summarize",
            &[Message::user().with_text("hello")],
            &[],
        )
        .await
        .expect("the first paid-shaped call fits and settles");
        assert_eq!(paid_calls.load(Ordering::SeqCst), 1);

        let pool = manager.pool_clone().await.unwrap();
        let (invocation_id, reservation_state): (String, String) = sqlx::query_as(
            "SELECT invocation_id,state FROM cost_reservations WHERE session_id=? ORDER BY rowid LIMIT 1",
        )
        .bind(&session.id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(reservation_state, "settled");
        let (ledger_call_id, task_id, ledger_cost, estimated): (String, Option<String>, f64, bool) =
            sqlx::query_as(
                "SELECT call_id,task_id,cost_usd,is_estimated FROM cost_ledger WHERE session_id=?",
            )
            .bind(&session.id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(
            ledger_call_id, invocation_id,
            "ledger must join the reservation"
        );
        assert_eq!(
            task_id.as_deref(),
            budget_task_id(&session.extension_data).as_deref()
        );
        assert!(
            !estimated,
            "fixture supplies authoritative usage and cache-write split"
        );
        assert!(
            ledger_cost > 0.0000001,
            "settled usage must consume cap headroom"
        );

        // Reopen the durable governor ledger independently of the session DB.
        let governor_db = rusqlite::Connection::open(&db).unwrap();
        let (shared_state, shared_cost): (String, f64) = governor_db
            .query_row(
                "SELECT state,settled_usd FROM spend_governor_invocations
                 WHERE invocation_id=?1 AND scope_id='settled-call-scope' AND run_id='settled-call-run'",
                [&invocation_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(shared_state, "settled");
        assert!((shared_cost - ledger_cost).abs() < 1e-12);
        drop(governor_db);

        let second = crate::context_mgmt::AccountedFastCompletion::complete_fast(
            &completion,
            "summarize again",
            &[Message::user().with_text("second request")],
            &[],
        )
        .await
        .unwrap_err();
        assert!(
            second.to_string().contains("SPEND_GOVERNOR_STOP:"),
            "{second}"
        );
        assert_eq!(
            paid_calls.load(Ordering::SeqCst),
            1,
            "refused paid call never dispatches"
        );
        assert!(spend_governor::open_from_env()
            .unwrap()
            .unwrap()
            .ensure_run_active()
            .is_err());

        let free = LocalFastFallbackProvider::new();
        let free_calls = Arc::clone(&free.calls);
        let (_free_directory, _free_manager, _free_session, free_completion) =
            fast_accounting_fixture(Arc::new(free), false).await;
        let fallback = crate::context_mgmt::AccountedFastCompletion::complete_fast(
            &free_completion,
            "free fallback",
            &[Message::user().with_text("local fallback")],
            &[],
        )
        .await
        .unwrap_err();
        assert!(
            fallback.to_string().contains("SPEND_GOVERNOR_STOP:"),
            "{fallback}"
        );
        assert_eq!(
            free_calls.load(Ordering::SeqCst),
            0,
            "terminal run stop blocks fallback"
        );

        // The stopped run retains the first successful charge; the refused
        // second call does not replace or erase its settlement.
        let final_db = rusqlite::Connection::open(&db).unwrap();
        let (settled_count, final_cost): (i64, f64) = final_db
            .query_row(
                "SELECT COUNT(*),COALESCE(SUM(settled_usd),0) FROM spend_governor_invocations
                 WHERE scope_id='settled-call-scope' AND run_id='settled-call-run' AND state='settled'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(settled_count, 1);
        assert!((final_cost - ledger_cost).abs() < 1e-12);
    }

    #[tokio::test]
    async fn accounted_fast_success_settles_once_with_a_durable_task() {
        let _env = hold_process_env();
        let fixture = FastAccountingProvider::paid(Usage {
            input_tokens: Some(12),
            output_tokens: Some(5),
            total_tokens: Some(17),
            ..Usage::default()
        });
        let calls = Arc::clone(&fixture.calls);
        let (_directory, manager, session, completion) =
            fast_accounting_fixture(Arc::new(fixture), true).await;

        crate::context_mgmt::AccountedFastCompletion::complete_fast(
            &completion,
            "summarize",
            &[Message::user().with_text("hello")],
            &[],
        )
        .await
        .unwrap();

        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(manager
            .last_call_facts(&session.id)
            .await
            .unwrap()
            .is_some());
        let pool = manager.storage().pool().await.unwrap();
        let settled: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM cost_reservations WHERE session_id = ? AND state = 'settled'",
        )
        .bind(&session.id)
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(settled, 1);
    }

    /// 2026-09-25 DAG K cost fix (HARNESS_COST_TRACE.md Q1): a caller that
    /// genuinely knows why it is calling — the planner, via
    /// `complete_accounted_with_purpose` — must see that purpose land on the
    /// ledger row instead of falling through to `CallProvenance::default()`
    /// (`unknown`), which is what `complete_accounted`/`complete_fast_accounted`
    /// did unconditionally before this lane. This is the same plumbing
    /// `run_decomposition` (`orchestrator.rs`) uses.
    #[tokio::test]
    async fn complete_accounted_with_purpose_records_planning_on_the_ledger() {
        let _env = hold_process_env();
        let fixture = Arc::new(FastAccountingProvider::paid(Usage {
            input_tokens: Some(10),
            output_tokens: Some(4),
            total_tokens: Some(14),
            ..Usage::default()
        }));
        let (_directory, manager, session, _completion) =
            fast_accounting_fixture(fixture.clone(), true).await;

        AccountedFastCompletion::complete_accounted_with_purpose(
            Arc::clone(&manager),
            session.clone(),
            fixture,
            "plan",
            &[Message::user().with_text("decompose this")],
            &[],
            false,
            CallPurpose::Planning,
        )
        .await
        .unwrap();

        let pool = manager.storage().pool().await.unwrap();
        let purpose: Option<String> = sqlx::query_scalar(
            "SELECT call_purpose FROM cost_ledger WHERE session_id = ? AND model = 'claude-haiku-4-5'",
        )
        .bind(&session.id)
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(purpose.as_deref(), Some("planning"));
    }

    /// A prewarm is a chargeable call: it reserves, settles from real usage and
    /// lands on the ledger as `prompt_prewarm`.
    #[tokio::test]
    async fn a_prewarm_settles_and_lands_on_the_ledger_as_prompt_prewarm() {
        let fixture = Arc::new(FastAccountingProvider::paid(Usage {
            input_tokens: Some(20),
            output_tokens: Some(0),
            total_tokens: Some(20),
            cache_write_input_tokens: Some(18_000),
            ..Usage::default()
        }));
        let calls = Arc::clone(&fixture.calls);
        let (_directory, manager, session, _completion) =
            fast_accounting_fixture(fixture.clone(), true).await;

        let usage = AccountedFastCompletion::prewarm_accounted(
            Arc::clone(&manager),
            session.clone(),
            fixture,
            &SystemPromptParts::all_stable("system".to_string()),
            &[Message::user().with_text("warmup")],
            &[],
            &tokio_util::sync::CancellationToken::new(),
        )
        .await
        .unwrap()
        .expect("the fixture supports a prewarm");
        assert_eq!(usage.usage.cache_write_input_tokens, Some(18_000));
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let pool = manager.storage().pool().await.unwrap();
        let (purpose, cost): (Option<String>, f64) =
            sqlx::query_as("SELECT call_purpose, cost_usd FROM cost_ledger WHERE session_id = ?")
                .bind(&session.id)
                .fetch_one(pool)
                .await
                .unwrap();
        assert_eq!(purpose.as_deref(), Some("prompt_prewarm"));
        assert!(cost > 0.0, "cache writes are priced from real usage");
        let settled: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM cost_reservations WHERE session_id = ? AND state = 'settled'",
        )
        .bind(&session.id)
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(settled, 1);
    }

    /// A reply that arrives before the request is sent cancels the prewarm: the
    /// hold is released as not sent and nothing reaches the provider or ledger.
    #[tokio::test]
    async fn a_prewarm_cancelled_before_it_is_sent_releases_its_hold_cleanly() {
        let fixture = Arc::new(FastAccountingProvider::paid(Usage {
            input_tokens: Some(20),
            output_tokens: Some(0),
            total_tokens: Some(20),
            ..Usage::default()
        }));
        let calls = Arc::clone(&fixture.calls);
        let (_directory, manager, session, _completion) =
            fast_accounting_fixture(fixture.clone(), true).await;
        let cancel = tokio_util::sync::CancellationToken::new();
        cancel.cancel();

        let outcome = AccountedFastCompletion::prewarm_accounted(
            Arc::clone(&manager),
            session.clone(),
            fixture,
            &SystemPromptParts::all_stable("system".to_string()),
            &[Message::user().with_text("warmup")],
            &[],
            &cancel,
        )
        .await
        .unwrap();
        assert!(outcome.is_none());
        assert_eq!(calls.load(Ordering::SeqCst), 0, "nothing was sent");
        let pool = manager.storage().pool().await.unwrap();
        let unknown: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM cost_reservations WHERE session_id = ? AND state = 'unknown'",
        )
        .bind(&session.id)
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(unknown, 0, "a clean release is not an unknown hold");
        let ledger: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM cost_ledger WHERE session_id = ?")
                .bind(&session.id)
                .fetch_one(pool)
                .await
                .unwrap();
        assert_eq!(ledger, 0);
    }

    #[test]
    fn a_prewarm_holds_one_output_token_for_one_attempt() {
        let config = ModelConfig::new("claude-sonnet-5-5").unwrap();
        assert_eq!(prewarm_hold_config(&config).max_tokens, Some(1));
        assert_eq!(PREWARM_ATTEMPTS, 1);
        assert!(PREWARM_REQUEST_BUDGET <= std::time::Duration::from_secs(3));
    }

    /// The budget gate reads the dollar band only, and a session that has no
    /// budget task yet is not an error: it is "not now".
    #[tokio::test]
    async fn the_prewarm_budget_gate_needs_a_task_and_ignores_estimated_history() {
        let fixture = Arc::new(FastAccountingProvider::paid(Usage::default()));
        let (_directory, manager, session, _completion) =
            fast_accounting_fixture(fixture.clone(), false).await;
        let pool = manager.pool_clone().await.unwrap();
        assert!(!prewarm_budget_gate(&pool, &session.id).await.unwrap());

        let (_directory, manager, session, _completion) =
            fast_accounting_fixture(fixture, true).await;
        let pool = manager.pool_clone().await.unwrap();
        assert!(prewarm_budget_gate(&pool, &session.id).await.unwrap());
        // An estimated row in the ledger does not close it.
        sqlx::query("UPDATE cost_ledger SET is_estimated = 1 WHERE session_id = ?")
            .bind(&session.id)
            .execute(&pool)
            .await
            .unwrap();
        assert!(prewarm_budget_gate(&pool, &session.id).await.unwrap());
    }

    #[tokio::test]
    async fn primary_stream_reservation_refuses_paid_dispatch_without_a_task() {
        let _env = hold_process_env();
        let fixture = Arc::new(FastAccountingProvider::paid(Usage::default()));
        let calls = Arc::clone(&fixture.calls);
        let (_directory, manager, session, _completion) =
            fast_accounting_fixture(fixture.clone(), false).await;

        let result = reserve_provider_invocation_for_model(
            Arc::clone(&manager),
            &session,
            fixture.get_name(),
            fixture.cost_tier(),
            fixture.get_model_config(),
            fixture.retry_config().max_physical_attempts(),
            uuid::Uuid::new_v4().to_string(),
            None,
            CallProvenance::default(),
        )
        .await;

        assert!(matches!(
            result,
            Err(ProviderAuthorizationFailure::Unknown { .. })
        ));
        // Authorization happens before the stream transport is ever called.
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn haiku_upper_bound_settlement_remains_estimated_and_accounts_for_cache_writes() {
        let _env = hold_process_env();
        let fixture = Arc::new(FastAccountingProvider::paid(Usage::default()));
        let (_directory, manager, session, _completion) =
            fast_accounting_fixture(fixture.clone(), true).await;
        let config = ModelConfig {
            model_name: "claude-haiku-5-5".to_string(),
            context_limit: Some(128_000),
            max_tokens: Some(4096),
            ..ModelConfig::default()
        };
        let invocation = reserve_provider_invocation_for_model(
            Arc::clone(&manager),
            &session,
            "anthropic",
            CostTier::PaidApi,
            config,
            2,
            uuid::Uuid::new_v4().to_string(),
            None,
            CallProvenance::default(),
        )
        .await
        .expect("published envelope should authorize within the existing fixture budget");
        let usage = ProviderUsage::new(
            "claude-haiku-5-5".to_string(),
            Usage {
                input_tokens: Some(100_001),
                output_tokens: Some(1000),
                total_tokens: Some(101_001),
                cache_write_input_tokens: Some(100_000),
                ..Usage::default()
            },
        )
        .with_invocation_id(invocation.invocation_id.clone());
        record_provider_usage(
            Arc::clone(&manager),
            &session.id,
            None,
            &usage,
            false,
            Some(&invocation),
            None,
            CallOutcome::default(),
            false,
        )
        .await
        .unwrap();
        let pool = manager.storage().pool().await.unwrap();
        let (estimated, cost, cache_write): (bool, f64, f64) = sqlx::query_as(
            "SELECT is_estimated, cost_usd, cache_write_cost FROM cost_ledger WHERE call_id = ?",
        )
        .bind(&invocation.invocation_id)
        .fetch_one(pool)
        .await
        .unwrap();
        assert!(
            estimated,
            "upper-envelope pricing must never masquerade as exact billing"
        );
        assert!((cache_write - 0.1).abs() < 1e-12);
        assert!((cost - 0.1025005).abs() < 1e-12);
        assert_eq!(fixture.calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn haiku_complete_usage_settles_exactly_and_is_not_estimated() {
        let _env = hold_process_env();
        let fixture = Arc::new(FastAccountingProvider::paid(Usage::default()));
        let (_directory, manager, session, _completion) =
            fast_accounting_fixture(fixture.clone(), true).await;
        let config = ModelConfig {
            model_name: "claude-haiku-5-5".to_string(),
            context_limit: Some(128_000),
            max_tokens: Some(4096),
            ..ModelConfig::default()
        };
        let invocation = reserve_provider_invocation_for_model(
            Arc::clone(&manager),
            &session,
            "anthropic",
            CostTier::PaidApi,
            config,
            2,
            uuid::Uuid::new_v4().to_string(),
            None,
            CallProvenance::default(),
        )
        .await
        .expect("published envelope should authorize within the existing fixture budget");
        let usage = ProviderUsage::new(
            "claude-haiku-5-5".to_string(),
            Usage {
                input_tokens: Some(50_000),
                output_tokens: Some(1_000),
                total_tokens: Some(51_000),
                cache_read_input_tokens: Some(10_000),
                cache_write_input_tokens: Some(20_000),
                cache_write_1h_input_tokens: Some(5_000),
            },
        )
        .with_invocation_id(invocation.invocation_id.clone());
        record_provider_usage(
            Arc::clone(&manager),
            &session.id,
            None,
            &usage,
            false,
            Some(&invocation),
            None,
            CallOutcome::default(),
            false,
        )
        .await
        .unwrap();
        let pool = manager.storage().pool().await.unwrap();
        let (estimated, cost, cache_write): (bool, f64, f64) = sqlx::query_as(
            "SELECT is_estimated, cost_usd, cache_write_cost FROM cost_ledger WHERE call_id = ?",
        )
        .bind(&invocation.invocation_id)
        .fetch_one(pool)
        .await
        .unwrap();
        assert!(
            !estimated,
            "complete Haiku usage must settle exactly, not as an estimate"
        );
        // 5K 1-hour + 15K 5-minute writes, 20K fresh input, 10K read, 1K out,
        // all at the short-prompt tier.
        assert!(
            (cache_write - (0.001875 + 0.001)).abs() < 1e-12,
            "{cache_write}"
        );
        assert!((cost - 0.005475).abs() < 1e-12, "{cost}");
        assert_eq!(fixture.calls.load(Ordering::SeqCst), 0);
    }

    /// A paid invocation with a live `pending` hold, as the agent loop holds
    /// one while its reply stream is open.
    async fn dropped_stream_fixture() -> (
        TempDir,
        Arc<SessionManager>,
        Session,
        ProviderInvocationContext,
    ) {
        let fixture = Arc::new(FastAccountingProvider::paid(Usage::default()));
        let (directory, manager, session, _completion) =
            fast_accounting_fixture(fixture.clone(), true).await;
        let invocation = reserve_provider_invocation_for_model(
            Arc::clone(&manager),
            &session,
            fixture.get_name(),
            fixture.cost_tier(),
            fixture.get_model_config(),
            fixture.retry_config().max_physical_attempts(),
            uuid::Uuid::new_v4().to_string(),
            None,
            CallProvenance::default(),
        )
        .await
        .expect("durable task should authorize the paid stream");
        (directory, manager, session, invocation)
    }

    /// Wait for the spawned conclusion; returns `(unknown_marked_at,
    /// dispatch_state, lease_until)` once the hold reaches `state`.
    async fn wait_for_hold_state(
        manager: &SessionManager,
        reservation_id: &str,
        state: &str,
    ) -> (Option<String>, String, String) {
        let pool = manager.storage().pool().await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let row: (String, Option<String>, String, String) = sqlx::query_as(
                    "SELECT state, unknown_marked_at, dispatch_state, lease_until
                     FROM cost_reservations WHERE reservation_id = ?",
                )
                .bind(reservation_id)
                .fetch_one(pool)
                .await
                .unwrap();
                if row.0 == state {
                    return (row.1, row.2, row.3);
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("a dropped stream guard must conclude its hold")
    }

    async fn ledger_rows_for(manager: &SessionManager, call_id: &str) -> i64 {
        let pool = manager.storage().pool().await.unwrap();
        sqlx::query_scalar("SELECT COUNT(*) FROM cost_ledger WHERE call_id = ?")
            .bind(call_id)
            .fetch_one(pool)
            .await
            .unwrap()
    }

    /// Cancelled before dispatch (the daemon dropped the reply while it
    /// waited for the pacer, say): nothing reached the provider, so the hold
    /// is released at once instead of staying `pending` until its lease
    /// turns it `unknown` for good.
    #[tokio::test]
    async fn dropped_stream_before_dispatch_releases_its_hold() {
        use crate::cost_router::spend_governor;
        let _env = env_lock::lock_env([
            (spend_governor::DB_ENV, None::<&str>),
            (spend_governor::SCOPE_ENV, None::<&str>),
            (spend_governor::RUN_ID_ENV, None::<&str>),
            (spend_governor::RUN_CEILING_ENV, None::<&str>),
            (spend_governor::AGGREGATE_CEILING_ENV, None::<&str>),
            (spend_governor::PROVIDER_CEILINGS_ENV, None::<&str>),
        ]);
        let (_directory, manager, session, invocation) = dropped_stream_fixture().await;
        let reservation_id = invocation.reservation_id.clone().unwrap();

        let guard =
            StreamReservationGuard::new(Arc::clone(&manager), &session.id, None, None, &invocation);
        drop(guard);

        let (_, dispatch, _) = wait_for_hold_state(&manager, &reservation_id, "released").await;
        assert_eq!(dispatch, "not_sent");
        assert_eq!(
            ledger_rows_for(&manager, &invocation.invocation_id).await,
            0
        );
        let again = manager
            .conclude_abandoned_provider_invocation(&reservation_id)
            .await
            .unwrap();
        assert_eq!(again, None, "a concluded hold is never moved again");
    }

    /// Live E2E 2026-11-17 (S4) shape, with the usage already in hand when
    /// the stream is dropped: the spend is recorded and the hold settles.
    #[tokio::test]
    async fn dropped_stream_after_dispatch_with_usage_records_the_spend() {
        use crate::cost_router::spend_governor;
        let _env = env_lock::lock_env([
            (spend_governor::DB_ENV, None::<&str>),
            (spend_governor::SCOPE_ENV, None::<&str>),
            (spend_governor::RUN_ID_ENV, None::<&str>),
            (spend_governor::RUN_CEILING_ENV, None::<&str>),
            (spend_governor::AGGREGATE_CEILING_ENV, None::<&str>),
            (spend_governor::PROVIDER_CEILINGS_ENV, None::<&str>),
        ]);
        let (_directory, manager, session, invocation) = dropped_stream_fixture().await;
        let reservation_id = invocation.reservation_id.clone().unwrap();
        assert!(manager
            .mark_provider_invocation_dispatch_possible(&reservation_id)
            .await
            .unwrap());
        let usage = ProviderUsage::new(
            invocation.model.clone(),
            Usage {
                input_tokens: Some(12),
                output_tokens: Some(5),
                total_tokens: Some(17),
                ..Usage::default()
            },
        )
        .with_invocation_id(invocation.invocation_id.clone());

        let mut guard = StreamReservationGuard::new(
            Arc::clone(&manager),
            &session.id,
            session.schedule_id.clone(),
            None,
            &invocation,
        );
        guard.observe_usage(&usage, false);
        drop(guard);

        wait_for_hold_state(&manager, &reservation_id, "settled").await;
        assert_eq!(
            ledger_rows_for(&manager, &invocation.invocation_id).await,
            1
        );
    }

    /// Live E2E 2026-11-17 (S4): cancelled after the provider accepted the
    /// call, with no usage yet (every paid stream format sends it last). The
    /// hold becomes `unknown` now, marked as an explicit conclusion, long
    /// before its lease, and is not released.
    #[tokio::test]
    async fn dropped_stream_after_dispatch_without_usage_is_unknown_at_once() {
        use crate::cost_router::spend_governor;
        let _env = env_lock::lock_env([
            (spend_governor::DB_ENV, None::<&str>),
            (spend_governor::SCOPE_ENV, None::<&str>),
            (spend_governor::RUN_ID_ENV, None::<&str>),
            (spend_governor::RUN_CEILING_ENV, None::<&str>),
            (spend_governor::AGGREGATE_CEILING_ENV, None::<&str>),
            (spend_governor::PROVIDER_CEILINGS_ENV, None::<&str>),
        ]);
        let (_directory, manager, session, invocation) = dropped_stream_fixture().await;
        let reservation_id = invocation.reservation_id.clone().unwrap();
        assert!(manager
            .mark_provider_invocation_dispatch_possible(&reservation_id)
            .await
            .unwrap());

        let guard =
            StreamReservationGuard::new(Arc::clone(&manager), &session.id, None, None, &invocation);
        drop(guard);

        let (marked_at, dispatch, lease_until) =
            wait_for_hold_state(&manager, &reservation_id, "unknown").await;
        assert!(
            marked_at.is_some(),
            "an explicit conclusion, not the lease sweep"
        );
        assert_eq!(dispatch, "started_possible");
        assert!(
            lease_until > chrono::Utc::now().to_rfc3339(),
            "{lease_until}"
        );
        assert_eq!(
            ledger_rows_for(&manager, &invocation.invocation_id).await,
            0
        );
    }

    /// Once the loop's own accounting has run, dropping the guard changes
    /// nothing.
    #[tokio::test]
    async fn disarmed_stream_guard_leaves_the_hold_alone() {
        use crate::cost_router::spend_governor;
        let _env = env_lock::lock_env([
            (spend_governor::DB_ENV, None::<&str>),
            (spend_governor::SCOPE_ENV, None::<&str>),
            (spend_governor::RUN_ID_ENV, None::<&str>),
            (spend_governor::RUN_CEILING_ENV, None::<&str>),
            (spend_governor::AGGREGATE_CEILING_ENV, None::<&str>),
            (spend_governor::PROVIDER_CEILINGS_ENV, None::<&str>),
        ]);
        let (_directory, manager, session, invocation) = dropped_stream_fixture().await;
        let reservation_id = invocation.reservation_id.clone().unwrap();

        let mut guard =
            StreamReservationGuard::new(Arc::clone(&manager), &session.id, None, None, &invocation);
        guard.disarm();
        drop(guard);
        tokio::time::sleep(Duration::from_millis(100)).await;

        let pool = manager.storage().pool().await.unwrap();
        let state: String =
            sqlx::query_scalar("SELECT state FROM cost_reservations WHERE reservation_id = ?")
                .bind(&reservation_id)
                .fetch_one(pool)
                .await
                .unwrap();
        assert_eq!(state, "pending");
    }

    #[tokio::test]
    async fn primary_stream_settles_one_authoritative_snapshot_per_invocation() {
        let _env = hold_process_env();
        let fixture = Arc::new(FastAccountingProvider::paid(Usage::default()));
        let (_directory, manager, session, _completion) =
            fast_accounting_fixture(fixture.clone(), true).await;
        let invocation = reserve_provider_invocation_for_model(
            Arc::clone(&manager),
            &session,
            fixture.get_name(),
            fixture.cost_tier(),
            fixture.get_model_config(),
            fixture.retry_config().max_physical_attempts(),
            uuid::Uuid::new_v4().to_string(),
            None,
            CallProvenance::default(),
        )
        .await
        .expect("durable task should authorize the paid stream");
        let usage = ProviderUsage::new(
            fixture.get_model_config().model_name,
            Usage {
                input_tokens: Some(12),
                output_tokens: Some(5),
                total_tokens: Some(17),
                ..Usage::default()
            },
        )
        .with_invocation_id(invocation.invocation_id.clone());

        let pool = manager.storage().pool().await.unwrap();
        sqlx::query(
            "INSERT INTO recognition_events
                (retrieval_id, session_id, query, retrieved_at, rc_persona, strategy)
             VALUES ('reply-attribution', ?, 'fixture', '2026-09-05T12:00:00Z', 'unknown', 'cascade')",
        )
        .bind(&session.id)
        .execute(pool)
        .await
        .unwrap();

        record_provider_usage(
            Arc::clone(&manager),
            &session.id,
            session.schedule_id.clone(),
            &usage,
            false,
            Some(&invocation),
            Some("reply-attribution"),
            CallOutcome::default(),
            false,
        )
        .await
        .expect("authoritative terminal usage should settle the hold");

        let pool = manager.storage().pool().await.unwrap();
        let ledger_rows: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM cost_ledger WHERE session_id = ? AND call_id = ?",
        )
        .bind(&session.id)
        .bind(&invocation.invocation_id)
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(ledger_rows, 1);
        let settled: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM cost_reservations WHERE session_id = ? AND reservation_id = ? AND state = 'settled'",
        )
        .bind(&session.id)
        .bind(invocation.reservation_id.as_deref().unwrap())
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(settled, 1);
        let (ids, status): (String, String) = sqlx::query_as(
            "SELECT provider_invocation_ids, attribution_status
               FROM recognition_events WHERE retrieval_id = 'reply-attribution'",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(ids, format!("[\"{}\"]", invocation.invocation_id));
        assert_eq!(status, "observed");
    }

    /// A goal card "dispatched" to `session_id`, mimicking real dispatch
    /// bookkeeping (`worker_session_id`/`worker_session_ids`) in the
    /// `in_progress` column, so a test can assert the card is untouched by
    /// [`try_auto_answer_reservation_gate`].
    async fn dispatched_goal_card(
        pool: &sqlx::Pool<sqlx::Sqlite>,
        session_id: &str,
    ) -> crate::cards::Card {
        crate::cards::seed_goal_columns(pool, crate::projects::PERSONAL_PROJECT_ID)
            .await
            .unwrap();
        let in_progress = crate::cards::get_goal_column(
            pool,
            crate::projects::PERSONAL_PROJECT_ID,
            "in_progress",
        )
        .await
        .unwrap()
        .unwrap();
        crate::cards::create_card(
            pool,
            crate::cards::CreateCard {
                project_id: crate::projects::PERSONAL_PROJECT_ID.to_string(),
                title: "E1 pin test goal".to_string(),
                description: Some("test".to_string()),
                card_type: Some("goal".to_string()),
                column_id: Some(in_progress.id),
                created_by: None,
                metadata_json: Some(serde_json::json!({
                    "attempt_count": 0,
                    "goal_state": "in_progress",
                    "worker_session_id": session_id,
                    "worker_session_ids": [session_id],
                })),
            },
        )
        .await
        .unwrap()
    }

    /// E1 pin (a): a headless auto-answered reservation gate must let the
    /// SAME session retry in place — the goal keeps its current dispatched
    /// session unchanged (same `worker_session_id`, `worker_session_ids`
    /// still a single entry, still `in_progress`) and no `requeue_goal` call
    /// ever fires. Pre-fix, this exact code path called
    /// `goal_transition::requeue_goal`, which would have bounced the card to
    /// `ready` and left `worker_session_id` stale — this test would fail on
    /// the `state_binding`/`worker_session_id` assertions below against that
    /// old behavior.
    #[tokio::test]
    async fn gate_auto_answer_retries_in_place_without_requeuing_the_goal() {
        let _env = hold_process_env();
        let fixture = Arc::new(FastAccountingProvider::paid(Usage::default()));
        let (_directory, manager, session, _completion) =
            fast_accounting_fixture(fixture.clone(), true).await;
        let pool = manager.storage().pool().await.unwrap().clone();
        let card = dispatched_goal_card(&pool, &session.id).await;

        let failure = ProviderAuthorizationFailure::NeedsGate {
            scope: crate::cost_router::budget::BudgetScope::Task,
            spent_usd: 5.0,
            held_usd: 0.0,
            requested_usd: 0.20,
            ceiling_usd: 5.0,
        };
        let request = crate::cost_router::budget::reservation_gate_decision_request(
            crate::cost_router::budget::BudgetScope::Task,
            5.0,
            0.0,
            0.20,
            5.0,
            5.0,
            Some(card.id.clone()),
            None,
        );
        let decision = crate::decisions::create_decision(&pool, request)
            .await
            .unwrap();

        let invocation_id = uuid::Uuid::new_v4().to_string();
        let outcome = try_auto_answer_goal_scoped_reservation_gate(
            &pool,
            &card.id,
            &session,
            &invocation_id,
            &failure,
            &decision.id,
            true, // headless
            &manager,
            "budget gate detail",
            // 5f303da3 journals the route (provider + model) with the reservation, so
            // the auto-answer must name the live call's route — the one the retry uses.
            fixture.get_name(),
            &fixture.get_model_config().model_name,
        )
        .await;
        assert_eq!(
            outcome,
            Some(ProviderAuthorizationOutcome {
                detail: "budget gate detail".to_string(),
                // Y4a: the same call must also report that it left a spendable
                // grant behind, so the turn loop retries in place instead of
                // ending the turn on top of a paid-for authorization.
                gate_grant_minted: true,
            }),
            "a headless auto-answer must report retry-in-place, not fall through to park"
        );

        // (a) goal stays assigned to the SAME session; no second session
        // dispatched; still in_progress (never bounced to ready).
        let after = crate::cards::get_card(&pool, &card.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            after
                .metadata_json
                .get("worker_session_id")
                .and_then(|v| v.as_str()),
            Some(session.id.as_str()),
            "the goal must stay assigned to the session whose call was just authorized"
        );
        assert_eq!(
            after
                .metadata_json
                .get("worker_session_ids")
                .and_then(|v| v.as_array())
                .map(|a| a.len()),
            Some(1),
            "no second session may ever be created by this path"
        );
        let column = crate::cards::get_column(&pool, &after.column_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            column.state_binding.as_deref(),
            Some("in_progress"),
            "a retry-in-place must never move the goal out of in_progress"
        );

        // (c) the retry does not re-ask the gate for the same reservation:
        // reusing `invocation_id` grants immediately (AlreadyReserved via
        // the early invocation-id lookup), with no second decision created.
        let decisions_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM decisions")
            .fetch_one(&pool)
            .await
            .unwrap();
        let retry = reserve_provider_invocation_for_model(
            Arc::clone(&manager),
            &session,
            fixture.get_name(),
            fixture.cost_tier(),
            fixture.get_model_config(),
            fixture.retry_config().max_physical_attempts(),
            invocation_id.clone(),
            None,
            CallProvenance::default(),
        )
        .await;
        assert!(
            retry.is_ok(),
            "the retry must reuse the already-granted reservation, not re-hit the gate: {retry:?}"
        );
        let decisions_after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM decisions")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(
            decisions_before, decisions_after,
            "the retry must not create a second gate decision for the same reservation"
        );
    }

    /// E1 pin: a NON-headless run (no `HeadlessDispatchPolicy` installed)
    /// must fall straight through to the caller's park path — this function
    /// returns `None` and touches nothing. Exercises the `headless` flag
    /// directly rather than the process-global headless dispatch policy
    /// slot (see this function's own doc comment for why).
    #[tokio::test]
    async fn gate_auto_answer_is_a_no_op_when_not_headless() {
        let _env = hold_process_env();
        let fixture = Arc::new(FastAccountingProvider::paid(Usage::default()));
        let (_directory, manager, session, _completion) =
            fast_accounting_fixture(fixture.clone(), true).await;
        let pool = manager.storage().pool().await.unwrap().clone();
        let card = dispatched_goal_card(&pool, &session.id).await;

        let failure = ProviderAuthorizationFailure::NeedsGate {
            scope: crate::cost_router::budget::BudgetScope::Task,
            spent_usd: 5.0,
            held_usd: 0.0,
            requested_usd: 0.20,
            ceiling_usd: 5.0,
        };
        let request = crate::cost_router::budget::reservation_gate_decision_request(
            crate::cost_router::budget::BudgetScope::Task,
            5.0,
            0.0,
            0.20,
            5.0,
            5.0,
            Some(card.id.clone()),
            None,
        );
        let decision = crate::decisions::create_decision(&pool, request)
            .await
            .unwrap();

        let invocation_id = uuid::Uuid::new_v4().to_string();
        let outcome = try_auto_answer_goal_scoped_reservation_gate(
            &pool,
            &card.id,
            &session,
            &invocation_id,
            &failure,
            &decision.id,
            false, // NOT headless
            &manager,
            "budget gate detail",
            "zai",
            "glm-4.7",
        )
        .await;
        assert_eq!(outcome, None);

        let reloaded = crate::decisions::get_decision(&pool, &decision.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            reloaded.status, "open",
            "a non-headless run must leave the gate open for a human"
        );
    }

    /// I1 pin (harness loop, 2026-09-10, from M10's forensics): a coordinator
    /// session — one with no `goal_id` at all, since `fast_accounting_
    /// fixture` never stamps one — that hits the reservation gate under a
    /// headless Auto run must get the SAME shape/budget-rule auto-answer a
    /// worker's gate gets, and continue in the SAME session (a reservation
    /// granted under `invocation_id`, no goal card touched — there is none).
    /// Pre-fix, `handle_provider_authorization_failure` returned bare
    /// `detail` immediately for any goal-less session — this pins the
    /// replacement path directly.
    #[tokio::test]
    async fn session_scoped_gate_auto_answer_lets_the_coordinator_continue_without_a_goal() {
        let _env = hold_process_env();
        let fixture = Arc::new(FastAccountingProvider::paid(Usage::default()));
        let (_directory, manager, session, _completion) =
            fast_accounting_fixture(fixture.clone(), true).await;
        assert_eq!(
            goal_id(&session.extension_data),
            None,
            "setup: a coordinator session carries no goal_id"
        );

        let failure = ProviderAuthorizationFailure::NeedsGate {
            scope: crate::cost_router::budget::BudgetScope::Task,
            spent_usd: 5.0,
            held_usd: 0.0,
            requested_usd: 0.20,
            ceiling_usd: 5.0,
        };
        let invocation_id = uuid::Uuid::new_v4().to_string();
        let outcome = session_scoped_provider_authorization_failure(
            &manager,
            &session,
            &invocation_id,
            &failure,
            "budget gate detail".to_string(),
            true, // headless
            "zai",
            "glm-4.7",
        )
        .await;
        assert_eq!(
            outcome.detail, "budget gate detail",
            "a headless auto-answer must report retry-in-place, not fall through unanswered"
        );
        // Y4a: the coordinator's own turn loop only retries when this is set.
        assert!(
            outcome.gate_grant_minted,
            "a coordinator whose gate was auto-granted must be told a spendable \
             reservation now exists, so its CURRENT turn can retry"
        );

        let pool = manager.storage().pool().await.unwrap().clone();
        let decision =
            crate::decisions::find_open_reservation_gate_decision_for_session(&pool, &session.id)
                .await
                .unwrap();
        // The decision was auto-answered (ACTOR_HEADLESS_POLICY), so it is no
        // longer OPEN — confirm it exists and was answered, not left open.
        assert!(
            decision.is_none(),
            "an auto-answered decision must no longer be open"
        );
        let answered: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM decisions WHERE goal_id IS NULL AND kind = 'choice' \
             AND status = 'answered' AND acted_by = ?",
        )
        .bind(crate::decisions::ACTOR_HEADLESS_POLICY)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(answered, 1);

        // The SAME session got its reservation granted under its own call's
        // invocation_id — a real reservation, not merely a decision.
        let state: String =
            sqlx::query_scalar("SELECT state FROM cost_reservations WHERE invocation_id = ?")
                .bind(&invocation_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(state, "pending");
    }

    /// Y4a pin (harness loop, 2026-09-10, from Lane A12's M12 forensics): a
    /// coordinator's auto-granted gate must be reported as `gate_grant_minted`
    /// AND that grant must actually authorize a retry under the SAME
    /// `invocation_id`, within the SAME turn.
    ///
    /// This is the session-scoped mirror of part (c) of
    /// `gate_auto_answer_retries_in_place_without_requeuing_the_goal`, and it
    /// is the coordinator's case that A12 traced: a worker gets a later turn
    /// in which `reusable_gate_grant_invocation_id` can pick the grant up, but
    /// a coordinator's turn ending IS the run ending, so a grant it never
    /// consumes in-turn is money paid for nothing (fx01's correct worker
    /// commit never surfaced; fx09 the same; fx07 truncated). Pre-Y4a
    /// `session_scoped_provider_authorization_failure` returned a bare
    /// `String`, so the turn loop could not distinguish this case from a park
    /// and always emitted "provider spend could not be authorized" —
    /// the `gate_grant_minted` assertion below would not compile against it.
    #[tokio::test]
    async fn session_scoped_gate_grant_authorizes_a_retry_under_the_same_invocation_id() {
        // Isolate from the process-wide shared-governor env that locked
        // sibling tests set; an unlocked reader would otherwise reserve against
        // (and latch) their governor run.
        let _env = env_lock::lock_env([
            (crate::cost_router::spend_governor::DB_ENV, None::<&str>),
            (crate::cost_router::spend_governor::SCOPE_ENV, None),
            (crate::cost_router::spend_governor::RUN_ID_ENV, None),
            (crate::cost_router::spend_governor::RUN_CEILING_ENV, None),
            (
                crate::cost_router::spend_governor::AGGREGATE_CEILING_ENV,
                None,
            ),
            (
                crate::cost_router::spend_governor::PROVIDER_CEILINGS_ENV,
                None,
            ),
        ]);
        let fixture = Arc::new(FastAccountingProvider::paid(Usage::default()));
        let (_directory, manager, session, _completion) =
            fast_accounting_fixture(fixture.clone(), true).await;
        let pool = manager.storage().pool().await.unwrap().clone();
        assert_eq!(
            goal_id(&session.extension_data),
            None,
            "setup: a coordinator session carries no goal_id"
        );

        let failure = ProviderAuthorizationFailure::NeedsGate {
            scope: crate::cost_router::budget::BudgetScope::Task,
            spent_usd: 5.0,
            held_usd: 0.0,
            requested_usd: 0.20,
            ceiling_usd: 5.0,
        };
        let invocation_id = uuid::Uuid::new_v4().to_string();
        let outcome = session_scoped_provider_authorization_failure(
            &manager,
            &session,
            &invocation_id,
            &failure,
            "budget gate detail".to_string(),
            true, // headless
            // F3: the grant is minted for THIS provider/model — the same
            // identity the retry below reserves under.
            fixture.get_name(),
            &fixture.get_model_config().model_name,
        )
        .await;
        assert!(
            outcome.gate_grant_minted,
            "the handler must report the grant it just minted, or the turn loop \
             has no way to know an in-turn retry is authorized"
        );

        // The retry the turn loop now performs: the SAME invocation_id, exactly
        // once. It must succeed off the idempotent `AlreadyReserved` path and
        // raise no second gate decision.
        let decisions_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM decisions")
            .fetch_one(&pool)
            .await
            .unwrap();
        let retry = reserve_provider_invocation_for_model(
            Arc::clone(&manager),
            &session,
            fixture.get_name(),
            fixture.cost_tier(),
            fixture.get_model_config(),
            fixture.retry_config().max_physical_attempts(),
            invocation_id.clone(),
            None,
            CallProvenance::default(),
        )
        .await;
        assert!(
            retry.is_ok(),
            "the single retry must reuse the granted reservation, not re-hit the gate: {retry:?}"
        );
        assert_eq!(
            retry.unwrap().reservation_id.as_deref(),
            Some(format!("invocation:{invocation_id}").as_str()),
            "the retry must land on the very reservation the gate paid for"
        );
        let decisions_after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM decisions")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(
            decisions_before, decisions_after,
            "the retry must not create a second gate decision for the same reservation"
        );
    }

    /// I1 pin: a coordinator that keeps hitting the same gate on successive
    /// calls must not file a second Decision Inbox card — the session-scoped
    /// dedupe (`find_open_reservation_gate_decision_for_session`) must find
    /// and reuse the first still-open one.
    #[tokio::test]
    async fn session_scoped_gate_auto_answer_does_not_duplicate_the_decision_on_a_retry() {
        let _env = hold_process_env();
        let fixture = Arc::new(FastAccountingProvider::paid(Usage::default()));
        let (_directory, manager, session, _completion) =
            fast_accounting_fixture(fixture.clone(), true).await;
        let pool = manager.storage().pool().await.unwrap().clone();

        let failure = ProviderAuthorizationFailure::NeedsGate {
            scope: crate::cost_router::budget::BudgetScope::Task,
            spent_usd: 5.0,
            held_usd: 0.0,
            requested_usd: 0.20,
            ceiling_usd: 5.0,
        };

        // First call: not headless yet, so the decision is created and left
        // open (mirrors the non-headless pin above) rather than immediately
        // auto-answered — isolates the dedupe assertion from the auto-answer
        // path itself.
        let first = session_scoped_provider_authorization_failure(
            &manager,
            &session,
            &uuid::Uuid::new_v4().to_string(),
            &failure,
            "budget gate detail".to_string(),
            false, // NOT headless — leaves the decision open
            "zai",
            "glm-4.7",
        )
        .await;
        assert_eq!(first.detail, "budget gate detail");
        // Y4a: nothing was granted, so nothing may be retried.
        assert!(!first.gate_grant_minted);
        let open_after_first: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM decisions WHERE goal_id IS NULL AND kind = 'choice' \
             AND status = 'open'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            open_after_first, 0,
            "a non-headless call creates no decision at all — nothing to dedupe against yet"
        );

        // Manually raise the decision the way a headless run would, then
        // confirm a second call finds and reuses it rather than filing a
        // duplicate.
        let cfg = crate::cost_router::budget::load_budget_config();
        let request = crate::cost_router::budget::with_requesting_session_id(
            crate::cost_router::budget::reservation_gate_decision_request(
                crate::cost_router::budget::BudgetScope::Task,
                5.0,
                0.0,
                0.20,
                5.0,
                cfg.task.gate,
                None,
                None,
            ),
            &session.id,
        );
        crate::decisions::create_decision(&pool, request)
            .await
            .unwrap();
        let open_after_manual: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM decisions WHERE goal_id IS NULL AND kind = 'choice' \
             AND status = 'open'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(open_after_manual, 1);

        let second = session_scoped_provider_authorization_failure(
            &manager,
            &session,
            &uuid::Uuid::new_v4().to_string(),
            &failure,
            "budget gate detail".to_string(),
            true, // headless this time — auto-answers the existing decision
            "zai",
            "glm-4.7",
        )
        .await;
        assert_eq!(second.detail, "budget gate detail");

        let total_reservation_gate_decisions: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM decisions WHERE goal_id IS NULL AND kind = 'choice' \
             AND json_extract(payload_json, '$.reservation_gate.requesting_session_id') = ?",
        )
        .bind(&session.id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            total_reservation_gate_decisions, 1,
            "the second call must reuse the existing decision, never file a duplicate"
        );
    }

    /// I1 pin: the mirror of `gate_auto_answer_is_a_no_op_when_not_headless`
    /// for the session-scoped path — a NON-headless coordinator call must
    /// leave any decision it raised open for a human, never auto-answer.
    #[tokio::test]
    async fn session_scoped_gate_auto_answer_is_a_no_op_when_not_headless() {
        let _env = hold_process_env();
        let fixture = Arc::new(FastAccountingProvider::paid(Usage::default()));
        let (_directory, manager, session, _completion) =
            fast_accounting_fixture(fixture.clone(), true).await;

        let failure = ProviderAuthorizationFailure::NeedsGate {
            scope: crate::cost_router::budget::BudgetScope::Task,
            spent_usd: 5.0,
            held_usd: 0.0,
            requested_usd: 0.20,
            ceiling_usd: 5.0,
        };
        let outcome = session_scoped_provider_authorization_failure(
            &manager,
            &session,
            &uuid::Uuid::new_v4().to_string(),
            &failure,
            "budget gate detail".to_string(),
            false, // NOT headless
            "zai",
            "glm-4.7",
        )
        .await;
        assert_eq!(outcome.detail, "budget gate detail");
        // Y4a: a non-headless gate is for a human — never an in-turn retry.
        assert!(!outcome.gate_grant_minted);

        let pool = manager.storage().pool().await.unwrap().clone();
        let any_decision: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM decisions")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(
            any_decision, 0,
            "a non-headless coordinator call must not even raise a decision"
        );
    }

    /// M2 pin (harness loop, Round F, Lane F3, from Lane G9's MEDIUM
    /// finding): a session that has already been auto-answered
    /// `SESSION_GATE_AUTO_ANSWER_CAP_DEFAULT` (5) times must be escalated
    /// honestly to a human on the next gate hit, not auto-answered again.
    /// Fakes the counter directly (5 already-answered `ACTOR_HEADLESS_
    /// POLICY` decisions inserted for this session) rather than driving 5
    /// real gate cycles, so this test is fast and exercises the counting
    /// query in isolation from the rest of the auto-answer machinery.
    #[tokio::test]
    async fn session_scoped_gate_auto_answer_escalates_once_the_cap_is_reached() {
        let _env = hold_process_env();
        let fixture = Arc::new(FastAccountingProvider::paid(Usage::default()));
        let (_directory, manager, session, _completion) =
            fast_accounting_fixture(fixture.clone(), true).await;
        let pool = manager.storage().pool().await.unwrap().clone();

        for i in 0..SESSION_GATE_AUTO_ANSWER_CAP_DEFAULT {
            let payload = serde_json::json!({
                "reservation_gate": { "requesting_session_id": session.id },
            });
            sqlx::query(
                "INSERT INTO decisions
                    (id, kind, goal_id, tier, headline, detail, payload_json,
                     status, answer, acted_by, resolved_at)
                 VALUES (?, 'choice', NULL, 1, 'fake auto-answer', 'fake auto-answer detail', ?,
                         'answered', 'choice', ?, ?)",
            )
            .bind(format!("fake-auto-answer-{i}"))
            .bind(payload.to_string())
            .bind(crate::decisions::ACTOR_HEADLESS_POLICY)
            .bind(chrono::Utc::now().to_rfc3339())
            .execute(&pool)
            .await
            .unwrap();
        }
        let count_before = session_scoped_auto_answer_count(&pool, &session.id).await;
        assert_eq!(
            count_before, SESSION_GATE_AUTO_ANSWER_CAP_DEFAULT,
            "setup: the fake counter must read back exactly the cap"
        );

        let failure = ProviderAuthorizationFailure::NeedsGate {
            scope: crate::cost_router::budget::BudgetScope::Task,
            spent_usd: 5.0,
            held_usd: 0.0,
            requested_usd: 0.20,
            ceiling_usd: 5.0,
        };
        let invocation_id = uuid::Uuid::new_v4().to_string();
        let outcome = session_scoped_provider_authorization_failure(
            &manager,
            &session,
            &invocation_id,
            &failure,
            "budget gate detail".to_string(),
            true, // headless — would normally auto-answer
            "zai",
            "glm-4.7",
        )
        .await;
        assert_eq!(
            outcome.detail, "budget gate detail",
            "the call still ends the turn honestly, it just must not auto-answer"
        );
        // Y4a: the cap escalates instead of auto-answering, so no reservation
        // was minted and the coordinator must NOT retry in place.
        assert!(
            !outcome.gate_grant_minted,
            "a capped session got no grant, so nothing authorizes an in-turn retry"
        );

        // No reservation was granted under this call's own invocation_id —
        // the auto-answer never ran.
        let reservation_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM cost_reservations WHERE invocation_id = ?")
                .bind(&invocation_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            reservation_count, 0,
            "a session past its auto-answer cap must not get a fresh grant"
        );

        // The decision this call raised (or reused) stays open — escalated
        // to a human, never silently answered — ACTOR_HEADLESS_POLICY is
        // never attributed to it.
        let decision =
            crate::decisions::find_open_reservation_gate_decision_for_session(&pool, &session.id)
                .await
                .unwrap();
        assert!(
            decision.is_some(),
            "a decision must exist and stay open for a human once the cap is reached"
        );
    }

    async fn insert_answered_gate_decision(
        pool: &sqlx::Pool<sqlx::Sqlite>,
        goal_id: Option<&str>,
        session_id: &str,
    ) {
        let payload = serde_json::json!({
            "reservation_gate": { "requesting_session_id": session_id },
        });
        sqlx::query(
            "INSERT INTO decisions
                (id, kind, goal_id, tier, headline, detail, payload_json,
                 status, answer, acted_by, resolved_at)
             VALUES (?, 'choice', ?, 1, 'fake auto-answer', 'fake auto-answer detail', ?,
                     'answered', 'choice', ?, ?)",
        )
        .bind(uuid::Uuid::new_v4().to_string())
        .bind(goal_id)
        .bind(payload.to_string())
        .bind(crate::decisions::ACTOR_HEADLESS_POLICY)
        .bind(chrono::Utc::now().to_rfc3339())
        .execute(pool)
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn goal_scoped_gate_auto_answer_escalates_once_the_cap_is_reached() {
        let _env = hold_process_env();
        let fixture = Arc::new(FastAccountingProvider::paid(Usage::default()));
        let (_directory, manager, session, _completion) =
            fast_accounting_fixture(fixture, true).await;
        let pool = manager.storage().pool().await.unwrap().clone();
        let card = dispatched_goal_card(&pool, &session.id).await;

        for _ in 0..GOAL_GATE_AUTO_ANSWER_CAP_DEFAULT {
            insert_answered_gate_decision(&pool, Some(&card.id), &session.id).await;
        }
        assert_eq!(
            goal_scoped_auto_answer_count(&pool, &card.id).await,
            GOAL_GATE_AUTO_ANSWER_CAP_DEFAULT
        );

        let failure = ProviderAuthorizationFailure::NeedsGate {
            scope: crate::cost_router::budget::BudgetScope::Task,
            spent_usd: 5.0,
            held_usd: 0.0,
            requested_usd: 0.20,
            ceiling_usd: 5.0,
        };
        let request = crate::cost_router::budget::reservation_gate_decision_request(
            crate::cost_router::budget::BudgetScope::Task,
            5.0,
            0.0,
            0.20,
            5.0,
            5.0,
            Some(card.id.clone()),
            None,
        );
        let decision = crate::decisions::create_decision(&pool, request)
            .await
            .unwrap();
        let invocation_id = uuid::Uuid::new_v4().to_string();
        let outcome = try_auto_answer_goal_scoped_reservation_gate(
            &pool,
            &card.id,
            &session,
            &invocation_id,
            &failure,
            &decision.id,
            true,
            &manager,
            "budget gate detail",
            "zai",
            "glm-4.7",
        )
        .await
        .expect("the cap must report an explicit not-minted outcome");
        assert_eq!(outcome.detail, "budget gate detail");
        assert!(!outcome.gate_grant_minted);

        let reservation_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM cost_reservations WHERE invocation_id = ?")
                .bind(&invocation_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(reservation_count, 0, "the ninth gate must not mint a grant");
        let reloaded = crate::decisions::get_decision(&pool, &decision.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reloaded.status, "open");
        assert!(reloaded.acted_by.is_none());
        assert_eq!(
            goal_scoped_auto_answer_count(&pool, &card.id).await,
            GOAL_GATE_AUTO_ANSWER_CAP_DEFAULT,
            "the ninth gate must stay unanswered for a human"
        );
    }

    #[tokio::test]
    async fn goal_scoped_gate_count_excludes_headless_escalation_answers() {
        let _env = hold_process_env();
        let fixture = Arc::new(FastAccountingProvider::paid(Usage::default()));
        let (_directory, manager, session, _completion) =
            fast_accounting_fixture(fixture, true).await;
        let pool = manager.storage().pool().await.unwrap().clone();
        let card = dispatched_goal_card(&pool, &session.id).await;

        sqlx::query(
            "INSERT INTO decisions
                (id, kind, goal_id, tier, headline, detail, payload_json,
                 status, answer, answer_note, acted_by, resolved_at)
             VALUES (?, 'choice', ?, 1, 'escalation', 'retry requested', '{}',
                     'answered', 'choice', 'headless escalation retry', ?, ?)",
        )
        .bind(uuid::Uuid::new_v4().to_string())
        .bind(&card.id)
        .bind(crate::decisions::ACTOR_HEADLESS_POLICY)
        .bind(chrono::Utc::now().to_rfc3339())
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(
            goal_scoped_auto_answer_count(&pool, &card.id).await,
            0,
            "headless escalation answers must not consume the reservation-gate cap"
        );

        insert_answered_gate_decision(&pool, Some(&card.id), &session.id).await;
        assert_eq!(goal_scoped_auto_answer_count(&pool, &card.id).await, 1);
    }

    #[tokio::test]
    async fn goal_scoped_gate_and_session_scoped_gate_counts_are_independent() {
        let _env = hold_process_env();
        let fixture = Arc::new(FastAccountingProvider::paid(Usage::default()));
        let (_directory, manager, session, _completion) =
            fast_accounting_fixture(fixture, true).await;
        let pool = manager.storage().pool().await.unwrap().clone();
        let card = dispatched_goal_card(&pool, &session.id).await;
        let other_card = dispatched_goal_card(&pool, &session.id).await;

        insert_answered_gate_decision(&pool, None, &session.id).await;
        assert_eq!(
            session_scoped_auto_answer_count(&pool, &session.id).await,
            1
        );
        assert_eq!(goal_scoped_auto_answer_count(&pool, &card.id).await, 0);

        // Even matching requesting_session_id values cannot inflate the
        // session counter. The goal counter spans worker sessions instead.
        insert_answered_gate_decision(&pool, Some(&card.id), &session.id).await;
        insert_answered_gate_decision(&pool, Some(&card.id), "another-worker").await;
        insert_answered_gate_decision(&pool, Some(&other_card.id), &session.id).await;
        assert_eq!(
            session_scoped_auto_answer_count(&pool, &session.id).await,
            1
        );
        assert_eq!(goal_scoped_auto_answer_count(&pool, &card.id).await, 2);
        assert_eq!(
            goal_scoped_auto_answer_count(&pool, &other_card.id).await,
            1
        );

        insert_answered_gate_decision(&pool, None, &session.id).await;
        assert_eq!(
            session_scoped_auto_answer_count(&pool, &session.id).await,
            2
        );
        assert_eq!(goal_scoped_auto_answer_count(&pool, &card.id).await, 2);
    }

    /// Grants a reservation for `session` via a headless gate auto-answer
    /// (the exact path `try_auto_answer_reservation_gate` takes on success),
    /// returning the `invocation_id` it was granted under.
    async fn grant_a_gate_reservation(
        pool: &sqlx::Pool<sqlx::Sqlite>,
        manager: &Arc<SessionManager>,
        session: &Session,
        card_id: &str,
        provider: &str,
        model: &str,
    ) -> String {
        let failure = ProviderAuthorizationFailure::NeedsGate {
            scope: crate::cost_router::budget::BudgetScope::Task,
            spent_usd: 5.0,
            held_usd: 0.0,
            requested_usd: 0.20,
            ceiling_usd: 5.0,
        };
        let request = crate::cost_router::budget::reservation_gate_decision_request(
            crate::cost_router::budget::BudgetScope::Task,
            5.0,
            0.0,
            0.20,
            5.0,
            5.0,
            Some(card_id.to_string()),
            None,
        );
        let decision = crate::decisions::create_decision(pool, request)
            .await
            .unwrap();
        let invocation_id = uuid::Uuid::new_v4().to_string();
        let outcome = try_auto_answer_reservation_gate(
            pool,
            card_id,
            session,
            &invocation_id,
            &failure,
            &decision.id,
            true, // headless
            manager,
            "budget gate detail",
            provider,
            model,
        )
        .await;
        assert_eq!(
            outcome,
            Some(ProviderAuthorizationOutcome {
                detail: "budget gate detail".to_string(),
                gate_grant_minted: true,
            }),
            "setup: the gate must have been headlessly auto-answered"
        );
        invocation_id
    }

    /// I1 pin (a): a session with a pending grant makes its next call
    /// without a new gate decision. `reusable_gate_grant_invocation_id`
    /// hands back the ORIGINAL `invocation_id`, and reusing it for the next
    /// `reserve_provider_invocation_for_model` call takes the idempotent
    /// `AlreadyReserved` fast path — no second gate decision is ever
    /// created. Pre-fix (no `granted_via_gate` marker / lookup), this
    /// function does not exist and the retry would have minted a fresh
    /// `invocation_id`, re-hitting the gate exactly as F10 traced.
    #[tokio::test]
    async fn reusable_gate_grant_invocation_id_lets_the_same_session_retry_without_a_new_gate_decision(
    ) {
        let _env = hold_process_env();
        let fixture = Arc::new(FastAccountingProvider::paid(Usage::default()));
        let (_directory, manager, session, _completion) =
            fast_accounting_fixture(fixture.clone(), true).await;
        let pool = manager.storage().pool().await.unwrap().clone();
        let card = dispatched_goal_card(&pool, &session.id).await;

        let granted_invocation_id = grant_a_gate_reservation(
            &pool,
            &manager,
            &session,
            &card.id,
            fixture.get_name(),
            &fixture.get_model_config().model_name,
        )
        .await;

        let reused = reusable_gate_grant_invocation_id(
            &manager,
            &session.id,
            fixture.get_name(),
            &fixture.get_model_config().model_name,
        )
        .await;
        assert_eq!(
            reused,
            Some(granted_invocation_id.clone()),
            "the session's own pending grant must be reused verbatim"
        );

        let decisions_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM decisions")
            .fetch_one(&pool)
            .await
            .unwrap();
        let retry = reserve_provider_invocation_for_model(
            Arc::clone(&manager),
            &session,
            fixture.get_name(),
            fixture.cost_tier(),
            fixture.get_model_config(),
            fixture.retry_config().max_physical_attempts(),
            reused.unwrap(),
            None,
            CallProvenance::default(),
        )
        .await;
        assert!(
            retry.is_ok(),
            "reusing the granted invocation_id must skip the gate: {retry:?}"
        );
        let decisions_after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM decisions")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(
            decisions_before, decisions_after,
            "no new gate decision may be created for a call that reuses a granted invocation_id"
        );
    }

    /// I1 pin (b): a different session cannot consume another session's
    /// grant. Looking it up under session B's id (never session A's, the one
    /// the grant actually belongs to) returns `None`, and the grant is left
    /// completely untouched — session A can still consume it afterward.
    #[tokio::test]
    async fn reusable_gate_grant_invocation_id_is_none_for_a_different_session() {
        let _env = hold_process_env();
        let fixture = Arc::new(FastAccountingProvider::paid(Usage::default()));
        let (_directory_a, manager, session_a, _completion_a) =
            fast_accounting_fixture(fixture.clone(), true).await;
        let session_b = manager
            .create_session(
                std::env::temp_dir(),
                "fast-accounting-b".to_string(),
                SessionType::Hidden,
                GooseMode::Auto,
            )
            .await
            .unwrap();
        manager.begin_budget_task(&session_b.id).await.unwrap();
        let session_b = manager.get_session(&session_b.id, false).await.unwrap();

        let pool = manager.storage().pool().await.unwrap().clone();
        let card = dispatched_goal_card(&pool, &session_a.id).await;
        let granted_invocation_id = grant_a_gate_reservation(
            &pool,
            &manager,
            &session_a,
            &card.id,
            fixture.get_name(),
            &fixture.get_model_config().model_name,
        )
        .await;

        let reused_by_b = reusable_gate_grant_invocation_id(
            &manager,
            &session_b.id,
            fixture.get_name(),
            &fixture.get_model_config().model_name,
        )
        .await;
        assert_eq!(
            reused_by_b, None,
            "a grant belongs to the session whose failed call it authorized, never to a different session"
        );

        // Untouched: session A can still find and reuse it.
        let reused_by_a = reusable_gate_grant_invocation_id(
            &manager,
            &session_a.id,
            fixture.get_name(),
            &fixture.get_model_config().model_name,
        )
        .await;
        assert_eq!(reused_by_a, Some(granted_invocation_id));
    }

    /// I1 pin (c): an expired grant re-gates. A grant older than
    /// `SessionManager::GRANT_CONSUME_TTL_SECS_DEFAULT` is released, not
    /// reused — the caller falls back to minting a fresh `invocation_id` and
    /// the ordinary gate/budget path runs again for it.
    #[tokio::test]
    async fn reusable_gate_grant_invocation_id_is_none_once_the_grant_has_expired() {
        let _env = hold_process_env();
        let fixture = Arc::new(FastAccountingProvider::paid(Usage::default()));
        let (_directory, manager, session, _completion) =
            fast_accounting_fixture(fixture.clone(), true).await;
        let pool = manager.storage().pool().await.unwrap().clone();
        let card = dispatched_goal_card(&pool, &session.id).await;
        let granted_invocation_id = grant_a_gate_reservation(
            &pool,
            &manager,
            &session,
            &card.id,
            fixture.get_name(),
            &fixture.get_model_config().model_name,
        )
        .await;

        // Backdate the grant's created_at past the TTL default (120s).
        let stale = (chrono::Utc::now() - chrono::Duration::seconds(200)).to_rfc3339();
        sqlx::query("UPDATE cost_reservations SET created_at = ? WHERE invocation_id = ?")
            .bind(&stale)
            .bind(&granted_invocation_id)
            .execute(&pool)
            .await
            .unwrap();

        let reused = reusable_gate_grant_invocation_id(
            &manager,
            &session.id,
            fixture.get_name(),
            &fixture.get_model_config().model_name,
        )
        .await;
        assert_eq!(reused, None, "a stale grant must re-gate, not be reused");

        let state: String =
            sqlx::query_scalar("SELECT state FROM cost_reservations WHERE invocation_id = ?")
                .bind(&granted_invocation_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            state, "released",
            "the expired grant must be released, not left pending forever"
        );
    }

    /// A free local provider that always succeeds and answers as the model it
    /// was asked to serve, recording every model it was asked for.
    struct EchoServedModelProvider {
        selected_models: Arc<Mutex<Vec<String>>>,
        model_config: ModelConfig,
    }

    impl EchoServedModelProvider {
        fn new() -> Self {
            Self {
                selected_models: Arc::new(Mutex::new(Vec::new())),
                model_config: ModelConfig {
                    model_name: "picked-strong-model".to_string(),
                    context_limit: Some(4_096),
                    max_tokens: Some(128),
                    fast_model_config: Some(Box::new(ModelConfig {
                        model_name: "provider-small-model".to_string(),
                        context_limit: Some(4_096),
                        max_tokens: Some(128),
                        ..ModelConfig::default()
                    })),
                    ..ModelConfig::default()
                },
            }
        }
    }

    #[async_trait]
    impl Provider for EchoServedModelProvider {
        fn get_name(&self) -> &str {
            "local-fixture"
        }

        fn cost_tier(&self) -> CostTier {
            CostTier::LocalFree
        }

        fn get_model_config(&self) -> ModelConfig {
            self.model_config.clone()
        }

        async fn stream(
            &self,
            model_config: &ModelConfig,
            _session_id: &str,
            _system: &str,
            _messages: &[Message],
            _tools: &[Tool],
        ) -> Result<MessageStream, ProviderError> {
            self.selected_models
                .lock()
                .unwrap()
                .push(model_config.model_name.clone());
            Ok(stream_from_single_message(
                Message::assistant().with_text("ok"),
                ProviderUsage::new(
                    model_config.model_name.clone(),
                    Usage {
                        input_tokens: Some(8),
                        output_tokens: Some(3),
                        total_tokens: Some(11),
                        ..Usage::default()
                    },
                ),
            ))
        }
    }

    async fn run_with_policy(policy: FastModelPolicy) -> (Vec<String>, String) {
        let fixture = EchoServedModelProvider::new();
        let selected_models = Arc::clone(&fixture.selected_models);
        let provider: Arc<dyn Provider> = Arc::new(fixture);
        let (_directory, manager, session, _completion) =
            fast_accounting_fixture(Arc::clone(&provider), false).await;
        let (_message, usage) = AccountedFastCompletion::complete_fast_accounted_with_purpose(
            manager,
            session,
            provider,
            "system",
            &[Message::user().with_text("hello")],
            &[],
            false,
            CallPurpose::Verification,
            policy,
        )
        .await
        .unwrap();
        let selected = selected_models.lock().unwrap().clone();
        (selected, usage.model)
    }

    /// AD2: a call that names a model is served by that model.
    #[tokio::test]
    async fn ad_keep_requested_model_calls_the_regular_model() {
        let _env = hold_process_env();
        let (selected, served) = run_with_policy(FastModelPolicy::KeepRequestedModel).await;
        assert_eq!(selected, ["picked-strong-model"]);
        assert_eq!(served, "picked-strong-model");
    }

    /// AD2: class (a) callers keep today's behaviour, the provider's fast model.
    #[tokio::test]
    async fn ad_use_provider_fast_model_calls_the_fast_model() {
        let _env = hold_process_env();
        let (selected, served) = run_with_policy(FastModelPolicy::UseProviderFastModel).await;
        assert_eq!(selected, ["provider-small-model"]);
        assert_eq!(served, "provider-small-model");
    }

    #[tokio::test]
    async fn coding_session_summary_bills_the_fast_model_as_context_maintenance() {
        let _env = hold_process_env();
        let dir = TempDir::new().unwrap();
        let manager = Arc::new(SessionManager::new(dir.path().to_path_buf()));
        let fixture = Arc::new(EchoServedModelProvider::new());
        let selected = Arc::clone(&fixture.selected_models);
        complete_coding_session_summary(
            Arc::clone(&manager),
            fixture,
            "summarize",
            &Message::user().with_text("terminal output"),
        )
        .await
        .unwrap();

        assert_eq!(
            selected.lock().unwrap().as_slice(),
            ["provider-small-model"]
        );
        let sessions = manager
            .list_sessions_by_types(&[SessionType::Hidden])
            .await
            .unwrap();
        let session = sessions
            .iter()
            .find(|s| s.name == "coding-session-summary")
            .unwrap();
        assert!(crate::session::session_manager::budget_task_id(&session.extension_data).is_some());
        let pool = manager.storage().pool().await.unwrap();
        let purposes: Vec<String> = sqlx::query_scalar(
            "SELECT call_purpose FROM cost_ledger WHERE session_id = ? AND model = 'provider-small-model'",
        )
        .bind(&session.id)
        .fetch_all(pool)
        .await
        .unwrap();
        assert_eq!(purposes, ["context_maintenance"]);
    }

    #[tokio::test]
    async fn coding_session_summary_never_retries_a_failed_paid_call_on_the_full_model() {
        let _env = hold_process_env();
        let dir = TempDir::new().unwrap();
        let manager = Arc::new(SessionManager::new(dir.path().to_path_buf()));
        let mut fixture = FastAccountingProvider::paid(Usage::default());
        fixture.fail = true;
        fixture.model_config = ModelConfig::new("claude-sonnet-4-5")
            .unwrap()
            .with_canonical_limits("anthropic")
            .with_fast("claude-haiku-4-5", "anthropic")
            .unwrap();
        let calls = Arc::clone(&fixture.calls);
        let result = complete_coding_session_summary(
            manager,
            Arc::new(fixture),
            "summarize",
            &Message::user().with_text("terminal output"),
        )
        .await;
        assert!(result.is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn ensure_background_session_attaches_durable_budget_task_for_new_and_legacy_sessions() {
        let _env = hold_process_env();
        let dir = tempfile::TempDir::new().unwrap();
        let manager = Arc::new(SessionManager::new(dir.path().to_path_buf()));

        // Case 1: brand-new hidden session gets a durable budget_task_id.
        let created = AccountedFastCompletion::ensure_background_session(
            Arc::clone(&manager),
            "growth-review:test-new",
        )
        .await
        .unwrap();
        let first_task_id =
            crate::session::session_manager::budget_task_id(&created.extension_data);
        assert!(
            first_task_id.is_some(),
            "new background session must have a durable budget_task_id"
        );

        // Calling again reuses the existing session and keeps the same budget_task_id.
        let reused = AccountedFastCompletion::ensure_background_session(
            Arc::clone(&manager),
            "growth-review:test-new",
        )
        .await
        .unwrap();
        assert_eq!(reused.id, created.id);
        assert_eq!(
            crate::session::session_manager::budget_task_id(&reused.extension_data),
            first_task_id
        );

        // Case 2: pre-existing legacy hidden session without a budget_task_id gets backfilled.
        let legacy = manager
            .create_session(
                dir.path().to_path_buf(),
                "growth-review:test-legacy".to_string(),
                SessionType::Hidden,
                GooseMode::Auto,
            )
            .await
            .unwrap();
        assert!(crate::session::session_manager::budget_task_id(&legacy.extension_data).is_none());

        let repaired = AccountedFastCompletion::ensure_background_session(
            Arc::clone(&manager),
            "growth-review:test-legacy",
        )
        .await
        .unwrap();
        assert_eq!(repaired.id, legacy.id);
        assert!(
            crate::session::session_manager::budget_task_id(&repaired.extension_data).is_some(),
            "legacy hidden session must be backfilled with a durable budget_task_id"
        );
    }

    #[tokio::test]
    async fn accounted_fast_refuses_paid_dispatch_without_a_durable_task() {
        let _env = hold_process_env();
        let fixture = Arc::new(FastAccountingProvider::paid(Usage::default()));
        let calls = Arc::clone(&fixture.calls);
        let (_directory, manager, session, _completion) =
            fast_accounting_fixture(fixture.clone(), false).await;

        assert!(AccountedFastCompletion::complete_fast_accounted(
            Arc::clone(&manager),
            session,
            fixture,
            "summarize",
            &[Message::user().with_text("hello")],
            &[],
            false,
        )
        .await
        .is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn accounted_full_refuses_paid_dispatch_without_a_durable_task() {
        let _env = hold_process_env();
        let fixture = Arc::new(FastAccountingProvider::paid(Usage::default()));
        let calls = Arc::clone(&fixture.calls);
        let (_directory, manager, session, _completion) =
            fast_accounting_fixture(fixture.clone(), false).await;

        assert!(AccountedFastCompletion::complete_accounted(
            Arc::clone(&manager),
            session,
            fixture,
            "summarize",
            &[Message::user().with_text("hello")],
            &[],
            false,
        )
        .await
        .is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn accounted_fast_missing_usage_keeps_the_paid_hold_unknown() {
        let _env = hold_process_env();
        let fixture = FastAccountingProvider::paid(Usage::default());
        let calls = Arc::clone(&fixture.calls);
        let (_directory, manager, session, completion) =
            fast_accounting_fixture(Arc::new(fixture), true).await;
        let log = CapturedReservationLog::default();
        let _subscriber = tracing::subscriber::set_default(reservation_log_subscriber(&log));

        assert!(crate::context_mgmt::AccountedFastCompletion::complete_fast(
            &completion,
            "summarize",
            &[Message::user().with_text("hello")],
            &[],
        )
        .await
        .is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let pool = manager.storage().pool().await.unwrap();
        let unknown: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM cost_reservations WHERE session_id = ? AND state = 'unknown'",
        )
        .bind(&session.id)
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(unknown, 1);
        let (reservation_id, invocation_id): (String, String) = sqlx::query_as(
            "SELECT reservation_id, invocation_id FROM cost_reservations WHERE session_id = ?",
        )
        .bind(&session.id)
        .fetch_one(pool)
        .await
        .unwrap();
        let event = log.text();
        let event = event
            .lines()
            .find(|line| line.contains("complete_fast_unknown_requested"))
            .expect("unknown transition has a diagnostic event");
        assert!(event.contains("cause=\"missing_usage\""), "{event}");
        assert!(event.contains(&reservation_id), "{event}");
        assert!(event.contains(&invocation_id), "{event}");
        assert!(event.contains("from_drop=false"), "{event}");
        assert!(
            !event.contains("hello") && !event.contains("fixture dispatch failed"),
            "{event}"
        );
    }

    #[tokio::test]
    async fn accounted_fast_paid_failure_does_not_dispatch_the_regular_fallback() {
        let _env = hold_process_env();
        let mut fixture = FastAccountingProvider::paid(Usage::default());
        fixture.fail = true;
        fixture.model_config = ModelConfig::new("claude-sonnet-4-5")
            .unwrap()
            .with_canonical_limits("anthropic")
            .with_fast("claude-haiku-4-5", "anthropic")
            .unwrap();
        let calls = Arc::clone(&fixture.calls);
        let (_directory, manager, session, completion) =
            fast_accounting_fixture(Arc::new(fixture), true).await;
        let log = CapturedReservationLog::default();
        let _subscriber = tracing::subscriber::set_default(reservation_log_subscriber(&log));

        let error = crate::context_mgmt::AccountedFastCompletion::complete_fast(
            &completion,
            "summarize",
            &[Message::user().with_text("hello")],
            &[],
        )
        .await
        .unwrap_err();
        assert!(
            matches!(
                error.downcast_ref::<ProviderError>(),
                Some(ProviderError::RequestFailed(message)) if message == "fixture dispatch failed"
            ),
            "typed provider error must survive paid settlement context: {error:#}"
        );
        assert!(
            error.to_string().contains("fixture dispatch failed"),
            "{error}"
        );

        // A paid fast error may have reached the remote provider. The full
        // model is deliberately not a second unauthorized physical attempt.
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let pool = manager.storage().pool().await.unwrap();
        let unknown: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM cost_reservations WHERE session_id = ? AND state = 'unknown'",
        )
        .bind(&session.id)
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(unknown, 1);
        let (reservation_id, invocation_id): (String, String) = sqlx::query_as(
            "SELECT reservation_id, invocation_id FROM cost_reservations WHERE session_id = ?",
        )
        .bind(&session.id)
        .fetch_one(pool)
        .await
        .unwrap();
        let event = log.text();
        let event = event
            .lines()
            .find(|line| line.contains("complete_fast_unknown_requested"))
            .expect("unknown transition has a diagnostic event");
        assert!(event.contains("cause=\"provider_error\""), "{event}");
        assert!(event.contains(&reservation_id), "{event}");
        assert!(event.contains(&invocation_id), "{event}");
        assert!(event.contains("from_drop=false"), "{event}");
        assert!(
            !event.contains("hello") && !event.contains("fixture dispatch failed"),
            "{event}"
        );
    }

    /// PX-C: with the shared governor configured, a paid pair whose price row
    /// has input, output and cache-read rates but NO cache-write rate
    /// (`deepseek/deepseek-chat`, from `published_prices.rs`) is authorized: the
    /// hold is made, equals (context - output) x max(input, cache_read) plus
    /// the capped output, and the run is not stopped.
    #[tokio::test]
    async fn strict_shared_governor_authorizes_a_priced_pair_without_a_cache_write_rate() {
        use crate::cost_router::{reservation, spend_governor};

        let provider = "deepseek";
        let model = "deepseek-chat";
        let pricing = crate::providers::canonical::maybe_get_pricing(provider, model)
            .expect("fixture pair must be priced");
        assert!(
            pricing.cache_write.is_none(),
            "fixture pair must carry no cache-write rate: {pricing:?}"
        );
        let input_rate = pricing.input.expect("input rate");
        let output_rate = pricing.output.expect("output rate");
        let cache_read_rate = pricing.cache_read.expect("cache-read rate");

        let model_config = ModelConfig::new(model)
            .unwrap()
            .with_canonical_limits(provider);
        let canonical_context =
            crate::providers::canonical::maybe_get_canonical_model(provider, model)
                .map(|canonical| canonical.limit.context)
                .filter(|context| *context > 0)
                .expect("fixture model must have authoritative canonical context");
        let strict =
            shared_governor_bound_model_config(model_config.clone(), Some(canonical_context), true)
                .unwrap();
        let context = strict.context_limit.expect("strict context");
        let output = usize::try_from(strict.max_tokens.expect("model max output"))
            .unwrap()
            .min(reservation::output_reservation_cap(&strict));
        let expected = ((context - output) as f64 / 1_000_000.0) * input_rate.max(cache_read_rate)
            + (output as f64 / 1_000_000.0) * output_rate;

        let directory = TempDir::new().unwrap();
        let db = directory.path().join("no-cache-write-rate.sqlite3");
        let _env = env_lock::lock_env([
            (spend_governor::DB_ENV, Some(db.to_str().unwrap())),
            (spend_governor::SCOPE_ENV, Some("no-cache-write-scope")),
            (spend_governor::RUN_ID_ENV, Some("no-cache-write-run")),
            (spend_governor::RUN_CEILING_ENV, Some("5")),
            (spend_governor::AGGREGATE_CEILING_ENV, None),
            (spend_governor::PROVIDER_CEILINGS_ENV, None),
            (reservation::RESERVE_ATTEMPTS_ENV, Some("1")),
        ]);
        let _governor_env = crate::cost_router::spend_governor::EnvScopeForTest::enter();

        let fixture = Arc::new(FastAccountingProvider::paid(Usage::default()));
        let (_directory, manager, session, _completion) =
            fast_accounting_fixture(fixture, true).await;
        let invocation_id = uuid::Uuid::new_v4().to_string();
        let result = reserve_provider_invocation_for_model(
            Arc::clone(&manager),
            &session,
            provider,
            CostTier::PaidApi,
            model_config,
            1,
            invocation_id.clone(),
            None,
            CallProvenance::default(),
        )
        .await;
        let invocation = match result {
            Ok(invocation) => invocation,
            Err(error) => panic!("a priced pair must be authorized: {error}"),
        };

        assert!(invocation.reservation_id.is_some());
        assert_eq!(invocation.attempts_reserved, Some(1));
        assert_eq!(invocation.reserved_output_tokens, Some(output));
        let pool = manager.storage().pool().await.unwrap();
        let held: f64 =
            sqlx::query_scalar("SELECT amount_usd FROM cost_reservations WHERE invocation_id = ?")
                .bind(&invocation_id)
                .fetch_one(pool)
                .await
                .unwrap();
        assert!(held.is_finite() && held > 0.0, "{held}");
        assert!(
            (held - expected).abs() < 1e-9,
            "hold {held} != (context - output) x max(input, cache_read) + output = {expected}"
        );
        assert!(spend_governor::open_from_env()
            .unwrap()
            .unwrap()
            .ensure_run_active()
            .is_ok());
    }

    /// PX-C: removing the cache-write refusal does not open the gate. A pair
    /// with no registry row has no authoritative context capacity, so the
    /// strict governor still refuses it as an operational stop before any
    /// hold, and the shared run latch is stopped.
    #[tokio::test]
    async fn strict_shared_governor_still_refuses_an_unpriced_pair() {
        use crate::cost_router::{reservation, spend_governor};

        let directory = TempDir::new().unwrap();
        let db = directory.path().join("unpriced-pair.sqlite3");
        let _env = env_lock::lock_env([
            (spend_governor::DB_ENV, Some(db.to_str().unwrap())),
            (spend_governor::SCOPE_ENV, Some("unpriced-pair-scope")),
            (spend_governor::RUN_ID_ENV, Some("unpriced-pair-run")),
            (spend_governor::RUN_CEILING_ENV, Some("5")),
            (spend_governor::AGGREGATE_CEILING_ENV, None),
            (spend_governor::PROVIDER_CEILINGS_ENV, None),
            (reservation::RESERVE_ATTEMPTS_ENV, Some("1")),
        ]);
        let _governor_env = crate::cost_router::spend_governor::EnvScopeForTest::enter();

        let fixture = Arc::new(FastAccountingProvider::paid(Usage::default()));
        let (_directory, manager, session, _completion) =
            fast_accounting_fixture(fixture, true).await;
        let result = reserve_provider_invocation_for_model(
            Arc::clone(&manager),
            &session,
            "deepseek",
            CostTier::PaidApi,
            ModelConfig::new("px-c-unregistered-model").unwrap(),
            1,
            uuid::Uuid::new_v4().to_string(),
            None,
            CallProvenance::default(),
        )
        .await;

        let Err(ProviderAuthorizationFailure::OperationalStop { reason }) = result else {
            panic!("an unregistered pair must be an operational stop");
        };
        assert!(
            reason.contains("no authoritative canonical context capacity"),
            "{reason}"
        );
        assert!(spend_governor::open_from_env()
            .unwrap()
            .unwrap()
            .ensure_run_active()
            .is_err());
    }

    #[tokio::test]
    async fn shared_cap_refusal_stops_paid_dispatch_and_later_free_fallback() {
        use crate::cost_router::spend_governor;
        let directory = TempDir::new().unwrap();
        let db = directory.path().join("run-stop.sqlite3");
        let _env = env_lock::lock_env([
            (spend_governor::DB_ENV, Some(db.to_str().unwrap())),
            (spend_governor::SCOPE_ENV, Some("accounted-stop-scope")),
            (spend_governor::RUN_ID_ENV, Some("accounted-stop-run")),
            (spend_governor::RUN_CEILING_ENV, Some("1.0")),
            (spend_governor::AGGREGATE_CEILING_ENV, None),
            (spend_governor::PROVIDER_CEILINGS_ENV, None),
        ]);
        let _governor_env = crate::cost_router::spend_governor::EnvScopeForTest::enter();
        // Real spend has used the ceiling, so this request fits on its own but
        // not on top of what was spent: a cap refusal, which latches the run
        // stop. (A request whose hold alone exceeds the ceiling is refused
        // without a stop since 2026-10-31, r44-parity-c, so a near-zero
        // ceiling no longer exercises this path.)
        let governor = spend_governor::open_from_env().unwrap().unwrap();
        governor
            .reserve("prior-spend", "anthropic", "claude-haiku-4.5", 0.999, 1)
            .unwrap();
        governor
            .finalize(
                "prior-spend",
                spend_governor::GovernorState::Settled,
                Some(0.999),
            )
            .unwrap();
        let mut paid = FastAccountingProvider::paid(Usage::default());
        // Use the exact canonical identity so this exercises cap refusal,
        // independently of alias-resolution or unverified-price stops.
        paid.model_config = ModelConfig::new("claude-haiku-4.5")
            .unwrap()
            .with_canonical_limits("anthropic");
        let paid_calls = Arc::clone(&paid.calls);
        let (_paid_dir, manager, session, completion) =
            fast_accounting_fixture(Arc::new(paid), true).await;
        let error = crate::context_mgmt::AccountedFastCompletion::complete_fast(
            &completion,
            "summarize",
            &[Message::user().with_text("hello")],
            &[],
        )
        .await
        .unwrap_err();
        assert!(
            error.to_string().contains("SPEND_GOVERNOR_STOP:"),
            "{error}"
        );
        assert!(error.to_string().contains("ceiling"), "{error}");
        assert_eq!(paid_calls.load(Ordering::SeqCst), 0);
        assert!(spend_governor::open_from_env()
            .unwrap()
            .unwrap()
            .ensure_run_active()
            .is_err());

        let free = LocalFastFallbackProvider::new();
        let free_calls = Arc::clone(&free.calls);
        let (_free_dir, _free_manager, _free_session, free_completion) =
            fast_accounting_fixture(Arc::new(free), false).await;
        let followup = crate::context_mgmt::AccountedFastCompletion::complete_fast(
            &free_completion,
            "summarize",
            &[Message::user().with_text("hello")],
            &[],
        )
        .await
        .unwrap_err();
        assert!(
            followup.to_string().contains("SPEND_GOVERNOR_STOP:"),
            "{followup}"
        );
        assert_eq!(free_calls.load(Ordering::SeqCst), 0);
        // Refusal was before transport, so the session reservation is released
        // and neither a fake charge nor an unknown remote effect is invented.
        let pool = manager.storage().pool().await.unwrap();
        let held: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM cost_reservations WHERE session_id=? AND state IN ('held','unknown')",
        ).bind(&session.id).fetch_one(pool).await.unwrap();
        assert_eq!(held, 0);
    }

    /// r54 (2026-11-11): the same cap refusal inside `optional_call` (the
    /// review gate's reviewer) refuses that call only. Nothing is sent, the
    /// local hold taken before the governor check is released, the error
    /// carries the optional-call marker instead of the stop marker, the run is
    /// not stopped, and the worker's next reservation is authorized. A
    /// worker's own refusal still stops the run.
    #[tokio::test]
    async fn shared_cap_refusal_of_an_optional_call_refuses_that_call_only() {
        use crate::cost_router::spend_governor;
        let directory = TempDir::new().unwrap();
        let db = directory.path().join("optional-call.sqlite3");
        let _env = env_lock::lock_env([
            (spend_governor::DB_ENV, Some(db.to_str().unwrap())),
            (spend_governor::SCOPE_ENV, Some("optional-call-scope")),
            (spend_governor::RUN_ID_ENV, Some("optional-call-run")),
            (spend_governor::RUN_CEILING_ENV, None),
            (spend_governor::AGGREGATE_CEILING_ENV, None),
            (
                spend_governor::PROVIDER_CEILINGS_ENV,
                Some(r#"{"anthropic": 1.0, "deepseek": 2.0}"#),
            ),
        ]);
        let _governor_env = spend_governor::EnvScopeForTest::enter();
        let governor = spend_governor::open_from_env().unwrap().unwrap();
        governor
            .reserve("prior-spend", "anthropic", "claude-haiku-4.5", 0.999, 1)
            .unwrap();
        governor
            .finalize(
                "prior-spend",
                spend_governor::GovernorState::Settled,
                Some(0.999),
            )
            .unwrap();
        let mut paid = FastAccountingProvider::paid(Usage::default());
        paid.model_config = ModelConfig::new("claude-haiku-4.5")
            .unwrap()
            .with_canonical_limits("anthropic");
        let paid_calls = Arc::clone(&paid.calls);
        let (_paid_dir, manager, session, completion) =
            fast_accounting_fixture(Arc::new(paid), true).await;

        let error = spend_governor::optional_call(
            crate::context_mgmt::AccountedFastCompletion::complete_fast(
                &completion,
                "review",
                &[Message::user().with_text("hello")],
                &[],
            ),
        )
        .await
        .unwrap_err();
        let text = error.to_string();
        assert!(spend_governor::is_optional_call_refusal(&text), "{text}");
        assert!(!is_shared_spend_governor_stop(&error), "{text}");
        assert!(text.contains("provider ceiling $1.0000"), "{text}");
        assert_eq!(paid_calls.load(Ordering::SeqCst), 0);
        governor
            .ensure_run_active()
            .expect("an optional call's refusal must not stop the run");
        let pool = manager.storage().pool().await.unwrap();
        let states: Vec<String> =
            sqlx::query_scalar("SELECT state FROM cost_reservations WHERE session_id=?")
                .bind(&session.id)
                .fetch_all(pool)
                .await
                .unwrap();
        assert_eq!(states, ["released"]);

        let worker = reserve_provider_invocation_for_model(
            Arc::clone(&manager),
            &session,
            "deepseek",
            CostTier::PaidApi,
            ModelConfig::new("deepseek-chat")
                .unwrap()
                .with_canonical_limits("deepseek"),
            1,
            uuid::Uuid::new_v4().to_string(),
            None,
            CallProvenance::default(),
        )
        .await;
        if let Err(error) = worker {
            panic!("the worker's next call must be authorized: {error}");
        }

        let worker_error = crate::context_mgmt::AccountedFastCompletion::complete_fast(
            &completion,
            "summarize",
            &[Message::user().with_text("hello")],
            &[],
        )
        .await
        .unwrap_err();
        assert!(
            is_shared_spend_governor_stop(&worker_error),
            "{worker_error}"
        );
        assert_eq!(paid_calls.load(Ordering::SeqCst), 0);
        assert!(governor.ensure_run_active().is_err());
    }

    #[tokio::test]
    async fn shared_spend_marker_survives_accounted_local_failure_and_blocks_fallback() {
        let _env = hold_process_env();
        let fixture = LocalFastFallbackProvider::stopping_on_first_attempt();
        let calls = Arc::clone(&fixture.calls);
        let selected_models = Arc::clone(&fixture.selected_models);
        let (_directory, _manager, _session, completion) =
            fast_accounting_fixture(Arc::new(fixture), false).await;

        let error = crate::context_mgmt::AccountedFastCompletion::complete_fast(
            &completion,
            "summarize",
            &[Message::user().with_text("hello")],
            &[],
        )
        .await
        .unwrap_err();

        assert!(is_shared_spend_governor_stop(&error), "{error:#}");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            selected_models.lock().unwrap().as_slice(),
            ["fast-local-model"]
        );
    }

    #[tokio::test]
    async fn accounted_fast_local_failure_retries_the_full_model_as_a_separate_attempt() {
        let _env = hold_process_env();
        let fixture = LocalFastFallbackProvider::new();
        let calls = Arc::clone(&fixture.calls);
        let selected_models = Arc::clone(&fixture.selected_models);
        let (_directory, manager, session, completion) =
            fast_accounting_fixture(Arc::new(fixture), false).await;

        crate::context_mgmt::AccountedFastCompletion::complete_fast(
            &completion,
            "summarize",
            &[Message::user().with_text("hello")],
            &[],
        )
        .await
        .unwrap();

        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(
            selected_models.lock().unwrap().as_slice(),
            ["fast-local-model", "full-local-model"]
        );
        let pool = manager.storage().pool().await.unwrap();
        let rows: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM cost_ledger WHERE session_id = ? AND model = 'full-local-model'",
        )
        .bind(&session.id)
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(rows, 1);
    }

    /// v60 (node A4): the local fast->regular fallback is a re-dispatch after
    /// a failed call, so its ledger row says `retry`, names a prior call id,
    /// and carries the observed outcome of the complete response.
    #[tokio::test]
    async fn accounted_fast_local_fallback_row_is_labelled_retry_with_outcome() {
        let _env = hold_process_env();
        let fixture = LocalFastFallbackProvider::new();
        let (_directory, manager, session, completion) =
            fast_accounting_fixture(Arc::new(fixture), false).await;

        crate::context_mgmt::AccountedFastCompletion::complete_fast(
            &completion,
            "summarize",
            &[Message::user().with_text("hello")],
            &[],
        )
        .await
        .unwrap();

        let pool = manager.storage().pool().await.unwrap();
        type ProvenanceRow = (
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<i64>,
            Option<String>,
        );
        let (call_id, purpose, retry_of, trigger, evidence, tool_calls, kind): ProvenanceRow =
            sqlx::query_as(
                "SELECT call_id, call_purpose, retry_of_call_id, trigger_ref, pre_call_evidence,
                    tool_call_count, completion_kind
             FROM cost_ledger WHERE session_id = ? AND model = 'full-local-model'",
            )
            .bind(&session.id)
            .fetch_one(pool)
            .await
            .unwrap();
        assert_eq!(purpose.as_deref(), Some("retry"));
        let retry_of = retry_of.expect("a retry must name the failed invocation");
        assert_ne!(retry_of, call_id, "retry_of_call_id is the EARLIER call");
        assert_eq!(trigger, None, "the fixture handle knew no trigger");
        assert_eq!(evidence, None, "no caller populates pre_call_evidence yet");
        assert_eq!(tool_calls, Some(0));
        assert_eq!(kind.as_deref(), Some("text"));
    }

    /// v60 (node A4): the main loop labels a call only from facts it holds.
    #[test]
    fn turn_call_provenance_labels_only_what_the_loop_knows() {
        use rmcp::model::{CallToolResult, Content};

        let user = Message::user().with_text("do the thing").with_id("m1");
        // First iteration answering the user's own message.
        let first = turn_call_provenance(std::slice::from_ref(&user), 1, None);
        assert_eq!(first.purpose, CallPurpose::UserResponse);
        assert_eq!(first.trigger_ref.as_deref(), Some("message:m1"));
        assert_eq!(first.retry_of_call_id, None);
        assert_eq!(first.pre_call_evidence, None);

        // After tool results: a tool continuation, triggered by the last one.
        let tool_results = Message::user()
            .with_tool_response(
                "tc-1",
                Ok(CallToolResult::success(vec![Content::text("a")])),
            )
            .with_tool_response(
                "tc-2",
                Ok(CallToolResult::success(vec![Content::text("b")])),
            );
        let history = vec![
            user.clone(),
            Message::assistant().with_text("calling tools"),
            tool_results,
        ];
        let cont = turn_call_provenance(&history, 2, None);
        assert_eq!(cont.purpose, CallPurpose::ToolContinuation);
        assert_eq!(cont.trigger_ref.as_deref(), Some("tool_result:tc-2"));

        // A re-run after a failed invocation is a retry of it, trigger kept.
        let retry = turn_call_provenance(&history, 3, Some("failed-call".to_string()));
        assert_eq!(retry.purpose, CallPurpose::Retry);
        assert_eq!(retry.retry_of_call_id.as_deref(), Some("failed-call"));
        assert_eq!(retry.trigger_ref.as_deref(), Some("tool_result:tc-2"));

        // A later iteration answering a harness-injected user note: unknown.
        let nudge = Message::user().with_text("keep going").with_id("n1");
        let later = turn_call_provenance(&[user.clone(), nudge], 4, None);
        assert_eq!(later.purpose, CallPurpose::Unknown);
        assert_eq!(later.trigger_ref.as_deref(), Some("message:n1"));

        // Assistant-last or empty history: nothing is claimed.
        let assistant_last = turn_call_provenance(&[Message::assistant().with_text("hi")], 1, None);
        assert_eq!(assistant_last, CallProvenance::default());
        assert_eq!(
            turn_call_provenance(&[], 1, None),
            CallProvenance::default()
        );
    }

    /// Collects what a scoped `tracing` subscriber writes, so a test can read
    /// the reservation seam's log line back.
    #[derive(Clone, Default)]
    struct CapturedReservationLog(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for CapturedReservationLog {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl CapturedReservationLog {
        fn text(&self) -> String {
            String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
        }
    }

    fn reservation_log_subscriber(
        log: &CapturedReservationLog,
    ) -> impl tracing::Subscriber + Send + Sync + 'static {
        let writer = log.clone();
        tracing_subscriber::fmt()
            .with_writer(move || writer.clone())
            .with_ansi(false)
            .with_max_level(tracing::Level::INFO)
            .finish()
    }

    #[tokio::test]
    async fn fast_unknown_drop_diagnostics_keep_the_original_cause_without_a_runtime() {
        let _env = hold_process_env();
        let directory = TempDir::new().unwrap();
        let manager = Arc::new(SessionManager::new(directory.path().to_path_buf()));
        // SQLx needs a runtime to construct the manager. Keep its owning Arc
        // here while exercising Drop on a plain thread with no Tokio context.
        std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    assert!(tokio::runtime::Handle::try_current().is_err());
                    for (cause, label) in [
                        (FastUnknownCause::CancelledOrDropped, "cancelled_or_dropped"),
                        (FastUnknownCause::ProviderError, "provider_error"),
                        (FastUnknownCause::MissingUsage, "missing_usage"),
                        (FastUnknownCause::SettlementFailure, "settlement_failure"),
                        (
                            FastUnknownCause::NotSentReleaseFailure,
                            "not_sent_release_failure",
                        ),
                    ] {
                        let log = CapturedReservationLog::default();
                        let _subscriber =
                            tracing::subscriber::set_default(reservation_log_subscriber(&log));
                        let mut guard = FastReservationUnknownGuard::new(
                            Arc::clone(&manager),
                            Some("reservation-fixture".to_string()),
                            "invocation-fixture".to_string(),
                        );
                        guard.unknown_cause = cause;
                        // Without a runtime cleanup cannot spawn, but the correlation
                        // still survives and the event does not claim a successful write.
                        drop(guard);
                        let text = log.text();
                        assert!(text.contains("complete_fast_unknown_requested"), "{text}");
                        assert!(text.contains(&format!("cause=\"{label}\"")), "{text}");
                        assert!(text.contains("reservation-fixture"), "{text}");
                        assert!(text.contains("invocation-fixture"), "{text}");
                        assert!(text.contains("from_drop=true"), "{text}");
                    }
                    let log = CapturedReservationLog::default();
                    let _subscriber =
                        tracing::subscriber::set_default(reservation_log_subscriber(&log));
                    let mut guard = FastReservationUnknownGuard::new(
                        Arc::clone(&manager),
                        Some("settled-reservation".to_string()),
                        "settled-invocation".to_string(),
                    );
                    guard.disarm();
                    drop(guard);
                    assert!(log.text().is_empty(), "a settled call must not log unknown");
                })
                .join()
                .unwrap();
        });
    }

    // 2026-09-19: QA could not confirm the prompt-sized hold in the live app
    // because the only run after the redeploy failed over to a free local
    // model, and a free call left no reservation line at all. The unpaid exit
    // must now say it ran, and carry the prompt count the seam was handed.
    #[tokio::test]
    async fn an_unpaid_call_logs_that_it_skipped_the_hold_and_what_it_counted() {
        let _env = hold_process_env();
        let fixture = LocalFastFallbackProvider::new();
        let (_directory, manager, session, _completion) =
            fast_accounting_fixture(Arc::new(fixture.clone()), false).await;
        let log = CapturedReservationLog::default();
        let _guard = tracing::subscriber::set_default(reservation_log_subscriber(&log));

        let invocation = reserve_provider_invocation_for_model(
            Arc::clone(&manager),
            &session,
            fixture.get_name(),
            fixture.cost_tier(),
            fixture.get_model_config(),
            fixture.retry_config().max_physical_attempts(),
            uuid::Uuid::new_v4().to_string(),
            Some(1_234),
            CallProvenance::default(),
        )
        .await
        .expect("a free local call needs no paid authorization");

        assert!(invocation.reservation_id.is_none());
        assert!(invocation.attempts_reserved.is_none());
        let text = log.text();
        assert!(
            text.contains("reservation skipped: unpaid tier holds no dollars"),
            "{text}"
        );
        assert!(text.contains("provider=local-fixture"), "{text}");
        assert!(text.contains("counted_prompt_tokens=Some(1234)"), "{text}");
        assert!(
            !text.contains("reservation bound computed"),
            "a free call must not claim a paid hold: {text}"
        );
    }

    // The paid line is what QA greps for on a real paid run; pin that it names
    // the count it was given and the input the hold actually covers.
    #[tokio::test]
    async fn a_paid_call_logs_the_counted_prompt_and_the_input_it_reserved() {
        let _env = hold_process_env();
        let fixture = Arc::new(FastAccountingProvider::paid(Usage::default()));
        let (_directory, manager, session, _completion) =
            fast_accounting_fixture(fixture.clone(), true).await;
        let model_config = fixture.get_model_config();
        let window = model_config.context_limit.unwrap()
            - usize::try_from(model_config.max_tokens.unwrap()).unwrap();
        let counted = 1_000usize;
        let expected_input =
            (counted + crate::cost_router::reservation::prompt_token_margin(counted)).min(window);
        let log = CapturedReservationLog::default();
        let _guard = tracing::subscriber::set_default(reservation_log_subscriber(&log));

        // The outcome depends on the configured budget; the log line is
        // written before the budget is consulted, which is what this pins.
        let _ = reserve_provider_invocation_for_model(
            Arc::clone(&manager),
            &session,
            fixture.get_name(),
            fixture.cost_tier(),
            model_config,
            fixture.retry_config().max_physical_attempts(),
            uuid::Uuid::new_v4().to_string(),
            Some(counted),
            CallProvenance::default(),
        )
        .await;

        let text = log.text();
        assert!(text.contains("reservation bound computed"), "{text}");
        assert!(text.contains("counted_prompt_tokens=Some(1000)"), "{text}");
        assert!(
            text.contains(&format!("reserved_input_tokens={expected_input}")),
            "{text}"
        );
        assert!(!text.contains("reservation skipped"), "{text}");
    }

    #[tokio::test]
    async fn accounted_fast_cancelled_paid_dispatch_keeps_the_hold_unknown() {
        let _env = hold_process_env();
        let fixture = PendingPaidProvider {
            calls: Arc::new(AtomicUsize::new(0)),
            model_config: ModelConfig::new("claude-haiku-4-5")
                .unwrap()
                .with_canonical_limits("anthropic"),
        };
        let calls = Arc::clone(&fixture.calls);
        let (_directory, manager, session, completion) =
            fast_accounting_fixture(Arc::new(fixture), true).await;
        let completion = Arc::new(completion);
        let task = tokio::spawn({
            let completion = Arc::clone(&completion);
            async move {
                crate::context_mgmt::AccountedFastCompletion::complete_fast(
                    completion.as_ref(),
                    "summarize",
                    &[Message::user().with_text("hello")],
                    &[],
                )
                .await
            }
        });

        tokio::time::timeout(Duration::from_secs(2), async {
            while calls.load(Ordering::SeqCst) == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("pending provider must reach dispatch before cancellation");
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());

        let pool = manager.storage().pool().await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let unknown: i64 = sqlx::query_scalar(
                    "SELECT COUNT(*) FROM cost_reservations WHERE session_id = ? AND state = 'unknown'",
                )
                .bind(&session.id)
                .fetch_one(pool)
                .await
                .unwrap();
                if unknown == 1 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("cancellation guard must mark the paid hold unknown");
    }

    #[async_trait]
    impl Provider for NamedMockProvider {
        fn get_name(&self) -> &str {
            self.name
        }

        fn get_model_config(&self) -> ModelConfig {
            self.model_config.clone()
        }

        async fn stream(
            &self,
            _model_config: &ModelConfig,
            _session_id: &str,
            _system: &str,
            _messages: &[Message],
            _tools: &[Tool],
        ) -> Result<MessageStream, ProviderError> {
            let message = Message::assistant().with_text("ok");
            let usage = ProviderUsage::new(self.name.to_string(), Usage::default());
            Ok(stream_from_single_message(message, usage))
        }
    }

    /// M3: session 20260831_10 had NO model-identity fact anywhere in its
    /// prompt, so when the harness silently moved it off `qwen38_split` the
    /// model confabulated a third model name entirely. The line must be live
    /// (it follows a switch) and volatile (it must not bust the cached prefix).
    #[tokio::test]
    async fn the_prompt_says_which_model_is_actually_serving() -> anyhow::Result<()> {
        let _env = hold_process_env();
        let agent = crate::agents::Agent::new();
        let session = agent
            .config
            .session_manager
            .create_session(
                std::env::current_dir().unwrap(),
                "test-model-identity".to_string(),
                SessionType::Hidden,
                GooseMode::default(),
            )
            .await?;

        agent
            .update_provider(
                std::sync::Arc::new(NamedMockProvider {
                    name: "qwen38_split",
                    model_config: ModelConfig::new("qwen3.8-27b").unwrap(),
                }),
                &session.id,
            )
            .await?;
        let (_, _, parts) = agent
            .prepare_tools_and_prompt(&session.id, session.working_dir.as_path())
            .await?;
        assert!(
            parts
                .volatile_suffix()
                .contains("Model: qwen38_split/qwen3.8-27b"),
            "no live model identity in the volatile tail: {}",
            parts.volatile_suffix()
        );
        assert!(
            !parts.stable_prefix().contains("qwen38_split"),
            "a per-turn fact in the cached prefix busts the prompt cache"
        );
        // T5: the rule for reading that line is fixed text, so it is cached.
        assert!(
            parts
                .stable_prefix()
                .contains(crate::agents::prompt_manager::MODEL_IDENTITY_RULE),
            "the identity rule must ride in the cached prefix"
        );
        assert!(
            !parts
                .volatile_suffix()
                .contains("Never claim to be any other model"),
            "the rule must not be re-sent every turn"
        );

        // The failover: same session, different provider AND model.
        agent
            .update_provider(
                std::sync::Arc::new(NamedMockProvider {
                    name: "anthropic",
                    model_config: ModelConfig::new("claude-haiku-4-5").unwrap(),
                }),
                &session.id,
            )
            .await?;
        let (_, _, parts) = agent
            .prepare_tools_and_prompt(&session.id, session.working_dir.as_path())
            .await?;
        assert!(
            parts
                .volatile_suffix()
                .contains("Model: anthropic/claude-haiku-4-5"),
            "identity did not follow the switch: {}",
            parts.volatile_suffix()
        );
        assert!(
            !parts.render().contains("qwen38_split"),
            "the pre-failover identity survived the switch: {}",
            parts.render()
        );
        Ok(())
    }

    /// Byte budget for the serialized tool list a default text-chat session
    /// sends (name + description + input schema of every tool). Stated, not
    /// derived: it is the measured core set (about 48 KB of schema in M1's
    /// per-tool sizes) plus ~40 percent headroom. The unfiltered catalog is
    /// ~170 KB. Tighten it from the printed size once a gate has run.
    const TEXT_CHAT_TOOL_BYTE_BUDGET: usize = 70_000;

    /// Defect B (2026-11-17 app E2E): enabling a deferred tool spliced its
    /// schema into the name-sorted tools array, so every byte after that
    /// position changed. Now:
    /// - a session that enabled nothing sends exactly today's request
    ///   (name-sorted, nothing flagged);
    /// - enabled tools follow the core set in enable order, so every enable
    ///   appends and each request's tool list is a byte-identical prefix of
    ///   the next one's on the wire;
    /// - Anthropic's one tools breakpoint stays on the last core tool.
    #[tokio::test]
    async fn enabling_a_tool_appends_after_the_core_tools_20261117() -> anyhow::Result<()> {
        let _env = hold_process_env();
        use crate::agents::tool_tiering::{self, TierPlan};
        use crate::agents::{AgentRunnerConfig, ExtensionConfig, GoosePlatform};

        fn names(tools: &[Tool]) -> Vec<String> {
            tools.iter().map(|tool| tool.name.to_string()).collect()
        }
        fn carries_breakpoint_flag(tool: &Tool) -> bool {
            let key = crate::cost_router::cache::TOOLS_CACHE_BREAKPOINT_META_KEY;
            tool.meta
                .as_ref()
                .is_some_and(|meta| meta.0.contains_key(key))
        }
        fn anthropic_markers(tools: &[Tool]) -> Vec<usize> {
            crate::providers::formats::anthropic::format_tools(tools)
                .iter()
                .enumerate()
                .filter(|(_, spec)| spec.get("cache_control").is_some())
                .map(|(index, _)| index)
                .collect()
        }

        let agent = crate::agents::Agent::with_config(AgentRunnerConfig::new(
            std::sync::Arc::new(crate::session::SessionManager::instance()),
            crate::config::permission::PermissionManager::instance(),
            None,
            GooseMode::default(),
            true,
            GoosePlatform::GooseDesktop,
        ));
        let chat = agent
            .config
            .session_manager
            .create_session(
                std::env::current_dir().unwrap(),
                "test-enable-appends".to_string(),
                SessionType::User,
                GooseMode::default(),
            )
            .await?;
        agent
            .update_provider(
                std::sync::Arc::new(MockProvider {
                    model_config: ModelConfig::new("mock-model").unwrap(),
                }),
                &chat.id,
            )
            .await?;
        for name in [
            "developer",
            "extensionmanager",
            "projectmanager",
            "orchestrator",
        ] {
            let cfg = ExtensionConfig::Platform {
                name: name.to_string(),
                description: name.to_string(),
                display_name: None,
                bundled: Some(true),
                available_tools: vec![],
            };
            agent.add_extension(cfg, &chat.id).await?;
        }
        let tier_cfg = tool_tiering::TierConfig::defaults();
        let working_dir = chat.working_dir.as_path();
        let (before, _, _) = agent
            .prepare_tools_and_prompt_with(&chat.id, working_dir, &tier_cfg)
            .await?;

        // Exactly today's request: name-sorted, nothing flagged, repeatable.
        assert!(before.windows(2).all(|pair| pair[0].name <= pair[1].name));
        assert!(before.iter().all(|tool| !carries_breakpoint_flag(tool)));
        let (again, _, _) = agent
            .prepare_tools_and_prompt_with(&chat.id, working_dir, &tier_cfg)
            .await?;
        assert_eq!(
            serde_json::to_string(&again)?,
            serde_json::to_string(&before)?
        );

        // Two deferred tools the model may see, enabled in DESCENDING name
        // order: a name sort would splice the first into the core set and
        // put the second in front of it.
        let plan = TierPlan {
            allowlist: tier_cfg.allowlist.clone(),
            ..Default::default()
        };
        let full = agent.list_tools(&chat.id, None).await;
        let mut deferred: Vec<String> = full
            .iter()
            .filter(|tool| !plan.is_visible(tool) && is_tool_visible_to_model(tool))
            .map(|tool| tool.name.to_string())
            .collect();
        deferred.sort();
        let (first, last) = match deferred.as_slice() {
            [first, .., last] => (first.clone(), last.clone()),
            _ => panic!("two deferred tools needed: {deferred:?}"),
        };
        let last_core = before.last().expect("core tools").name.to_string();
        assert!(first < last_core, "{first} vs {last_core}");

        tool_tiering::enable_for_session(&chat.id, [last.clone()]);
        let one = agent
            .prepare_tools_and_prompt_with(&chat.id, working_dir, &tier_cfg)
            .await;
        tool_tiering::enable_for_session(&chat.id, [first.clone()]);
        let two = agent
            .prepare_tools_and_prompt_with(&chat.id, working_dir, &tier_cfg)
            .await;
        tool_tiering::clear_session(&chat.id);
        let ((one, _, _), (two, _, _)) = (one?, two?);

        // Each enable appends, in enable order.
        assert_eq!(names(&one), [names(&before), vec![last.clone()]].concat());
        assert_eq!(names(&two), [names(&before), vec![last, first]].concat());

        // On the wire (OpenAI's list carries neither meta nor cache markers),
        // each request's tool list is a byte-identical prefix of the next.
        let wire0 = crate::providers::formats::openai::format_tools(&before)?;
        let wire1 = crate::providers::formats::openai::format_tools(&one)?;
        let wire2 = crate::providers::formats::openai::format_tools(&two)?;
        assert_eq!(&wire1[..wire0.len()], &wire0[..]);
        assert_eq!(&wire2[..wire1.len()], &wire1[..]);

        // Anthropic: the one tools breakpoint stays on the last core tool.
        let last_core_index = before.len() - 1;
        assert_eq!(anthropic_markers(&before), vec![last_core_index]);
        assert_eq!(anthropic_markers(&one), vec![last_core_index]);
        assert_eq!(anthropic_markers(&two), vec![last_core_index]);
        Ok(())
    }

    /// CHATFIX C3 regression: the REAL tool list `prepare_tools_and_prompt`
    /// builds for a default desktop chat session is slim, holds only core
    /// tools, and is far smaller than the same agent's full catalog; a session
    /// that is not interactive chat keeps the full catalog.
    #[tokio::test]
    async fn text_chat_prefix_is_slim_by_default_20261019() -> anyhow::Result<()> {
        let _env = hold_process_env();
        use crate::agents::tool_tiering::{self, TierPlan};
        use crate::agents::{AgentRunnerConfig, ExtensionConfig, GoosePlatform};

        let agent = crate::agents::Agent::with_config(AgentRunnerConfig::new(
            std::sync::Arc::new(crate::session::SessionManager::instance()),
            crate::config::permission::PermissionManager::instance(),
            None,
            GooseMode::default(),
            true,
            GoosePlatform::GooseDesktop,
        ));
        let chat = agent
            .config
            .session_manager
            .create_session(
                std::env::current_dir().unwrap(),
                "test-text-chat-tiering".to_string(),
                SessionType::User,
                GooseMode::default(),
            )
            .await?;
        // Prompt preparation reads the session's provider (model limits), so
        // give the agent the same mock the other tests here use.
        agent
            .update_provider(
                std::sync::Arc::new(MockProvider {
                    model_config: ModelConfig::new("mock-model").unwrap(),
                }),
                &chat.id,
            )
            .await?;
        // The extensions this test loads itself; every one must load.
        for name in [
            "developer",
            "extensionmanager",
            "projectmanager",
            "orchestrator",
        ] {
            let cfg = ExtensionConfig::Platform {
                name: name.to_string(),
                description: name.to_string(),
                display_name: None,
                bundled: Some(true),
                available_tools: vec![],
            };
            agent.add_extension(cfg, &chat.id).await?;
        }

        let full = agent.list_tools(&chat.id, None).await;
        // Hermetic: the shipped defaults, not this machine's config.
        let tier_cfg = tool_tiering::TierConfig::defaults();
        let (tools, _, parts) = agent
            .prepare_tools_and_prompt_with(&chat.id, chat.working_dir.as_path(), &tier_cfg)
            .await?;
        let slim_bytes = serde_json::to_string(&tools)?.len();
        let full_bytes = serde_json::to_string(&full)?.len();
        println!(
            "text-chat tool list: {} tools, {slim_bytes} bytes (full {} tools, {full_bytes} bytes)",
            tools.len(),
            full.len()
        );

        let plan = TierPlan {
            allowlist: tier_cfg.allowlist.clone(),
            ..Default::default()
        };
        for t in &tools {
            assert!(plan.is_core(t), "{} is not a core tool", t.name);
        }
        // Platform tools are listed under their extension prefix
        // (`extensionmanager__find_tools`), so match on the bare name.
        let bare = |t: &rmcp::model::Tool| -> String {
            t.name.rsplit("__").next().unwrap_or_default().to_string()
        };
        assert!(
            tools.iter().any(|t| bare(t)
                == crate::agents::platform_extensions::ext_manager::FIND_TOOLS_TOOL_NAME),
            "find_tools must be in the core list: {:?}",
            tools.iter().map(|t| t.name.clone()).collect::<Vec<_>>()
        );
        assert!(tools
            .iter()
            .any(|t| bare(t)
                == crate::agents::platform_extensions::ext_manager::ENABLE_TOOLS_TOOL_NAME));
        assert!(tools.len() < full.len(), "tiering removed nothing");
        assert!(
            slim_bytes <= TEXT_CHAT_TOOL_BYTE_BUDGET,
            "default chat tool list is {slim_bytes} bytes, budget {TEXT_CHAT_TOOL_BYTE_BUDGET}"
        );
        assert!(
            parts.render().contains("# Your tool list"),
            "a tiered session must be told its tool list is a core set"
        );
        assert!(tool_tiering::is_active(&chat.id));

        // A hidden (non-chat) session on the same agent keeps the full catalog
        // and is not told its list is partial.
        let hidden = agent
            .config
            .session_manager
            .create_session(
                std::env::current_dir().unwrap(),
                "test-text-chat-not-tiered".to_string(),
                SessionType::Hidden,
                GooseMode::default(),
            )
            .await?;
        // Providers are per session: the hidden session needs the mock too, or
        // prompt preparation fails with "Provider not set" (gate 5, 2026-10-20).
        agent
            .update_provider(
                std::sync::Arc::new(MockProvider {
                    model_config: ModelConfig::new("mock-model").unwrap(),
                }),
                &hidden.id,
            )
            .await?;
        let (hidden_tools, _, hidden_parts) = agent
            .prepare_tools_and_prompt_with(&hidden.id, hidden.working_dir.as_path(), &tier_cfg)
            .await?;
        assert_eq!(
            hidden_tools.len(),
            agent.list_tools(&hidden.id, None).await.len()
        );
        assert!(!tool_tiering::is_active(&hidden.id));
        assert!(
            !hidden_parts.render().contains("# Your tool list"),
            "a session that is not tiered must not be told its tool list is partial"
        );

        // R1: the permission inspector's annotations cover the whole catalog
        // in a tiered session, not the slim list that was sent.
        let sm = AgentRunnerConfig::new(
            std::sync::Arc::new(crate::session::SessionManager::instance()),
            crate::config::permission::PermissionManager::instance(),
            None,
            GooseMode::SmartApprove,
            true,
            GoosePlatform::GooseDesktop,
        );
        let smart = crate::agents::Agent::with_config(sm);
        for name in [
            "developer",
            "extensionmanager",
            "projectmanager",
            "orchestrator",
        ] {
            let cfg = ExtensionConfig::Platform {
                name: name.to_string(),
                description: name.to_string(),
                display_name: None,
                bundled: Some(true),
                available_tools: vec![],
            };
            smart.add_extension(cfg, &chat.id).await?;
        }
        // A fresh agent has no provider for the session either.
        smart
            .update_provider(
                std::sync::Arc::new(MockProvider {
                    model_config: ModelConfig::new("mock-model").unwrap(),
                }),
                &chat.id,
            )
            .await?;
        let (sent, _, _) = smart
            .prepare_tools_and_prompt_with(&chat.id, chat.working_dir.as_path(), &tier_cfg)
            .await?;
        smart.apply_permission_annotations(&chat.id, &sent).await;
        let catalog = smart.list_tools(&chat.id, None).await;
        let deferred_readonly = catalog
            .iter()
            .find(|t| {
                !sent.iter().any(|s| s.name == t.name)
                    && t.annotations.as_ref().and_then(|a| a.read_only_hint) == Some(true)
            })
            .expect("the test catalog has a deferred read-only tool");
        let inspector = smart
            .tool_inspection_manager
            .get_permission_inspector()
            .expect("permission inspector");
        assert!(
            inspector.is_readonly_annotated_tool(&deferred_readonly.name),
            "{} lost its read-only annotation to the tiered list",
            deferred_readonly.name
        );
        Ok(())
    }

    /// Lane R62f (A61 miss 5): a headless agent's prompt never carries the
    /// first-run tour offer; an ordinary one still does while the tour is
    /// not completed.
    #[tokio::test]
    async fn a_headless_session_prompt_never_offers_the_tour() -> anyhow::Result<()> {
        let _env = hold_process_env();
        const TOUR_TEXT: &str = "This user has not been shown around yet.";
        let tour_completed = crate::config::Config::global()
            .get_param::<bool>(crate::agents::self_knowledge::TOUR_COMPLETED_KEY)
            .unwrap_or(false);

        let headless = crate::agents::Agent::new();
        headless.set_headless(true);
        let session = headless
            .config
            .session_manager
            .create_session(
                std::env::current_dir().unwrap(),
                "test-headless-tour".to_string(),
                SessionType::Hidden,
                GooseMode::default(),
            )
            .await?;
        headless
            .update_provider(
                std::sync::Arc::new(MockProvider {
                    model_config: ModelConfig::new("test-model").unwrap(),
                }),
                &session.id,
            )
            .await?;
        let (_, _, parts) = headless
            .prepare_tools_and_prompt(&session.id, session.working_dir.as_path())
            .await?;
        assert!(
            !parts.render().contains(TOUR_TEXT),
            "a headless session must not be offered the tour"
        );

        if !tour_completed
            && !crate::agents::platform_extensions::orchestrator::is_headless_dispatch_policy_installed()
        {
            let interactive = crate::agents::Agent::new();
            let session = interactive
                .config
                .session_manager
                .create_session(
                    std::env::current_dir().unwrap(),
                    "test-interactive-tour".to_string(),
                    SessionType::Hidden,
                    GooseMode::default(),
                )
                .await?;
            interactive
                .update_provider(
                    std::sync::Arc::new(MockProvider {
                        model_config: ModelConfig::new("test-model").unwrap(),
                    }),
                    &session.id,
                )
                .await?;
            let (_, _, parts) = interactive
                .prepare_tools_and_prompt(&session.id, session.working_dir.as_path())
                .await?;
            assert!(
                parts.render().contains(TOUR_TEXT),
                "control: a non-headless session still gets the tour offer"
            );
        }
        Ok(())
    }

    #[test]
    fn cache_hit_rate_is_surfaced_from_the_canonical_cost_reexport() {
        // The per-call cost path (`update_session_metrics`) surfaces the
        // prompt-cache hit rate via `crate::providers::canonical::cache_hit_rate_of`,
        // re-exported from the canonical cost ledger. Exercise that exact surface.
        // 3 of 4 cacheable tokens served from cache reads → 0.75 hit rate.
        let usage = Usage::default().with_cache_tokens(Some(3), Some(1));
        assert_eq!(cache_hit_rate_of(&usage), Some(0.75));
        // A fully warm prefix → 1.0; no cache activity → None (the log is skipped).
        assert_eq!(
            cache_hit_rate_of(&Usage::default().with_cache_tokens(Some(4), Some(0))),
            Some(1.0)
        );
        assert_eq!(cache_hit_rate_of(&Usage::default()), None);
    }

    #[test]
    fn local_cost_tier_recognizes_both_local_provider_engines() {
        assert!(is_local_provider("local"));
        assert!(is_local_provider("ollama"));
        assert!(is_local_provider("remote-ollama"));
        assert!(is_local_provider("qwen38_split"));
        assert!(!is_local_provider("anthropic"));
    }

    #[test]
    fn ollama_cloud_is_billed_as_paid_not_local() {
        assert!(!is_local_provider("ollama_cloud"));
        assert!(!is_local_provider("Ollama_Cloud"));
        assert!(is_local_provider("ollama"));
    }

    #[tokio::test]
    async fn prepare_tools_returns_sorted_tools_including_frontend() -> anyhow::Result<()> {
        let _env = hold_process_env();
        let agent = crate::agents::Agent::new();

        let session = agent
            .config
            .session_manager
            .create_session(
                std::env::current_dir().unwrap(),
                "test-prepare-tools".to_string(),
                SessionType::Hidden,
                GooseMode::default(),
            )
            .await?;

        let model_config = ModelConfig::new("test-model").unwrap();
        let provider = std::sync::Arc::new(MockProvider { model_config });
        agent.update_provider(provider, &session.id).await?;

        // Add unsorted frontend tools
        let frontend_tools = vec![
            Tool::new(
                "frontend__z_tool".to_string(),
                "Z tool".to_string(),
                object!({ "type": "object", "properties": { } }),
            ),
            Tool::new(
                "frontend__a_tool".to_string(),
                "A tool".to_string(),
                object!({ "type": "object", "properties": { } }),
            ),
        ];

        agent
            .add_extension(
                crate::agents::extension::ExtensionConfig::Frontend {
                    name: "frontend".to_string(),
                    description: "desc".to_string(),
                    tools: frontend_tools,
                    instructions: None,
                    bundled: None,
                    available_tools: vec![],
                },
                &session.id,
            )
            .await
            .unwrap();

        let (tools, _toolshim_tools, _system_prompt) = agent
            .prepare_tools_and_prompt(&session.id, session.working_dir.as_path())
            .await?;

        let names: Vec<String> = tools.iter().map(|t| t.name.clone().into_owned()).collect();
        assert!(names.iter().any(|n| n == "frontend__a_tool"));
        assert!(names.iter().any(|n| n == "frontend__z_tool"));

        // Verify the names are sorted ascending
        let mut sorted = names.clone();
        sorted.sort();
        assert_eq!(names, sorted);

        Ok(())
    }

    #[tokio::test]
    async fn test_stream_error_propagation() {
        use futures::StreamExt;

        type StreamItem = Result<(Option<Message>, Option<ProviderUsage>), ProviderError>;
        let stream = futures::stream::iter(vec![
            Ok((Some(Message::assistant().with_text("chunk1")), None)),
            Ok((Some(Message::assistant().with_text("chunk2")), None)),
            Err(ProviderError::RequestFailed(
                "simulated stream error".to_string(),
            )),
        ] as Vec<StreamItem>);

        let mut pinned = Box::pin(stream);
        let mut results = Vec::new();
        let mut error_seen = false;

        while let Some(result) = pinned.next().await {
            match result {
                Ok((message, _usage)) => {
                    if let Some(msg) = message {
                        results.push(msg.as_concat_text());
                    }
                }
                Err(_e) => {
                    error_seen = true;
                    break;
                }
            }
        }

        assert_eq!(results.len(), 2);
        assert_eq!(results[0], "chunk1");
        assert_eq!(results[1], "chunk2");
        assert!(
            error_seen,
            "Error should have been propagated, not silently ignored"
        );
    }

    #[tokio::test]
    async fn categorize_tool_requests_keeps_thinking_when_not_previously_streamed() {
        let _env = hold_process_env();
        let agent = crate::agents::Agent::new();
        let response = Message::assistant()
            .with_thinking("final-only reasoning", "")
            .with_tool_request(
                "tool-1",
                Ok(rmcp::model::CallToolRequestParams::new("test_tool")),
            );

        let (_frontend_requests, other_requests, filtered_message) =
            agent.categorize_tool_requests(&response, &[], false).await;

        assert_eq!(other_requests.len(), 1);
        assert_eq!(filtered_message.content.len(), 2);
        assert!(matches!(
            filtered_message.content[0],
            MessageContent::Thinking(_)
        ));
        assert!(matches!(
            filtered_message.content[1],
            MessageContent::ToolRequest(_)
        ));
    }

    #[tokio::test]
    async fn categorize_tool_requests_drops_replayed_thinking_after_streaming() {
        let _env = hold_process_env();
        let agent = crate::agents::Agent::new();
        let response = Message::assistant()
            .with_thinking("replayed reasoning", "")
            .with_tool_request(
                "tool-1",
                Ok(rmcp::model::CallToolRequestParams::new("test_tool")),
            );

        let (_frontend_requests, other_requests, filtered_message) =
            agent.categorize_tool_requests(&response, &[], true).await;

        assert_eq!(other_requests.len(), 1);
        assert_eq!(filtered_message.content.len(), 1);
        assert!(matches!(
            filtered_message.content[0],
            MessageContent::ToolRequest(_)
        ));
    }

    #[tokio::test]
    async fn categorize_tool_requests_skips_externally_dispatched_and_preserves_marker() {
        let _env = hold_process_env();
        // External requests must (1) survive coercion with goose.external_dispatch
        // intact, (2) be excluded from both dispatch buckets, (3) stay in
        // filtered_message.
        use crate::conversation::message::TOOL_META_EXTERNAL_DISPATCH_KEY;

        let agent = crate::agents::Agent::new();

        let registry_tool = Tool::new("test_tool", "a test tool", object!({ "type": "object" }))
            .with_meta(rmcp::model::Meta(
                serde_json::json!({ "ui": { "visibility": ["model"] } })
                    .as_object()
                    .unwrap()
                    .clone(),
            ));

        let response = Message::assistant().with_tool_request_with_metadata(
            "tool-1",
            Ok(rmcp::model::CallToolRequestParams::new("test_tool")),
            None,
            Some(serde_json::json!({ TOOL_META_EXTERNAL_DISPATCH_KEY: true })),
        );

        let (frontend_requests, other_requests, filtered_message) = agent
            .categorize_tool_requests(&response, &[registry_tool], false)
            .await;

        assert!(
            frontend_requests.is_empty(),
            "external request leaked into frontend_requests: {frontend_requests:?}"
        );
        assert!(
            other_requests.is_empty(),
            "external request leaked into other_requests: {other_requests:?}"
        );
        assert_eq!(filtered_message.content.len(), 1);
        let tool_req = match &filtered_message.content[0] {
            MessageContent::ToolRequest(req) => req,
            other => panic!("expected ToolRequest, got {other:?}"),
        };
        assert!(
            tool_req.is_externally_dispatched(),
            "goose.external_dispatch marker was clobbered by coercion; merged tool_meta = {:?}",
            tool_req.tool_meta
        );
        let merged = tool_req
            .tool_meta
            .as_ref()
            .and_then(|v| v.as_object())
            .expect("tool_meta should be an object after merge");
        assert!(
            merged.contains_key("ui"),
            "registry tool meta keys were dropped; merged tool_meta = {merged:?}"
        );
    }

    fn make_tool_with_meta(meta_json: Option<serde_json::Value>) -> Tool {
        let mut tool = Tool::new("test_tool", "a test tool", object!({ "type": "object" }));
        if let Some(v) = meta_json {
            let obj = v.as_object().unwrap().clone();
            tool = tool.with_meta(rmcp::model::Meta(obj));
        }
        tool
    }

    #[test]
    fn test_tool_visible_when_no_meta() {
        let tool = make_tool_with_meta(None);
        assert!(is_tool_visible_to_model(&tool));
    }

    #[test]
    fn test_tool_visible_when_meta_has_no_ui() {
        let tool = make_tool_with_meta(Some(serde_json::json!({"other": "stuff"})));
        assert!(is_tool_visible_to_model(&tool));
    }

    #[test]
    fn test_tool_visible_when_ui_has_no_visibility() {
        let tool = make_tool_with_meta(Some(
            serde_json::json!({"ui": {"resourceUri": "ui://foo/bar"}}),
        ));
        assert!(is_tool_visible_to_model(&tool));
    }

    #[test]
    fn test_tool_visible_when_visibility_includes_model() {
        let tool = make_tool_with_meta(Some(
            serde_json::json!({"ui": {"visibility": ["model", "app"]}}),
        ));
        assert!(is_tool_visible_to_model(&tool));
    }

    #[test]
    fn test_tool_visible_when_visibility_is_model_only() {
        let tool = make_tool_with_meta(Some(serde_json::json!({"ui": {"visibility": ["model"]}})));
        assert!(is_tool_visible_to_model(&tool));
    }

    #[test]
    fn test_tool_hidden_when_visibility_is_app_only() {
        let tool = make_tool_with_meta(Some(serde_json::json!({"ui": {"visibility": ["app"]}})));
        assert!(!is_tool_visible_to_model(&tool));
    }

    #[test]
    fn test_tool_hidden_when_visibility_is_empty() {
        let tool = make_tool_with_meta(Some(serde_json::json!({"ui": {"visibility": []}})));
        assert!(!is_tool_visible_to_model(&tool));
    }

    #[test]
    fn test_tool_visible_when_visibility_is_not_array() {
        let tool = make_tool_with_meta(Some(serde_json::json!({"ui": {"visibility": "model"}})));
        assert!(is_tool_visible_to_model(&tool));
    }

    #[test]
    fn test_app_visible_when_no_meta() {
        let tool = make_tool_with_meta(None);
        assert!(is_tool_visible_to_app(&tool));
    }

    #[test]
    fn test_app_visible_when_visibility_includes_app() {
        let tool = make_tool_with_meta(Some(
            serde_json::json!({"ui": {"visibility": ["model", "app"]}}),
        ));
        assert!(is_tool_visible_to_app(&tool));
    }

    #[test]
    fn test_app_visible_when_visibility_is_app_only() {
        let tool = make_tool_with_meta(Some(serde_json::json!({"ui": {"visibility": ["app"]}})));
        assert!(is_tool_visible_to_app(&tool));
    }

    #[test]
    fn test_app_hidden_when_visibility_is_model_only() {
        let tool = make_tool_with_meta(Some(serde_json::json!({"ui": {"visibility": ["model"]}})));
        assert!(!is_tool_visible_to_app(&tool));
    }

    #[test]
    fn test_app_hidden_when_visibility_is_empty() {
        let tool = make_tool_with_meta(Some(serde_json::json!({"ui": {"visibility": []}})));
        assert!(!is_tool_visible_to_app(&tool));
    }

    // --- counted_prompt_tokens: sizing a paid hold to the prompt actually sent.
    // The user-visible failure these guard: the harness's first call (~30k
    // tokens, 7% of a 400k window, $0.12 spent) was refused with "requested
    // bound $1.56, ceiling $1.00" because the hold priced the whole window.

    fn counted_prompt_fixture_tool() -> Tool {
        Tool::new(
            "developer__text_editor".to_string(),
            "Edit a file on disk.".to_string(),
            object!({
                "type": "object",
                "required": ["path", "command"],
                "properties": {
                    "path": { "type": "string", "description": "Absolute path." },
                    "command": {
                        "type": "string",
                        "enum": ["view", "write", "str_replace"],
                        "description": "What to do."
                    },
                    "edits": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "old": { "type": "string" },
                                "new": { "type": "string" }
                            }
                        }
                    }
                }
            }),
        )
    }

    /// The count never falls below the repo's own chat-token estimator for
    /// the same request: it counts whole JSON (message envelopes, nested tool
    /// schema properties) where the estimator walks only part of it. This does
    /// not prove the count bounds a provider's own tokenizer — that is what
    /// `prompt_token_margin` is for — only that nothing sent is left out.
    #[tokio::test]
    async fn counted_prompt_never_undercounts_the_chat_token_estimator() {
        let _env = hold_process_env();
        let system = "You are a careful coding agent. Follow the repository rules.";
        let messages = vec![
            Message::user().with_text("Fix the failing test in src/lib.rs and explain the cause."),
            Message::assistant().with_text("Reading the file first."),
        ];
        let tools = vec![counted_prompt_fixture_tool()];

        let counted = counted_prompt_tokens(&[system], &messages, &tools)
            .await
            .expect("a text-only request must be countable");
        let estimator = crate::token_counter::create_token_counter()
            .await
            .unwrap()
            .count_chat_tokens(system, &messages, &tools);
        assert!(
            counted >= estimator,
            "counted {counted} must cover the estimator's {estimator}"
        );

        // Dropping the tools or a system part can only lower the count.
        let without_tools = counted_prompt_tokens(&[system], &messages, &[])
            .await
            .unwrap();
        assert!(without_tools < counted);
        let two_parts = counted_prompt_tokens(&[system, "volatile suffix"], &messages, &tools)
            .await
            .unwrap();
        assert!(two_parts > counted);
    }

    /// End to end through the real tokenizer and the real bound: a ~30k-token
    /// prompt to a 400k-context model reserves input for about that prompt
    /// plus the margin, not the whole window — which is itself now
    /// 367,232 tokens rather than the 272,000 that produced the reported
    /// $1.56 hold, because the reservation caps this reasoning model's raw
    /// 128,000-token `max_tokens` down to 32,768 on the output side
    /// (`REASONING_RESERVED_OUTPUT_TOKENS`), freeing the difference for input
    /// capacity (`context - output`).
    #[tokio::test]
    async fn a_thirty_thousand_token_prompt_is_not_reserved_as_the_whole_window() {
        let _env = hold_process_env();
        let body = "word ".repeat(30_000);
        let messages = vec![Message::user().with_text(body)];
        let counted = counted_prompt_tokens(&["system"], &messages, &[])
            .await
            .unwrap();
        assert!(
            (30_000..32_000).contains(&counted),
            "expected about 30k tokens, counted {counted}"
        );

        let cfg = ModelConfig {
            context_limit: Some(400_000),
            max_tokens: Some(128_000),
            model_name: "gpt-5.4-mini".to_string(),
            ..ModelConfig::default()
        };
        let sized = crate::cost_router::reservation::plan_reservation_bound_for_prompt(
            "openai",
            "gpt-5.4-mini",
            CostTier::PaidApi,
            &cfg,
            2,
            Some(counted),
        )
        .unwrap()
        .unwrap();
        let window = crate::cost_router::reservation::plan_reservation_bound_for_prompt(
            "openai",
            "gpt-5.4-mini",
            CostTier::PaidApi,
            &cfg,
            2,
            None,
        )
        .unwrap()
        .unwrap();
        // gpt-5.4-mini is a reasoning model, so its cap is the reasoning one
        // (`output_reservation_cap`), not the plain 4,096.
        assert_eq!(
            window.input_tokens,
            400_000 - crate::cost_router::reservation::output_reservation_cap(&cfg)
        );
        assert!(sized.input_tokens >= counted);
        assert!(
            sized.input_tokens < 60_000,
            "reserved {}",
            sized.input_tokens
        );
        assert!(sized.amount_usd < window.amount_usd);
    }

    /// The user-reported refusal replayed against the real ledger gate: "task
    /// budget gate required before provider call (spent $0.12, authorization
    /// holds $0.00, requested bound $1.56, ceiling $1.00)", under the
    /// first-cut task ceilings ($0.50/$1/$2) that produced it.
    ///
    /// The old path (whole window, two attempts, output priced at this
    /// model's raw 128,000-token `max_tokens`) reproduces that exact gate —
    /// reconstructed here as a literal historical bound, because the CURRENT
    /// `plan_reservation_bound_for_prompt` no longer produces that shape at
    /// all: `RESERVED_OUTPUT_TOKENS` caps the output side at 4,096 regardless
    /// of whether the prompt was counted, so even an uncounted call is no
    /// longer $1.56 today (see `cost_router::reservation::RESERVED_OUTPUT_TOKENS`
    /// for why). The shipped path (the prompt counted by the tokenizer the
    /// streamed turn uses, the default reserved-attempt count resolved from
    /// the same retry envelope, the shipped ceilings, and the enforced output
    /// cap) is granted, and so is one retry's extension; the hold stays well
    /// under the shipped task gate.
    ///
    /// What this does not prove: it plans and reserves exactly as
    /// `reserve_provider_invocation_for_model` does, but passes the ceilings
    /// explicitly because that function reads them from the process config.
    /// It does not run a streamed turn.
    #[tokio::test]
    async fn the_reported_first_call_is_granted_under_the_ceiling_that_refused_it() {
        // Isolate from the process-wide shared-governor env that locked
        // sibling tests set; an unlocked reader would otherwise reserve against
        // (and latch) their governor run.
        let _env = env_lock::lock_env([
            (crate::cost_router::spend_governor::DB_ENV, None::<&str>),
            (crate::cost_router::spend_governor::SCOPE_ENV, None),
            (crate::cost_router::spend_governor::RUN_ID_ENV, None),
            (crate::cost_router::spend_governor::RUN_CEILING_ENV, None),
            (
                crate::cost_router::spend_governor::AGGREGATE_CEILING_ENV,
                None,
            ),
            (
                crate::cost_router::spend_governor::PROVIDER_CEILINGS_ENV,
                None,
            ),
        ]);
        let directory = TempDir::new().unwrap();
        let manager = SessionManager::new(directory.path().to_path_buf());
        let session = manager
            .create_session(
                directory.path().to_path_buf(),
                "reported-gate".to_string(),
                SessionType::Hidden,
                GooseMode::Auto,
            )
            .await
            .unwrap();
        let task = manager.begin_budget_task(&session.id).await.unwrap();
        let pool = manager.storage().pool().await.unwrap();
        sqlx::query(
            "INSERT INTO cost_ledger (call_id, ts, session_id, task_id, cost_usd)
             VALUES ('earlier-call', ?, ?, ?, 0.12)",
        )
        .bind(chrono::Utc::now().to_rfc3339())
        .bind(&session.id)
        .bind(&task)
        .execute(pool)
        .await
        .unwrap();
        let first_cut = crate::cost_router::budget::BudgetConfig {
            task: crate::cost_router::budget::BudgetCeilings {
                soft: 0.5,
                gate: 1.0,
                hard: 2.0,
            },
            session: crate::cost_router::budget::BudgetCeilings {
                soft: 2.0,
                gate: 5.0,
                hard: 10.0,
            },
        };
        let lease = "2099-01-01T00:00:00Z";
        let cfg = ModelConfig {
            context_limit: Some(400_000),
            max_tokens: Some(128_000),
            model_name: "gpt-5.4-mini".to_string(),
            ..ModelConfig::default()
        };
        let plan = |attempts, counted| {
            crate::cost_router::reservation::plan_reservation_bound_for_prompt(
                "openai",
                "gpt-5.4-mini",
                CostTier::PaidApi,
                &cfg,
                attempts,
                counted,
            )
            .unwrap()
            .unwrap()
        };

        // Before: the whole window, two attempts, output priced at this
        // model's raw max_tokens — a literal reconstruction of the reported
        // shape, since today's `plan(2, None)` no longer produces it (see
        // this test's own doc comment).
        let old_bound = crate::cost_router::reservation::ReservationBound {
            amount_usd: 1.56,
            input_tokens: 272_000,
            output_tokens: 128_000,
            max_physical_attempts: 2,
            pricing_provenance: crate::cost_router::reservation::PricingProvenance::CanonicalExact,
        };
        let old = manager
            .reserve_bounded_provider_invocation(
                "reported-old",
                &session.id,
                Some(&task),
                old_bound,
                lease,
                &first_cut,
            )
            .await
            .unwrap();
        match old {
            crate::session::CostReservationOutcome::NeedsGate {
                spent_usd,
                held_usd,
                requested_usd,
                ceiling_usd,
                ..
            } => {
                assert!((spent_usd - 0.12).abs() < 1e-9);
                assert_eq!(held_usd, 0.0);
                assert!((requested_usd - 1.56).abs() < 1e-9, "{requested_usd}");
                assert_eq!(ceiling_usd, 1.0);
            }
            other => panic!("expected the reported gate, got {other:?}"),
        }

        // After: the counted prompt and the shipped attempt count.
        let messages = vec![Message::user().with_text("word ".repeat(30_000))];
        let counted = counted_prompt_tokens(&["system"], &messages, &[]).await;
        assert!(counted.is_some());
        let envelope = crate::providers::RetryConfig::default().max_physical_attempts();
        let attempts = crate::cost_router::reserved_physical_attempts_with(envelope, |_| None);
        let bound = plan(attempts, counted);
        let shipped = crate::cost_router::budget::BudgetConfig::default();
        assert!(
            bound.amount_usd + 0.12 < shipped.task.gate,
            "hold ${:.4}",
            bound.amount_usd
        );
        let granted = manager
            .reserve_bounded_provider_invocation(
                "reported-new",
                &session.id,
                Some(&task),
                bound,
                lease,
                &shipped,
            )
            .await
            .unwrap();
        assert!(
            matches!(
                granted,
                crate::session::CostReservationOutcome::Granted { .. }
            ),
            "the reported first call must go out: {granted:?}"
        );

        // A third attempt's worth still fits under the shipped $3 gate with
        // $0.12 spent, so a retry is not gated either.
        let retry = manager.extend_reservation("reported-new", 1).await.unwrap();
        assert!(
            matches!(
                retry,
                crate::session::CostReservationOutcome::Granted { .. }
            ),
            "{retry:?}"
        );
    }

    /// An image's billed tokens depend on its pixel dimensions, not on any
    /// text a tokenizer sees, so a request carrying one is not counted and the
    /// caller falls back to the full-window hold.
    #[tokio::test]
    async fn a_request_with_an_image_is_not_counted() {
        let messages = vec![Message::user()
            .with_text("what is in this screenshot?")
            .with_image("aGk=", "image/png")];
        assert_eq!(
            counted_prompt_tokens(&["system"], &messages, &[]).await,
            None
        );
    }

    /// The same holds for an image returned inside a tool result, which is
    /// where screenshots usually enter a coding session; a text-only tool
    /// result is still counted.
    #[tokio::test]
    async fn a_tool_result_image_is_not_counted_but_tool_text_is() {
        use rmcp::model::{CallToolResult, Content};
        let with_image = vec![Message::user().with_tool_response(
            "call_1",
            Ok(CallToolResult::success(vec![
                Content::text("captured"),
                Content::image("aGk=", "image/png"),
            ])),
        )];
        assert_eq!(
            counted_prompt_tokens(&["system"], &with_image, &[]).await,
            None
        );

        let text_only = vec![Message::user().with_tool_response(
            "call_1",
            Ok(CallToolResult::success(vec![Content::text(
                "42 tests passed",
            )])),
        )];
        assert!(counted_prompt_tokens(&["system"], &text_only, &[])
            .await
            .is_some());
    }

    fn local_pinned_fixture() -> LocalFastFallbackProvider {
        let fixture = LocalFastFallbackProvider::new();
        // The fixture fails its very first call; the pinned fixture is the one
        // that must succeed on its first, so burn the failing slot.
        fixture.calls.fetch_add(1, Ordering::SeqCst);
        fixture
    }

    /// Pin unset: context maintenance runs on the worker provider's FAST model,
    /// exactly as before the pin existed.
    #[tokio::test]
    async fn compaction_unset_pin_uses_the_worker_providers_fast_model() {
        let _env = hold_process_env();
        let worker = LocalFastFallbackProvider::new();
        let worker_models = Arc::clone(&worker.selected_models);
        let (_directory, manager, session, _completion) =
            fast_accounting_fixture(Arc::new(LocalFastFallbackProvider::new()), false).await;

        let completion = select_compaction_completion(
            Arc::clone(&manager),
            &session,
            Arc::new(worker),
            true,
            Ok(None),
        );
        completion
            .complete_fast("summarize", &[Message::user().with_text("hello")], &[])
            .await
            .unwrap();

        assert_eq!(
            worker_models.lock().unwrap().first().map(String::as_str),
            Some("fast-local-model")
        );
    }

    /// Pin set: the call goes to the pinned provider at exactly its configured
    /// model, the worker provider is never touched, and the ledger row keeps
    /// `context_maintenance`.
    #[tokio::test]
    async fn compaction_pin_routes_to_the_pinned_provider_and_model() {
        let _env = hold_process_env();
        let worker = LocalFastFallbackProvider::new();
        let worker_calls = Arc::clone(&worker.calls);
        let pinned = local_pinned_fixture();
        let pinned_models = Arc::clone(&pinned.selected_models);
        let (_directory, manager, session, _completion) =
            fast_accounting_fixture(Arc::new(LocalFastFallbackProvider::new()), false).await;

        let completion = select_compaction_completion(
            Arc::clone(&manager),
            &session,
            Arc::new(worker),
            true,
            Ok(Some(Arc::new(pinned))),
        );
        completion
            .complete_fast("summarize", &[Message::user().with_text("hello")], &[])
            .await
            .unwrap();

        assert_eq!(worker_calls.load(Ordering::SeqCst), 0);
        assert_eq!(
            pinned_models.lock().unwrap().as_slice(),
            ["full-local-model"]
        );
        let pool = manager.storage().pool().await.unwrap();
        let purpose: Option<String> = sqlx::query_scalar(
            "SELECT call_purpose FROM cost_ledger WHERE session_id = ? AND model = 'full-local-model'",
        )
        .bind(&session.id)
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(purpose.as_deref(), Some("context_maintenance"));
    }

    /// An invalid pin fails closed: the call errors and NOTHING is dispatched
    /// to the worker provider.
    #[tokio::test]
    async fn compaction_invalid_pin_fails_closed_without_dispatch() {
        let _env = hold_process_env();
        let worker = LocalFastFallbackProvider::new();
        let worker_calls = Arc::clone(&worker.calls);
        let (_directory, manager, session, _completion) =
            fast_accounting_fixture(Arc::new(LocalFastFallbackProvider::new()), false).await;

        let completion = select_compaction_completion(
            Arc::clone(&manager),
            &session,
            Arc::new(worker),
            true,
            Err("provider nope is not configured".to_string()),
        );
        let result = completion
            .complete_fast("summarize", &[Message::user().with_text("hello")], &[])
            .await;

        assert!(result.is_err());
        assert_eq!(worker_calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn pinned_compaction_provider_unset_is_none_and_bad_pins_error() {
        let _env = hold_process_env();
        use crate::cost_router::role_map::RoleModel;
        assert!(matches!(
            pinned_compaction_provider(Ok(None)).await,
            Ok(None)
        ));
        assert!(pinned_compaction_provider(Err("half set".to_string()))
            .await
            .is_err());
        // Unknown provider: construction fails, no fallback.
        assert!(pinned_compaction_provider(Ok(Some(RoleModel {
            provider: "no-such-provider-for-compaction".to_string(),
            model: "some-model".to_string(),
        })))
        .await
        .is_err());
    }

    /// `prewarm_one` must use the one-token hold, one attempt and the three
    /// second budget, and must check for a cancel before it dispatches.
    #[test]
    #[allow(clippy::string_slice)]
    fn prewarm_one_uses_the_hold_the_attempt_count_and_the_cancel_check() {
        let squash = |text: &str| text.split_whitespace().collect::<String>();
        let source = squash(include_str!("reply_parts.rs"));
        let from = source.find("asyncfnprewarm_one(").unwrap();
        let body =
            &source[from..from + source[from..].find("asyncfncomplete_fast_inner(").unwrap()];
        assert!(body.contains("prewarm_hold_config(&model_config)"));
        assert!(body.contains("PREWARM_ATTEMPTS"));
        assert!(body.contains("PREWARM_REQUEST_BUDGET"));
        let cancel = body.find("cancel.is_cancelled()").unwrap();
        let dispatch = body.find("mark_provider_dispatch_possible(").unwrap();
        assert!(
            cancel < dispatch,
            "a cancel must be checked before anything is sent"
        );
        assert!(body.contains("release_not_sent()"));
    }
}
