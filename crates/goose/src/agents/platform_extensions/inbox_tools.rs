//! Decision Inbox platform extension — the Inbox, reachable from chat.
//!
//! Two tools:
//!   - `list_pending_decisions` — read the open Decision Inbox so the agent
//!     can surface what is waiting, grouped into sensible bundles ("five
//!     stale goal-card reviews"), without the user navigating away.
//!   - `answer_decisions` — apply the user's stated approve/reject to one or
//!     more decisions. This acts for the USER, so it must only ever be called
//!     to carry out an instruction the user just gave in the conversation —
//!     never on the agent's own initiative. The tool-approval trust layer
//!     provides the real click for supervised modes.
//!
//! Effects: each answer's durable effect runs at once through
//! `decisions_effects::apply_answered_effect_now` — the same function the
//! inbox's HTTP answer route calls — so a verdict the user states in chat has
//! exactly the effect of the same tap in the Inbox (a paused goal's reject
//! cancels it, once `end_goals` says the user means that; a timed-out goal's
//! approve restarts its clock). Kinds that need a live delivery channel (tool
//! approvals, session gates) are refused here and stay Inbox-only.

use crate::agents::extension::PlatformExtensionContext;
use crate::agents::mcp_client::{Error, McpClientTrait};
use crate::agents::tool_execution::ToolCallContext;
use crate::decisions;
use crate::decisions_effects::AnsweredEffect;
use crate::session::SessionType;
use anyhow::Result;
use async_trait::async_trait;
use indoc::indoc;
use rmcp::model::{
    CallToolResult, Content, Implementation, InitializeResult, JsonObject, ListToolsResult,
    ServerCapabilities, Tool,
};
use schemars::{schema_for, JsonSchema};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

pub static EXTENSION_NAME: &str = "inbox";

/// Audit principal recorded when an answer arrives through chat, so the
/// append-only audit can distinguish a chat-relayed answer from the Inbox UI —
/// and so the effect path can tell the user's relayed verdict from a policy's
/// (`decisions_effects::is_users_verdict`). One constant, shared with it.
const CHAT_PRINCIPAL: &str = crate::decisions_effects::CHAT_RELAY_PRINCIPAL;

/// The highest tier answerable from chat. Tier 2 is the human-only tier —
/// irreversible or high-blast-radius actions (goal deletion, merge/push to
/// main, secrets access, spend, policy edits). Those are gated in code on
/// `acted_by == ACTOR_JESSE`, and a tool call is the model's word, not the
/// user's hand: relaying one as the user would let model output satisfy the exact
/// checkpoint that exists to require a human. Chat answers act as Henry and
/// stop here.
const MAX_TIER_FROM_CHAT: i64 = 1;

/// The name of the write tool, so the capability filter and the dispatch
/// refusal cannot drift apart.
const ANSWER_TOOL: &str = "answer_decisions";

/// Whether a session holds the decision-answering capability (D30).
///
/// The tier ceiling above answers "which decisions may an actor settle"; this
/// answers the question nothing used to ask — "may this CALLER act as that
/// actor at all". Answering a decision is the user's verdict relayed by the
/// model; a session with no human reading the turn has no verdict to relay, so
/// the tool is not a tool it may be told not to call — it is a capability it
/// does not hold. Absent from `list_tools`, refused at dispatch.
///
/// Precedent for the enforcement point: `summon.rs` filters `delegate` out of
/// a `SessionType::SubAgent` session's tool list AND refuses it in the handler.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnswerCapability {
    /// A human is watching this surface and can state the verdict being relayed.
    Granted,
    /// Structurally withheld from this session type — nobody is watching.
    Withheld(SessionType),
    /// The session could not be resolved, so nothing vouches for a human being
    /// present. Fail-safe defaults: no evidence of a human ⇒ no authority.
    WithheldUnknownSession,
}

impl AnswerCapability {
    pub fn for_session_type(session_type: SessionType) -> Self {
        if session_type.is_interactive() {
            Self::Granted
        } else {
            Self::Withheld(session_type)
        }
    }

    pub fn is_granted(&self) -> bool {
        matches!(self, Self::Granted)
    }

    /// The refusal text handed back to the model. Names the reason, so the
    /// model reports the boundary instead of retrying against it.
    pub fn refusal(&self) -> Option<String> {
        match self {
            Self::Granted => None,
            Self::Withheld(session_type) => Some(format!(
                "answer_decisions is not available to a '{session_type}' session. Answering a \
                 decision relays a verdict the user just gave out loud, and no user is watching \
                 this session — a goal worker, a delegated subagent and a scheduled run all \
                 answer to nobody. Leave the decision open: it is waiting for the user in the \
                 Decision Inbox, and approving your own work would defeat the review that \
                 decision exists to be."
            )),
            Self::WithheldUnknownSession => Some(
                "answer_decisions is unavailable: this session could not be identified, so \
                 nothing establishes that a user is present to give the verdict. The decision \
                 stays open in the Decision Inbox."
                    .to_string(),
            ),
        }
    }
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct AnswerDecisionsParams {
    /// The decision ids to answer, exactly as returned by
    /// `list_pending_decisions`. Bundle related decisions the user approved
    /// together into ONE call.
    decision_ids: Vec<String>,
    /// "approve" or "reject" — the user's stated verdict, applied to every id.
    answer: String,
    /// Optional note recorded on each decision (e.g. the user's reason).
    note: Option<String>,
    /// Those of the `decision_ids` whose goal the user has said shall be
    /// cancelled, or whose security fix they have said shall be declined for
    /// good; a general no ("no to all of them") is not that. A reject that
    /// would do either is refused unless its id is listed here too.
    end_goals: Option<Vec<String>>,
}

/// Optional arguments of `list_pending_decisions`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
struct ListDecisionsParams {
    /// Exact decision id: return only that decision.
    id: Option<String>,
    /// Only decisions on this goal id.
    goal_id: Option<String>,
    /// Only decisions in this project id.
    project: Option<String>,
    /// Most decisions to show (default 10, max 50).
    limit: Option<usize>,
    /// Continue after this exact decision id from the previous page, keeping
    /// the same filters. If it is no longer open, restart the inventory.
    after_id: Option<String>,
}

const LIST_DEFAULT_LIMIT: usize = 10;
const LIST_MAX_LIMIT: usize = 50;

pub struct InboxClient {
    info: InitializeResult,
    context: PlatformExtensionContext,
}

impl InboxClient {
    pub fn new(context: PlatformExtensionContext) -> Result<Self> {
        let info = InitializeResult::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(
                Implementation::new(EXTENSION_NAME.to_string(), "1.0.0".to_string())
                    .with_title("Decision Inbox"),
            )
            .with_instructions(
                indoc! {r#"
                The user's Decision Inbox, from chat.

                `list_pending_decisions` any time the user asks what needs them, or
                when surfacing approvals would save them a trip to the Inbox. GROUP
                related items into bundles ("5 approve_review decisions on goal
                cards we already finished") and offer them as one decision.
                For a request covering the whole inbox, follow every page with
                `after_id` before answering; the first page is not the full inventory.
                Finish inventory before applying answers, since answers remove rows.

                `answer_decisions` ONLY to carry out a verdict the user just gave in
                this conversation. Never answer on your own judgment, never infer
                approval from silence, and read back what you are about to apply
                ("approving these 5: …") before calling. Each listed decision says
                what approve and reject do; read that back too. Rejecting the
                unblock a goal is paused on CANCELS that goal for good — it is not
                "leave it parked". It is refused unless its id is in `end_goals`
                too, and that is only for a goal the user has said shall be
                cancelled. A general no is not that: ask them about that goal first.
                If the user has already explicitly given a verdict covering the
                listed items, apply that supported verdict without asking for the
                same permission again. Report each refused or stale item separately;
                never claim the whole inbox is cleared from a partial result.

                Prefer settling decisions HERE. Do not send the user to the Decision
                Inbox when they can say yes/no in this conversation or tap Approve
                on the card in chat. Kinds that need a live channel (tool approvals,
                session gates) cannot be answered by this tool — those show Approve
                buttons in chat and on the voice orb; tell the user to tap or say
                yes there, not to leave the conversation.
            "#}
                .to_string(),
            );
        Ok(Self { info, context })
    }

    async fn handle_list(&self, arguments: Option<JsonObject>) -> Result<Vec<Content>, String> {
        let params: ListDecisionsParams = match arguments {
            Some(args) => serde_json::from_value(serde_json::Value::Object(args))
                .map_err(|e| format!("list_pending_decisions arguments were not valid: {e}"))?,
            None => ListDecisionsParams::default(),
        };
        let pool = self
            .context
            .session_manager
            .pool_clone()
            .await
            .map_err(|e| e.to_string())?;
        let items = decisions::list_open_decisions(&pool).await?;
        Ok(vec![Content::text(render_open_decisions(&items, &params))])
    }

    /// Resolve the answering session's capability. Fails CLOSED: an
    /// unresolvable session is treated as having no human behind it.
    async fn answer_capability(&self, session_id: &str) -> AnswerCapability {
        match self
            .context
            .session_manager
            .get_session(session_id, false)
            .await
        {
            Ok(session) => AnswerCapability::for_session_type(session.session_type),
            Err(e) => {
                tracing::warn!(
                    session_id,
                    error = %e,
                    "could not resolve session type for the decision-answering capability; \
                     withholding answer_decisions"
                );
                AnswerCapability::WithheldUnknownSession
            }
        }
    }

    async fn handle_answer(
        &self,
        session_id: &str,
        arguments: Option<JsonObject>,
    ) -> Result<Vec<Content>, String> {
        // Capability gate FIRST — before parsing, before touching the pool.
        // A session that does not hold the capability never reaches a write.
        if let Some(refusal) = self.answer_capability(session_id).await.refusal() {
            tracing::warn!(
                session_id,
                "refused answer_decisions: session type does not hold the capability"
            );
            return Err(refusal);
        }

        let args = arguments.ok_or("Missing arguments")?;
        let params: AnswerDecisionsParams = serde_json::from_value(serde_json::Value::Object(args))
            .map_err(|e| format!("Invalid parameters: {e}"))?;
        if params.decision_ids.is_empty() {
            return Err("decision_ids is empty — list first, then answer.".to_string());
        }
        if params.answer != "approve" && params.answer != "reject" {
            return Err(format!(
                "answer must be \"approve\" or \"reject\", got \"{}\". Choice/input/edit \
                 decisions are answered from the Inbox.",
                params.answer
            ));
        }

        let pool = self
            .context
            .session_manager
            .pool_clone()
            .await
            .map_err(|e| e.to_string())?;

        let mut applied = Vec::new();
        let mut refused = Vec::new();
        let end_goals = params.end_goals.unwrap_or_default();
        for id in &end_goals {
            if !params.decision_ids.contains(id) {
                refused.push(format!(
                    "{id}: is in `end_goals` but not in `decision_ids`, so nothing was done with it"
                ));
            }
        }
        for id in &params.decision_ids {
            // Live-channel kinds are refused BEFORE answering: their effect
            // cannot ride the outbox, so answering here would strand them.
            let pending = match decisions::get_decision(&pool, id).await? {
                Some(d) => d,
                None => {
                    refused.push(format!("{id}: not found"));
                    continue;
                }
            };
            let (kind, tier) = (pending.kind.as_str(), pending.tier);
            // Refuse the human-only tier explicitly, so the reason is legible
            // rather than surfacing as an opaque Forbidden from the tier gate.
            if tier > MAX_TIER_FROM_CHAT {
                let instruction = if params.answer == "reject" {
                    "open Decisions to review what declining will do and confirm it there"
                } else {
                    "tap Approve in this chat or say yes on voice"
                };
                refused.push(format!(
                    "{id}: tier {tier} needs your own hand — {instruction}"
                ));
                continue;
            }
            if decisions::effect_outbox_claim_key(id, kind).is_none() {
                refused.push(format!(
                    "{id}: kind '{kind}' needs a live channel — tap Approve in this chat or say yes on voice"
                ));
                continue;
            }
            // A general no must not cancel a goal or decline a security fix for
            // good.
            let ends_goal = params.answer == "reject"
                && pending.status == "open"
                && crate::decisions_effects::reject_ends_goal(&pool, &pending).await?;
            if ends_goal && !end_goals.contains(id) {
                let subject = decisions::decision_subject(&pool, &pending).await;
                refused.push(if kind == "approve_review" {
                    format!(
                        "{id}: {subject} — this is a security fix, and a reject does not send it \
                         back. It would decline the fix for good, so nothing was changed. Ask \
                         the user whether this fix shall be declined and never offered again. \
                         Only if they say so, call again with this id in both `decision_ids` \
                         and `end_goals`."
                    )
                } else {
                    format!(
                        "{id}: {subject} — this goal is stuck, not finished. A reject would \
                         cancel it for good, so nothing was changed. Ask the user whether this \
                         goal shall be cancelled. Only if they say so, call again with this id \
                         in both `decision_ids` and `end_goals`."
                    )
                });
                continue;
            }
            // Landing rule: an approval the effect would refuse (a native
            // goal, or any goal in the execution journal approved from chat)
            // is refused here, before answering, so the decision stays open.
            if let Some(why) = crate::decisions_effects::approval_refused_before_answering(
                &pool,
                kind,
                pending.goal_id.as_deref(),
                &params.answer,
                true,
            )
            .await?
            {
                refused.push(format!("{id}: {why}"));
                continue;
            }
            let answer = decisions::DecisionAnswer {
                answer: params.answer.clone(),
                note: params.note.clone(),
                choice_id: ends_goal.then(|| decisions::END_GOAL_CONSENT.to_string()),
                input_text: None,
            };
            let (d, proof) = match decisions::answer_decision_as_session(
                &pool,
                id,
                &answer,
                // NEVER ACTOR_JESSE: see MAX_TIER_FROM_CHAT.
                decisions::ACTOR_HENRY,
                CHAT_PRINCIPAL,
                // Declaring the session arms the self-reference block: even a
                // capability-holding chat session may not settle a decision
                // that judges its own work.
                session_id,
            )
            .await
            {
                Ok(answered) => answered,
                Err(e) => {
                    refused.push(format!("{id}: {e}"));
                    continue;
                }
            };
            // D1 headlines are title-free; the line names the goal itself.
            let subject = decisions::decision_subject(&pool, &d).await;
            // Apply the effect now rather than waiting for the router's next
            // drain tick — the user is watching — through the same function
            // the Inbox's answer route uses.
            match crate::decisions_effects::apply_answered_effect_now(&pool, &d, proof).await {
                Ok(AnsweredEffect::Ran(Ok((effect, warning)))) => {
                    applied.push(format!(
                        "{id}: {} — {subject}{}",
                        params.answer,
                        effect.map(|e| format!(" ({e})")).unwrap_or_default()
                    ));
                    if let Some(warning) = warning {
                        refused.push(format!(
                            "{id}: answered, but a follow-on step failed: {warning}"
                        ));
                    }
                }
                Ok(AnsweredEffect::Ran(Err(e))) => {
                    applied.push(format!("{id}: {} — {subject}", params.answer));
                    refused.push(format!(
                        "{id}: answered, but its effect failed and will be retried: {e}"
                    ));
                }
                Ok(AnsweredEffect::ClaimedByDrain) => applied.push(format!(
                    "{id}: {} — {subject} (being applied in the background)",
                    params.answer
                )),
                // Refused above before answering; a record-only answer.
                Ok(AnsweredEffect::NotDurable(_)) => {
                    applied.push(format!("{id}: {} — {subject}", params.answer))
                }
                Err(e) => {
                    applied.push(format!("{id}: {} — {subject}", params.answer));
                    refused.push(format!(
                        "{id}: answered, but its effect could not start and will be retried: {e}"
                    ));
                }
            }
        }

        let mut out = format!(
            "{} of {} decision{} {}d.",
            applied.len(),
            params.decision_ids.len(),
            if params.decision_ids.len() == 1 {
                ""
            } else {
                "s"
            },
            params.answer
        );
        if !applied.is_empty() {
            out.push_str(&format!("\n\nApplied:\n{}", applied.join("\n")));
        }
        if !refused.is_empty() {
            out.push_str(&format!("\n\nNot applied:\n{}", refused.join("\n")));
        }
        Ok(vec![Content::text(out)])
    }
}

fn render_open_decisions(
    items: &[decisions::OpenDecisionItem],
    params: &ListDecisionsParams,
) -> String {
    if items.is_empty() {
        return "The Decision Inbox is empty — nothing is waiting on the user.".to_string();
    }
    let matching: Vec<&decisions::OpenDecisionItem> = items
        .iter()
        .filter(|i| params.id.as_deref().is_none_or(|id| i.decision.id == id))
        .filter(|i| {
            params
                .goal_id
                .as_deref()
                .is_none_or(|g| i.decision.goal_id.as_deref() == Some(g))
        })
        .filter(|i| {
            params
                .project
                .as_deref()
                .is_none_or(|p| i.decision.project_id.as_deref() == Some(p))
        })
        .collect();
    if matching.is_empty() {
        return format!(
            "No open decision matches that filter ({} open in total).",
            items.len()
        );
    }
    let limit = params
        .limit
        .unwrap_or(LIST_DEFAULT_LIMIT)
        .clamp(1, LIST_MAX_LIMIT);
    let start = match params.after_id.as_deref() {
        Some(id) => match matching.iter().position(|item| item.decision.id == id) {
            Some(index) => index + 1,
            None => return "The page cursor is no longer in this filtered open inbox. Restart without after_id and deduplicate by decision id; no decisions were answered.".to_string(),
        },
        None => 0,
    };
    let end = (start + limit).min(matching.len());
    let mut lines = vec![format!(
        "{} open decision{} (current inbox order). Bundle related ones when offering them:",
        matching.len(),
        if matching.len() == 1 { "" } else { "s" }
    )];
    for item in &matching[start..end] {
        let d = &item.decision;
        let bulkable = decisions::effect_outbox_claim_key(&d.id, &d.kind).is_some();
        // What approve and reject really do for THIS decision (the same
        // sentences the Inbox shows), so what the agent reads back before
        // answering is the effect, not a guess.
        let effects = ["approve", "reject"]
            .iter()
            .filter_map(|answer| {
                item.presentation
                    .effects
                    .get(*answer)
                    .map(|sentence| format!("{answer}: {sentence}"))
            })
            .collect::<Vec<_>>()
            .join(" ");
        lines.push(format!(
            "- id: {} · kind: {} · tier {} · {}{}{}\n  {}{}",
            d.id,
            d.kind,
            d.tier,
            d.headline,
            item.goal_title
                .as_deref()
                .map(|g| format!(" · goal: {g}"))
                .unwrap_or_default(),
            if bulkable {
                ""
            } else {
                " · [tap Approve in this chat or say yes — cannot be answered by this tool]"
            },
            d.detail.chars().take(200).collect::<String>(),
            if effects.is_empty() {
                String::new()
            } else {
                format!("\n  effects — {effects}")
            },
        ));
    }
    if matching.len() > end {
        lines.push(format!(
            "{} more not shown; continue with inbox__list_pending_decisions using after_id={} and the same filters. Finish listing before answering.",
            matching.len() - end,
            serde_json::to_string(&matching[end - 1].decision.id).expect("decision id serializes")
        ));
    } else {
        lines.push("End of this open-inbox inventory. New or resolved items may change it; report only the ids actually listed and answered.".to_string());
    }
    lines.join("\n")
}

impl InboxClient {
    pub(crate) fn get_tools() -> Vec<Tool> {
        let list_schema: JsonObject = serde_json::to_value(schema_for!(ListDecisionsParams))
            .expect("static schema")
            .as_object()
            .expect("schema is an object")
            .clone();
        let answer_schema: JsonObject = serde_json::to_value(schema_for!(AnswerDecisionsParams))
            .expect("static schema")
            .as_object()
            .expect("schema is an object")
            .clone();

        vec![
            Tool::new(
                "list_pending_decisions".to_string(),
                "Read the user's open Decision Inbox — everything waiting on their approval \
                 (goal reviews, unblocks, proposals). Use when they ask what needs them, or to \
                 surface approvals right here in chat instead of sending them away. \
                 Group related items into bundles they can approve in one breath. \
                 Never tell them to open the Inbox when they can approve here. \
                 Shows 10 by default: pass `id` for one known decision, `goal_id` or `project` \
                 to narrow, `limit` (max 50) for more, and `after_id` from the last row to \
                 continue. Inventory every page before a whole-inbox action."
                    .to_string(),
                list_schema,
            ),
            Tool::new(
                ANSWER_TOOL.to_string(),
                "Apply the user's explicit approve/reject — stated in THIS conversation — to one \
                 or more decisions by id. Bundle what they approved together into one call, and \
                 read the list back to them first, with what each answer does (the listing's \
                 effects line). Rejecting the unblock a goal is paused on cancels that goal for \
                 good, so it is refused unless its id is in `end_goals` too. NEVER call this on \
                 your own judgment; the verdict must be the user's words. High-tier decisions \
                 (deletions, merges, spend, secrets) and live-channel kinds (tool approvals, \
                 session gates) are refused here — tell them to tap Approve in this chat (or \
                 say yes on voice), not to leave for the Inbox."
                    .to_string(),
                answer_schema,
            ),
        ]
    }
}

#[async_trait]
impl McpClientTrait for InboxClient {
    async fn list_tools(
        &self,
        session_id: &str,
        _next_cursor: Option<String>,
        _cancel_token: CancellationToken,
    ) -> Result<ListToolsResult, Error> {
        // Select from the full inventory so `get_tools()` stays the single
        // declared superset (self-knowledge's drift guard reads it), and drop
        // what this session type does not hold — mirroring summon's filter.
        let mut tools = Self::get_tools();
        if !self.answer_capability(session_id).await.is_granted() {
            // Reading the inbox stays available to every session: a worker may
            // legitimately need to know what is waiting. Only the write goes.
            tools.retain(|t| t.name.as_ref() != ANSWER_TOOL);
        }
        Ok(ListToolsResult {
            tools,
            next_cursor: None,
            meta: None,
        })
    }

    fn get_info(&self) -> Option<&InitializeResult> {
        Some(&self.info)
    }

    async fn call_tool(
        &self,
        ctx: &ToolCallContext,
        name: &str,
        arguments: Option<JsonObject>,
        _cancel_token: CancellationToken,
    ) -> Result<CallToolResult, Error> {
        let result = match name {
            "list_pending_decisions" => self.handle_list(arguments).await,
            ANSWER_TOOL => self.handle_answer(&ctx.session_id, arguments).await,
            _ => Err(format!("Unknown tool: {name}")),
        };
        match result {
            Ok(content) => Ok(CallToolResult::success(content)),
            Err(e) => Ok(CallToolResult::error(vec![Content::text(e)])),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// D30: the capability is an ALLOW list over session types. Only the two
    /// surfaces with a human reading the turn hold it.
    #[test]
    fn only_interactive_session_types_hold_the_answer_capability() {
        for granted in [SessionType::User, SessionType::Terminal] {
            assert_eq!(
                AnswerCapability::for_session_type(granted),
                AnswerCapability::Granted,
                "{granted} is an interactive surface — chat must keep answering"
            );
        }
        for withheld in [
            SessionType::SubAgent,  // goal workers AND summoned children
            SessionType::Scheduled, // cron recipes: nobody is watching
            SessionType::Hidden,
            SessionType::Gateway,
            SessionType::Acp,
        ] {
            assert_eq!(
                AnswerCapability::for_session_type(withheld),
                AnswerCapability::Withheld(withheld),
                "{withheld} runs unattended and must not answer decisions"
            );
        }
    }

    #[test]
    fn a_withheld_capability_returns_a_typed_refusal_naming_the_session_type() {
        let refusal = AnswerCapability::for_session_type(SessionType::SubAgent)
            .refusal()
            .expect("a withheld capability must explain itself");
        assert!(refusal.contains("sub_agent"), "got: {refusal}");
        assert!(
            refusal.contains("Decision Inbox"),
            "the refusal must say where the decision goes instead: {refusal}"
        );
        assert!(AnswerCapability::for_session_type(SessionType::Scheduled)
            .refusal()
            .unwrap()
            .contains("scheduled"));
    }

    #[test]
    fn an_unresolvable_session_fails_closed() {
        let cap = AnswerCapability::WithheldUnknownSession;
        assert!(!cap.is_granted());
        assert!(cap.refusal().is_some());
    }

    #[test]
    fn a_granted_capability_refuses_nothing() {
        let cap = AnswerCapability::for_session_type(SessionType::User);
        assert!(cap.is_granted());
        assert!(cap.refusal().is_none());
    }

    /// The declared superset stays whole — self-knowledge's drift guard reads
    /// `get_tools()`, and `list_tools` narrows from it per session.
    #[test]
    fn the_declared_inventory_still_carries_both_tools() {
        let names: Vec<String> = InboxClient::get_tools()
            .iter()
            .map(|t| t.name.to_string())
            .collect();
        assert!(names.iter().any(|n| n == "list_pending_decisions"));
        assert!(names.iter().any(|n| n == ANSWER_TOOL));
    }

    /// The filter `list_tools` applies, exercised without a live session row:
    /// a withheld capability drops exactly the write tool and keeps the read.
    #[test]
    fn the_capability_filter_drops_only_the_write_tool() {
        let mut tools = InboxClient::get_tools();
        let cap = AnswerCapability::for_session_type(SessionType::SubAgent);
        if !cap.is_granted() {
            tools.retain(|t| t.name.as_ref() != ANSWER_TOOL);
        }
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name.as_ref(), "list_pending_decisions");
    }

    fn open_item(id: &str, goal_id: &str) -> decisions::OpenDecisionItem {
        let decision = decisions::Decision {
            id: id.to_string(),
            kind: "approve_review".to_string(),
            goal_id: Some(goal_id.to_string()),
            project_id: None,
            tier: 1,
            headline: format!("headline {id}"),
            detail: String::new(),
            payload: serde_json::json!({}),
            rank: None,
            status: "open".to_string(),
            answer: None,
            answer_note: None,
            answer_choice_id: None,
            answer_input: None,
            acted_by: None,
            created_at: "2026-10-19T00:00:00Z".to_string(),
            resolved_at: None,
            staged_answer: None,
        };
        let presentation = decisions::present_decision(&decision);
        decisions::OpenDecisionItem {
            decision,
            goal_title: None,
            presentation,
        }
    }

    fn many(n: usize) -> Vec<decisions::OpenDecisionItem> {
        (0..n)
            .map(|i| {
                open_item(
                    &format!("d{i:02}"),
                    if i % 2 == 0 { "g-even" } else { "g-odd" },
                )
            })
            .collect()
    }

    #[test]
    fn listing_defaults_to_ten_and_says_how_many_are_hidden() {
        let text = render_open_decisions(&many(53), &ListDecisionsParams::default());
        assert_eq!(text.matches("- id: ").count(), 10);
        assert!(text.starts_with("53 open decisions"), "got: {text}");
        assert!(text.contains("43 more not shown"));
        assert!(text.contains("after_id=\"d09\""));
    }

    #[test]
    fn listing_limit_is_capped_at_fifty() {
        let params = ListDecisionsParams {
            limit: Some(500),
            ..Default::default()
        };
        let text = render_open_decisions(&many(60), &params);
        assert_eq!(text.matches("- id: ").count(), 50);
        assert!(text.contains("10 more not shown"));
    }

    #[test]
    fn listing_cursor_reaches_items_beyond_the_fifty_item_cap() {
        let items = many(113);
        let mut seen = std::collections::HashSet::new();
        for (after, expected) in [(None, 50), (Some("d49"), 50), (Some("d99"), 13)] {
            let text = render_open_decisions(
                &items,
                &ListDecisionsParams {
                    limit: Some(50),
                    after_id: after.map(str::to_string),
                    ..Default::default()
                },
            );
            let ids: Vec<_> = text
                .lines()
                .filter_map(|line| {
                    line.strip_prefix("- id: ")
                        .and_then(|rest| rest.split_whitespace().next())
                })
                .collect();
            assert_eq!(ids.len(), expected);
            for id in ids {
                assert!(seen.insert(id.to_string()), "duplicate {id}");
            }
        }
        assert_eq!(seen.len(), 113);
        assert!(seen.contains("d112"));
    }

    #[test]
    fn listing_cursor_preserves_filters_and_refuses_missing_cursor() {
        let items = many(12);
        let params = ListDecisionsParams {
            goal_id: Some("g-odd".to_string()),
            after_id: Some("d03".to_string()),
            limit: Some(2),
            ..Default::default()
        };
        let text = render_open_decisions(&items, &params);
        assert!(text.contains("- id: d05 "));
        assert!(text.contains("- id: d07 "));
        assert!(!text.contains("- id: d03 "));
        assert!(text.contains("after_id=\"d07\""));
        let missing = render_open_decisions(
            &items,
            &ListDecisionsParams {
                after_id: Some("resolved-or-wrong-filter".to_string()),
                ..params
            },
        );
        assert!(missing.contains("Restart without after_id"));
        assert!(!missing.contains("- id: "));
    }

    #[test]
    fn listing_last_cursor_reports_end_without_repeating_items() {
        let text = render_open_decisions(
            &many(3),
            &ListDecisionsParams {
                after_id: Some("d02".to_string()),
                ..Default::default()
            },
        );
        assert!(text.contains("End of this open-inbox inventory"));
        assert!(!text.contains("- id: "));
        assert!(!text.contains("more not shown"));
    }

    #[test]
    fn listing_by_id_returns_exactly_one() {
        let params = ListDecisionsParams {
            id: Some("d07".to_string()),
            ..Default::default()
        };
        let text = render_open_decisions(&many(53), &params);
        assert_eq!(text.matches("- id: ").count(), 1);
        assert!(text.contains("- id: d07 "));
        assert!(!text.contains("more not shown"));
    }

    #[test]
    fn listing_filters_by_goal() {
        let params = ListDecisionsParams {
            goal_id: Some("g-odd".to_string()),
            limit: Some(50),
            ..Default::default()
        };
        let text = render_open_decisions(&many(10), &params);
        assert_eq!(text.matches("- id: ").count(), 5);
        assert!(text.starts_with("5 open decisions"));
        assert!(!text.contains("- id: d00 "));
    }

    /// Landing rule: until the chat relay is bound to text the owner typed,
    /// `answer_decisions` refuses to APPROVE a goal with an execution binding
    /// row BEFORE answering (the decision stays open and the owner is sent to
    /// the Inbox); a native goal gets the "needs an independent review"
    /// message. Rejecting still answers.
    #[tokio::test]
    async fn chat_refuses_to_approve_a_journal_goal_but_can_reject_it() {
        let tmp = tempfile::tempdir().unwrap();
        let sm = std::sync::Arc::new(crate::session::SessionManager::new(
            tmp.path().to_path_buf(),
        ));
        let pool = sm.pool_clone().await.unwrap();
        let session = sm
            .create_session(
                tmp.path().to_path_buf(),
                "owner chat".to_string(),
                SessionType::User,
                crate::config::GooseMode::Auto,
            )
            .await
            .unwrap();
        let project = crate::projects::PERSONAL_PROJECT_ID;
        crate::cards::seed_goal_columns(&pool, project)
            .await
            .unwrap();
        let review = crate::cards::get_goal_column(&pool, project, "review")
            .await
            .unwrap()
            .unwrap();
        let client = InboxClient::new(PlatformExtensionContext {
            extension_manager: None,
            session_manager: sm.clone(),
            session: None,
        })
        .unwrap();
        for (authority, expected) in [
            ("legacy_unverified", "approve this goal in the Inbox"),
            ("native", "runs an independent review first"),
        ] {
            let card = crate::cards::create_card(
                &pool,
                crate::cards::CreateCard {
                    project_id: project.to_string(),
                    title: format!("Journal goal ({authority})"),
                    description: Some("test".to_string()),
                    card_type: Some("goal".to_string()),
                    column_id: Some(review.id.clone()),
                    created_by: None,
                    metadata_json: Some(serde_json::json!({"goal_state": "review"})),
                },
            )
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO goal_execution_bindings(goal_id,project_id,authority) \
                 VALUES(?,?,?)",
            )
            .bind(&card.id)
            .bind(project)
            .bind(authority)
            .execute(&pool)
            .await
            .unwrap();
            let decision = decisions::create_decision(
                &pool,
                decisions::NewDecision {
                    kind: "approve_review".to_string(),
                    goal_id: Some(card.id.clone()),
                    project_id: Some(project.to_string()),
                    headline: Some("Review the finished work".to_string()),
                    detail: Some("evidence".to_string()),
                    payload: serde_json::json!({}),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            let args = |answer: &str| {
                serde_json::json!({"decision_ids": [decision.id], "answer": answer})
                    .as_object()
                    .cloned()
            };

            let out = client
                .handle_answer(&session.id, args("approve"))
                .await
                .unwrap();
            let text = format!("{out:?}");
            assert!(text.contains(expected), "{authority}: {text}");
            let still = decisions::get_decision(&pool, &decision.id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(still.status, "open", "{authority}");

            client
                .handle_answer(&session.id, args("reject"))
                .await
                .unwrap();
            let rejected = decisions::get_decision(&pool, &decision.id)
                .await
                .unwrap()
                .unwrap();
            assert_ne!(rejected.status, "open", "{authority}: reject still answers");
        }
    }

    /// "No to all of them" sends the review back and leaves the stuck goals
    /// alone; only a goal named in `end_goals` is cancelled.
    #[tokio::test]
    async fn a_general_no_from_chat_never_cancels_a_stuck_goal() {
        let tmp = tempfile::tempdir().unwrap();
        let sm = std::sync::Arc::new(crate::session::SessionManager::new(
            tmp.path().to_path_buf(),
        ));
        let pool = sm.pool_clone().await.unwrap();
        let session = sm
            .create_session(
                tmp.path().to_path_buf(),
                "owner chat".to_string(),
                SessionType::User,
                crate::config::GooseMode::Auto,
            )
            .await
            .unwrap();
        let project = crate::projects::PERSONAL_PROJECT_ID;
        crate::cards::seed_goal_columns(&pool, project)
            .await
            .unwrap();
        let mut filed = Vec::new();
        for (state, title, kind, payload) in [
            (
                "review",
                "Finished goal",
                "approve_review",
                serde_json::json!({}),
            ),
            (
                "failed",
                "Stuck goal",
                "unblock",
                serde_json::json!({"reason": "stuck"}),
            ),
            (
                "failed",
                "Another one",
                "unblock",
                serde_json::json!({"reason": "stuck"}),
            ),
            (
                "review",
                "Escape the title",
                "approve_review",
                serde_json::json!({}),
            ),
        ] {
            let column = crate::cards::get_goal_column(&pool, project, state)
                .await
                .unwrap()
                .unwrap();
            let tags: &[&str] = if title == "Escape the title" {
                &[crate::security_autopatch::GOAL_TAG]
            } else {
                &[]
            };
            let card = crate::cards::create_card(
                &pool,
                crate::cards::CreateCard {
                    project_id: project.to_string(),
                    title: title.to_string(),
                    description: Some("test".to_string()),
                    card_type: Some("goal".to_string()),
                    column_id: Some(column.id),
                    created_by: None,
                    metadata_json: Some(serde_json::json!({"goal_state": state, "tags": tags})),
                },
            )
            .await
            .unwrap();
            let decision = decisions::create_decision(
                &pool,
                decisions::NewDecision {
                    kind: kind.to_string(),
                    goal_id: Some(card.id.clone()),
                    project_id: Some(project.to_string()),
                    headline: Some("Needs your answer".to_string()),
                    detail: Some("evidence".to_string()),
                    payload,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            assert_eq!(decision.kind, kind);
            filed.push((card.id, decision.id));
        }
        let (review, (stuck_goal, stuck)) = (&filed[0].1, &filed[1]);
        let (other_goal, other) = &filed[2];
        let client = InboxClient::new(PlatformExtensionContext {
            extension_manager: None,
            session_manager: sm.clone(),
            session: None,
        })
        .unwrap();
        let answer = |args: serde_json::Value| {
            let (client, session) = (&client, &session);
            async move {
                let out = client
                    .handle_answer(&session.id, args.as_object().cloned())
                    .await
                    .unwrap();
                format!("{out:?}")
            }
        };
        let state_of = |goal: String| {
            let pool = pool.clone();
            async move {
                let card = crate::cards::get_card(&pool, &goal).await.unwrap().unwrap();
                let column = crate::cards::get_column(&pool, &card.column_id).await;
                column.unwrap().unwrap().state_binding.unwrap_or_default()
            }
        };

        for end_goals in [
            serde_json::Value::Null,
            serde_json::json!([]),
            serde_json::json!([review]),
        ] {
            let text = answer(serde_json::json!({
                "decision_ids": [review, stuck],
                "answer": "reject",
                "end_goals": end_goals,
            }))
            .await;
            let (_, left) = text.split_once("Not applied:").expect("a refusal");
            for part in [stuck.as_str(), "Stuck goal", "Ask the user", "`end_goals`"] {
                assert!(left.contains(part), "{part}: {text}");
            }
            for (id, status) in [(review, "answered"), (stuck, "open")] {
                let decision = decisions::get_decision(&pool, id).await.unwrap().unwrap();
                assert_eq!(decision.status, status, "{text}");
            }
            assert_eq!(state_of(stuck_goal.clone()).await, "failed");
        }

        // Naming one goal cancels that one, not every stuck goal in the call.
        let text = answer(serde_json::json!({
            "decision_ids": [stuck, other],
            "answer": "reject",
            "end_goals": [stuck, "not-in-the-call"],
        }))
        .await;
        let (done, left) = text.split_once("Not applied:").expect("two refusals");
        assert!(done.contains(stuck.as_str()), "{text}");
        assert!(!left.contains(stuck.as_str()), "{text}");
        assert!(left.contains(other.as_str()), "{text}");
        assert!(
            left.contains("not-in-the-call: is in `end_goals` but not in `decision_ids`"),
            "{text}"
        );
        assert_eq!(state_of(stuck_goal.clone()).await, "cancelled");
        assert_eq!(state_of(other_goal.clone()).await, "failed");
        let other = decisions::get_decision(&pool, other).await.unwrap();
        assert_eq!(other.unwrap().status, "open");

        // A reject declines a security fix for good, so it is asked about too,
        // in words of its own.
        let (fix_goal, fix) = &filed[3];
        let text = answer(serde_json::json!({"decision_ids": [fix], "answer": "reject"})).await;
        let (_, left) = text.split_once("Not applied:").expect("a refusal");
        for part in [
            fix.as_str(),
            "Escape the title",
            "a reject does not send it back",
            "Ask the user whether this fix shall be declined and never offered again",
            "`end_goals`",
        ] {
            assert!(left.contains(part), "{part}: {text}");
        }
        assert!(!text.contains("stuck"), "{text}");
        let asked = decisions::get_decision(&pool, fix).await.unwrap().unwrap();
        assert_eq!(asked.status, "open");
        assert_eq!(state_of(fix_goal.clone()).await, "review");
        let named = serde_json::json!({
            "decision_ids": [fix], "answer": "reject", "end_goals": [fix],
        });
        let text = answer(named).await;
        assert!(!text.contains("Not applied:"), "{text}");
        assert_eq!(state_of(fix_goal.clone()).await, "cancelled");
    }
}
