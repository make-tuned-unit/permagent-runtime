use crate::conversation::message::{ActionRequiredData, MessageMetadata};
use crate::conversation::message::{Message, MessageContent};
use crate::conversation::{fix_conversation, merge_consecutive_messages, Conversation};
use crate::prompt_template::render_template;
#[cfg(test)]
use crate::providers::base::{stream_from_single_message, MessageStream};
use crate::providers::base::{Provider, ProviderUsage};
use crate::providers::errors::ProviderError;
use crate::{config::Config, token_counter::create_token_counter};
use anyhow::Result;
use async_trait::async_trait;
use futures::StreamExt;
use indoc::indoc;
use rmcp::model::Role;
use serde::Serialize;
use std::collections::HashSet;
use std::sync::Arc;
use tokio::task::{JoinError, JoinSet};
use tracing::info;
use tracing::log::warn;

pub const DEFAULT_COMPACTION_THRESHOLD: f64 = 0.8;

const TOOLCALL_SUMMARIZATION_BATCH_SIZE: usize = 10;

fn tool_pair_summarization_enabled() -> bool {
    Config::global()
        .get_param::<bool>("GOOSE_TOOL_PAIR_SUMMARIZATION")
        .unwrap_or(true)
}

/// Smoke-run knob: force the normal compaction path once, after this many
/// worker turns, regardless of context size. Unset (or blank, `0`, or not a
/// whole number) is off; the reply loop then behaves exactly as before.
pub const FORCE_COMPACTION_AFTER_TURNS_KEY: &str = "PERMAGENT_FORCE_COMPACTION_AFTER_TURNS";

/// Pure: the forced-compaction turn from a raw config value.
pub(crate) fn parse_force_compaction_after_turns(raw: Option<String>) -> Option<u32> {
    let raw = raw?;
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    match raw.parse::<u32>() {
        Ok(0) => None,
        Ok(n) => Some(n),
        Err(_) => {
            warn!(
                "ignoring {FORCE_COMPACTION_AFTER_TURNS_KEY}={raw:?}: must be a whole number >= 1"
            );
            None
        }
    }
}

/// Live read of [`FORCE_COMPACTION_AFTER_TURNS_KEY`] (config reads the
/// environment first).
pub(crate) fn force_compaction_after_turns() -> Option<u32> {
    parse_force_compaction_after_turns(crate::cost_router::role_map::read_config_scalar(
        FORCE_COMPACTION_AFTER_TURNS_KEY,
    ))
}

/// Pure: true exactly once, on the first turn at or after `after`. `done` is
/// the caller's latch so a re-entered turn cannot compact twice.
pub(crate) fn force_compaction_due(after: Option<u32>, turns_taken: u32, done: &mut bool) -> bool {
    match after {
        Some(n) if !*done && turns_taken >= n => {
            *done = true;
            true
        }
        _ => false,
    }
}

const CONVERSATION_CONTINUATION_TEXT: &str =
    "Your context was compacted. The previous message contains a summary of the conversation so far.
Do not mention that you read a summary or that conversation summarization occurred.
Just continue the conversation naturally based on the summarized context.";

const TOOL_LOOP_CONTINUATION_TEXT: &str =
    "Your context was compacted. The previous message contains a summary of the conversation so far.
Do not mention that you read a summary or that conversation summarization occurred.
Continue calling tools as necessary to complete the task.";

const MANUAL_COMPACT_CONTINUATION_TEXT: &str =
    "Your context was compacted at the user's request. The previous message contains a summary of the conversation so far.
Do not mention that you read a summary or that conversation summarization occurred.
Just continue the conversation naturally based on the summarized context.";

#[derive(Serialize)]
struct SummarizeContext {
    messages: String,
}

/// A `complete_fast` caller with durable accounting. Agent-owned compaction
/// and asynchronous tool-pair summaries use this boundary so a fallback
/// attempt cannot disappear from the existing Spectral ledger.
#[async_trait]
pub(crate) trait AccountedFastCompletion: Send + Sync {
    async fn complete_fast(
        &self,
        system: &str,
        messages: &[Message],
        tools: &[rmcp::model::Tool],
    ) -> Result<(Message, ProviderUsage)>;
}

#[cfg(test)]
struct DirectFastCompletion<'a> {
    provider: &'a dyn Provider,
    session_id: &'a str,
}

#[cfg(test)]
#[async_trait]
impl AccountedFastCompletion for DirectFastCompletion<'_> {
    async fn complete_fast(
        &self,
        system: &str,
        messages: &[Message],
        tools: &[rmcp::model::Tool],
    ) -> Result<(Message, ProviderUsage)> {
        self.provider
            .complete_fast(self.session_id, system, messages, tools)
            .await
            .map_err(Into::into)
    }
}

#[cfg(test)]
struct OwnedDirectFastCompletion {
    provider: Arc<dyn Provider>,
    session_id: String,
}

#[cfg(test)]
#[async_trait]
impl AccountedFastCompletion for OwnedDirectFastCompletion {
    async fn complete_fast(
        &self,
        system: &str,
        messages: &[Message],
        tools: &[rmcp::model::Tool],
    ) -> Result<(Message, ProviderUsage)> {
        self.provider
            .complete_fast(&self.session_id, system, messages, tools)
            .await
            .map_err(Into::into)
    }
}

// ── Code-safe compaction ────────────────────────────────────────────────
//
// Lossy summarization silently corrupts source code — identifiers and
// whitespace get rewritten by the summarizer model (arXiv 2506.00307). So we
// carve code/diff-bearing content OUT of the summarizer path and preserve it
// byte-for-byte; only logs, search output, thinking, and prose are summarized.
// A compaction must never be able to eat a diff or mangle code — that is the
// load-bearing safety guarantee, independent of any token-savings claim.

/// Tool names whose request arguments or response payloads carry SOURCE CODE or
/// a DIFF verbatim (file writes, edits, reads). Matched against the *unprefixed
/// tail* of the tool name (`developer__edit` -> `edit`), so it is robust to the
/// `extension__tool` name-prefixing the extension manager applies.
///
/// Reads that go through the `shell` tool (e.g. `cat file.rs`) are deliberately
/// NOT listed: `shell` also carries build/test logs that SHOULD be summarized,
/// and a summarized read is recoverable by re-reading, whereas a corrupted diff
/// is silent, load-bearing data loss. The dedicated file tools are the
/// code-safe path.
const CODE_BEARING_TOOLS: &[&str] = &[
    "edit",
    "write",
    "read",
    "file_edit",
    "file_write",
    "file_read",
];

/// Eviction priority for a tool response with no explicit `priority` annotation.
/// Ranked *above* the explicit `0.0` stamped on search/shell/log output
/// (`with_priority(0.0)`), so those low-value responses are evicted first when
/// trimming to fit context.
const UNTAGGED_EVICTION_PRIORITY: f32 = 1.0;

/// A tool name minus any `extension__` prefix (`developer__edit` -> `edit`,
/// `edit` -> `edit`).
fn unprefixed_tool_name(name: &str) -> &str {
    name.rsplit_once("__").map_or(name, |(_, tail)| tail)
}

/// Whether a tool's payload is source code or a diff (see [`CODE_BEARING_TOOLS`]).
fn is_code_bearing_tool(name: &str) -> bool {
    CODE_BEARING_TOOLS.contains(&unprefixed_tool_name(name))
}

/// Ids of tool calls whose arguments/results are code or a diff, so their paired
/// responses can be recognized and preserved alongside the requests.
fn code_bearing_tool_ids(messages: &[Message]) -> HashSet<String> {
    let mut ids = HashSet::new();
    for msg in messages {
        for content in &msg.content {
            if let MessageContent::ToolRequest(req) = content {
                if let Ok(call) = &req.tool_call {
                    if is_code_bearing_tool(&call.name) {
                        ids.insert(req.id.clone());
                    }
                }
            }
        }
    }
    ids
}

/// Whether a message must be preserved VERBATIM (routed around the lossy
/// summarizer): it either issues a code/diff tool call, or carries the response
/// to one.
fn is_code_bearing_message(msg: &Message, code_ids: &HashSet<String>) -> bool {
    msg.content.iter().any(|content| match content {
        MessageContent::ToolRequest(req) => req
            .tool_call
            .as_ref()
            .is_ok_and(|call| is_code_bearing_tool(&call.name)),
        MessageContent::ToolResponse(resp) => code_ids.contains(&resp.id),
        _ => false,
    })
}

/// A message's eviction priority: the lowest `priority` among its tool-response
/// content blocks (an unannotated block counts as [`UNTAGGED_EVICTION_PRIORITY`]).
/// Lower evicts first; a message with no tool-response content returns
/// [`UNTAGGED_EVICTION_PRIORITY`].
fn eviction_priority(msg: &Message) -> f32 {
    msg.content
        .iter()
        .filter_map(|content| match content {
            MessageContent::ToolResponse(resp) => resp.tool_result.as_ref().ok(),
            _ => None,
        })
        .flat_map(|result| result.content.iter())
        .map(|block| block.priority().unwrap_or(UNTAGGED_EVICTION_PRIORITY))
        .fold(UNTAGGED_EVICTION_PRIORITY, f32::min)
}

/// The order in which tool responses are considered for eviction when their
/// priorities tie: middle-out (the middle of the trajectory first), matching the
/// historical behavior so equal-priority conversations compact identically.
fn middle_out_order(tool_indices: &[usize]) -> Vec<usize> {
    let len = tool_indices.len();
    let middle = len / 2;
    let mut ordered = Vec::with_capacity(len);
    let mut i = 0usize;
    while ordered.len() < len {
        if i.is_multiple_of(2) {
            if let Some(m) = middle.checked_sub(i / 2 + 1) {
                ordered.push(tool_indices[m]);
            }
        } else if middle + i / 2 < len {
            ordered.push(tool_indices[middle + i / 2]);
        }
        i += 1;
        if i > 2 * len + 2 {
            break; // safety: the interleaving always fills `len` well before this
        }
    }
    ordered
}

/// Compact messages by summarizing them
///
/// This function performs the actual compaction by summarizing messages and updating
/// their visibility metadata. It does not check thresholds - use `check_if_compaction_needed`
/// first to determine if compaction is necessary.
///
/// # Arguments
/// * `provider` - The provider to use for summarization
/// * `session_id` - The session to use for summarization
/// * `conversation` - The current conversation history
/// * `manual_compact` - If true, this is a manual compaction (don't preserve user message)
///
/// # Returns
/// * A tuple containing:
///   - `Conversation`: The compacted messages
///   - `ProviderUsage`: Provider usage from summarization
#[cfg(test)]
pub async fn compact_messages(
    provider: &dyn Provider,
    session_id: &str,
    conversation: &Conversation,
    manual_compact: bool,
) -> Result<(Conversation, ProviderUsage)> {
    let completer = DirectFastCompletion {
        provider,
        session_id,
    };
    let seen = conversation.messages();
    compact_messages_inner(session_id, conversation, seen, manual_compact, &completer).await
}

/// Agent-owned compaction. Each physical fast/regular attempt is dispatched
/// through `AccountedFastCompletion`; the standalone function above is kept
/// for non-agent callers and unit fixtures that deliberately have no durable
/// coding-task identity.
///
/// A turn goes on from its summary, and it works on the repaired chat: the
/// summary is made from that one too, so a call without an answer does not get
/// back into it. The chat the owner sees keeps every message. By hand the chat
/// is taken as it is: the repair would drop the answer it ends with.
pub(crate) async fn compact_messages_accounted(
    session_id: &str,
    conversation: &Conversation,
    manual_compact: bool,
    completer: &dyn AccountedFastCompletion,
) -> Result<(Conversation, ProviderUsage)> {
    let mut seen = conversation.clone();
    if !manual_compact {
        (seen, _) = fix_conversation(seen);
    }
    let seen = seen.messages();
    compact_messages_inner(session_id, conversation, seen, manual_compact, completer).await
}

/// `conversation` is what the chat holds, `seen` what the summary is made from.
async fn compact_messages_inner(
    _session_id: &str,
    conversation: &Conversation,
    seen: &[Message],
    manual_compact: bool,
    completer: &dyn AccountedFastCompletion,
) -> Result<(Conversation, ProviderUsage)> {
    info!("Performing message compaction");

    let messages = conversation.messages();

    let has_text_only = |msg: &Message| {
        let has_text = msg
            .content
            .iter()
            .any(|c| matches!(c, MessageContent::Text(_)));
        let has_tool_content = msg.content.iter().any(|c| {
            matches!(
                c,
                MessageContent::ToolRequest(_) | MessageContent::ToolResponse(_)
            )
        });
        has_text && !has_tool_content
    };

    // Find and preserve the most recent user message for non-manual compacts,
    // and where it stands if it is the last thing the model saw. A notice
    // after it is for the owner only and does not count.
    let (preserved_user_message, most_recent_at) = if !manual_compact {
        let found_msg = messages.iter().enumerate().rev().find(|(_, msg)| {
            msg.is_agent_visible()
                && matches!(msg.role, rmcp::model::Role::User)
                && has_text_only(msg)
        });

        if let Some((idx, msg)) = found_msg {
            let is_last = !messages[idx + 1..].iter().any(Message::is_agent_visible);
            (Some(msg.clone()), is_last.then_some(idx))
        } else {
            (None, None)
        }
    } else {
        (None, None)
    };

    // Structurally route code/diff-bearing content AROUND the lossy summarizer:
    // only the non-code messages (logs, search output, thinking, prose) are
    // summarized. The code/diff messages are re-inserted verbatim below, so a
    // compaction can never corrupt them.
    let code_ids = code_bearing_tool_ids(seen);
    let summarizable: Vec<Message> = seen
        .iter()
        .filter(|msg| !is_code_bearing_message(msg, &code_ids))
        .cloned()
        .collect();

    let (summary_message, summarization_usage) = do_compact(&summarizable, completer).await?;

    // Create the final message list with updated visibility metadata:
    // 1. Original messages become user_visible but not agent_visible
    // 2. Summary message becomes agent_visible but not user_visible
    // 3. Assistant messages to continue the conversation are also agent_visible but not user_visible
    let mut final_messages = Vec::new();

    for (idx, msg) in messages.iter().enumerate() {
        let updated_metadata = if most_recent_at == Some(idx) {
            // This is the most recent message and we're preserving it by adding a fresh copy
            MessageMetadata::invisible()
        } else {
            msg.metadata.with_agent_invisible()
        };
        let updated_msg = msg.clone().with_metadata(updated_metadata);
        final_messages.push(updated_msg);
    }

    let summary_msg = summary_message.with_metadata(MessageMetadata::agent_only());

    let mut continuation_messages = vec![summary_msg];

    // Re-insert every code/diff-bearing message VERBATIM into the agent context
    // (agent-only; the user still sees the untouched originals above), in
    // original order so tool request/response pairs stay ordered. This content
    // never passed through the summarizer, so it survives byte-identical — the
    // load-bearing code-safety guarantee.
    for msg in seen
        .iter()
        .filter(|msg| msg.is_agent_visible() && is_code_bearing_message(msg, &code_ids))
    {
        continuation_messages.push(msg.clone().with_metadata(MessageMetadata::agent_only()));
    }

    let continuation_text = if manual_compact {
        MANUAL_COMPACT_CONTINUATION_TEXT
    } else if most_recent_at.is_some() {
        CONVERSATION_CONTINUATION_TEXT
    } else {
        TOOL_LOOP_CONTINUATION_TEXT
    };

    let continuation_msg = Message::assistant()
        .with_text(continuation_text)
        .with_metadata(MessageMetadata::agent_only());
    continuation_messages.push(continuation_msg);

    let (merged_continuation, _issues) = merge_consecutive_messages(continuation_messages);
    final_messages.extend(merged_continuation);

    if let Some(user_msg) = preserved_user_message {
        // With its pictures: nobody sees those of the original any more.
        let mut copy = Message::user();
        copy.content = user_msg.content;
        copy.metadata.from_device = user_msg.metadata.from_device;
        final_messages.push(copy);
    }

    Ok((
        Conversation::new_unvalidated(final_messages),
        summarization_usage,
    ))
}

/// Check if messages exceed the auto-compaction threshold
pub async fn check_if_compaction_needed(
    provider: &dyn Provider,
    conversation: &Conversation,
    threshold_override: Option<f64>,
    session: &crate::session::Session,
) -> Result<bool> {
    if provider.manages_own_context() {
        return Ok(false);
    }

    let messages = conversation.messages();
    let config = Config::global();
    let threshold = threshold_override.unwrap_or_else(|| {
        config
            .get_param::<f64>("GOOSE_AUTO_COMPACT_THRESHOLD")
            .unwrap_or(DEFAULT_COMPACTION_THRESHOLD)
    });

    let context_limit = provider.get_model_config().context_limit();

    let (current_tokens, _token_source) = match session.total_tokens {
        Some(tokens) => (tokens as usize, "session metadata"),
        None => {
            let token_counter = create_token_counter()
                .await
                .map_err(|e| anyhow::anyhow!("Failed to create token counter: {}", e))?;

            let token_counts: Vec<_> = messages
                .iter()
                .filter(|m| m.is_agent_visible())
                .map(|msg| token_counter.count_chat_tokens("", std::slice::from_ref(msg), &[]))
                .collect();

            (token_counts.iter().sum(), "estimated")
        }
    };

    let usage_ratio = current_tokens as f64 / context_limit as f64;

    let needs_compaction = if threshold <= 0.0 || threshold >= 1.0 {
        false // Auto-compact is disabled.
    } else {
        usage_ratio > threshold
    };
    Ok(needs_compaction)
}

fn filter_tool_responses(messages: &[Message], remove_percent: u32) -> Vec<&Message> {
    fn has_tool_response(msg: &Message) -> bool {
        msg.content
            .iter()
            .any(|c| matches!(c, MessageContent::ToolResponse(_)))
    }

    if remove_percent == 0 {
        return messages.iter().collect();
    }

    let tool_indices: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter(|(_, msg)| has_tool_response(msg))
        .map(|(i, _)| i)
        .collect();

    if tool_indices.is_empty() {
        return messages.iter().collect();
    }

    let num_to_remove = ((tool_indices.len() * remove_percent as usize) / 100).max(1);

    // Evict by ASCENDING priority (lowest first) so the search/shell/log output
    // stamped `with_priority(0.0)` is dropped before higher-priority responses;
    // ties keep the historical middle-out order (via a stable sort), so
    // equal-priority conversations compact exactly as before. Code/diff-bearing
    // responses are preserved verbatim upstream and never reach this pool.
    let mut ordered = middle_out_order(&tool_indices);
    ordered.sort_by(|&a, &b| {
        eviction_priority(&messages[a])
            .partial_cmp(&eviction_priority(&messages[b]))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let indices_to_remove: HashSet<usize> = ordered.into_iter().take(num_to_remove).collect();

    messages
        .iter()
        .enumerate()
        .filter(|(i, _)| !indices_to_remove.contains(i))
        .map(|(_, msg)| msg)
        .collect()
}

async fn do_compact(
    messages: &[Message],
    completer: &dyn AccountedFastCompletion,
) -> Result<(Message, ProviderUsage), anyhow::Error> {
    let agent_visible_messages: Vec<Message> = messages
        .iter()
        .filter(|msg| msg.is_agent_visible())
        .map(|msg| msg.agent_visible_content())
        .collect();

    // Try progressively removing more tool response messages from the middle to reduce context length
    let removal_percentages = [0, 10, 20, 50, 100];

    for (attempt, &remove_percent) in removal_percentages.iter().enumerate() {
        let filtered_messages = filter_tool_responses(&agent_visible_messages, remove_percent);

        let messages_text = filtered_messages
            .iter()
            .map(|&msg| format_message_for_compacting(msg))
            .collect::<Vec<_>>()
            .join("\n");

        let context = SummarizeContext {
            messages: messages_text,
        };

        let system_prompt = render_template("compaction.md", &context)?;

        let user_message = Message::user()
            .with_text("Please summarize the conversation history provided in the system prompt.");
        let summarization_request = vec![user_message];

        // permagent-dispatch: seam=context_compaction_fast_v1 class=wrapped contract=accounted_fast_completion
        let result = completer
            .complete_fast(&system_prompt, &summarization_request, &[])
            .await;

        match result {
            Ok((response, mut provider_usage)) => {
                provider_usage
                    .ensure_tokens(&system_prompt, &summarization_request, &response, &[])
                    .await
                    .map_err(|e| anyhow::anyhow!("Failed to ensure usage tokens: {}", e))?;

                return Ok((text_only_compaction_summary(response)?, provider_usage));
            }
            Err(e) => {
                if matches!(
                    e.downcast_ref::<ProviderError>(),
                    Some(ProviderError::ContextLengthExceeded(_))
                ) {
                    if attempt < removal_percentages.len() - 1 {
                        continue;
                    } else {
                        return Err(e.context(
                            "Failed to compact: context limit exceeded even after removing all tool responses",
                        ));
                    }
                }
                return Err(e);
            }
        }
    }

    Err(anyhow::anyhow!(
        "Unexpected: exhausted all attempts without returning"
    ))
}

/// Compaction summaries become user-role context in the next provider request.
/// Keep only portable, user-readable text; provider-specific reasoning,
/// signatures, tool calls, and other structured output must not leak into a
/// user message. The raw response is accounted before this projection.
fn text_only_compaction_summary(mut response: Message) -> Result<Message> {
    let text_content = response
        .content
        .into_iter()
        .filter(|content| matches!(content, MessageContent::Text(_)))
        .collect::<Vec<_>>();
    let has_non_whitespace_text = text_content.iter().any(
        |content| matches!(content, MessageContent::Text(text) if !text.text.trim().is_empty()),
    );
    if !has_non_whitespace_text {
        anyhow::bail!("Compaction completion returned no usable text summary");
    }

    response.role = Role::User;
    response.content = text_content;
    Ok(response)
}

pub fn format_message_for_compacting(msg: &Message) -> String {
    let content_parts: Vec<String> = msg
        .content
        .iter()
        .filter_map(|content| match content {
            MessageContent::Text(text) => Some(text.text.clone()),
            MessageContent::Image(img) => Some(format!("[image: {}]", img.mime_type)),
            MessageContent::ToolRequest(req) => {
                if let Ok(call) = &req.tool_call {
                    Some(format!(
                        "tool_request({}): {}",
                        call.name,
                        serde_json::to_string(&call.arguments)
                            .unwrap_or_else(|_| "<<invalid json>>".to_string())
                    ))
                } else {
                    Some("tool_request: [error]".to_string())
                }
            }
            MessageContent::ToolResponse(res) => {
                if let Ok(result) = &res.tool_result {
                    let text_items: Vec<String> = result
                        .content
                        .iter()
                        .filter_map(|content| {
                            content.as_text().map(|text_str| text_str.text.clone())
                        })
                        .collect();

                    if !text_items.is_empty() {
                        Some(format!("tool_response: {}", text_items.join("\n")))
                    } else {
                        Some("tool_response: [non-text content]".to_string())
                    }
                } else {
                    Some("tool_response: [error]".to_string())
                }
            }
            MessageContent::ToolConfirmationRequest(req) => {
                Some(format!("tool_confirmation_request: {}", req.tool_name))
            }
            MessageContent::ActionRequired(action) => match &action.data {
                ActionRequiredData::ToolConfirmation { tool_name, .. } => {
                    Some(format!("action_required(tool_confirmation): {}", tool_name))
                }
                ActionRequiredData::Elicitation { message, .. } => {
                    Some(format!("action_required(elicitation): {}", message))
                }
                ActionRequiredData::ElicitationResponse { id, .. } => {
                    Some(format!("action_required(elicitation_response): {}", id))
                }
            },
            MessageContent::FrontendToolRequest(req) => {
                if let Ok(call) = &req.tool_call {
                    Some(format!("frontend_tool_request: {}", call.name))
                } else {
                    Some("frontend_tool_request: [error]".to_string())
                }
            }
            MessageContent::Thinking(_) => None,
            MessageContent::RedactedThinking(_) => None,
            MessageContent::SystemNotification(notification) => {
                Some(format!("system_notification: {}", notification.msg))
            }
        })
        .collect();

    let role_str = match msg.role {
        Role::User => "user",
        Role::Assistant => "assistant",
    };

    if content_parts.is_empty() {
        format!("[{}]: <empty message>", role_str)
    } else {
        format!("[{}]: {}", role_str, content_parts.join("\n"))
    }
}

pub fn compute_tool_call_cutoff(context_limit: usize, compaction_threshold: f64) -> usize {
    let threshold = if compaction_threshold > 0.0 && compaction_threshold <= 1.0 {
        compaction_threshold
    } else {
        DEFAULT_COMPACTION_THRESHOLD
    };
    let effective_limit = (context_limit as f64 * threshold) as usize;
    (3 * effective_limit / 20_000).clamp(10, 500)
}

pub fn tool_ids_to_summarize(
    conversation: &Conversation,
    cutoff: usize,
    protect_last_n: usize,
) -> Vec<String> {
    let messages = conversation.messages();

    let mut tool_call_ids: Vec<String> = Vec::new();

    for msg in messages.iter() {
        if !msg.is_agent_visible() {
            continue;
        }

        for content in &msg.content {
            if let MessageContent::ToolRequest(req) = content {
                tool_call_ids.push(req.id.clone());
            }
        }
    }

    // Never summarize the last N tool calls (current turn)
    let eligible = tool_call_ids.len().saturating_sub(protect_last_n);
    if eligible <= cutoff + TOOLCALL_SUMMARIZATION_BATCH_SIZE {
        return Vec::new();
    }

    tool_call_ids
        .into_iter()
        .take(TOOLCALL_SUMMARIZATION_BATCH_SIZE)
        .collect()
}

#[cfg(test)]
pub async fn summarize_tool_call(
    provider: &dyn Provider,
    session_id: &str,
    conversation: &Conversation,
    tool_id: &str,
) -> Result<Message> {
    let completer = DirectFastCompletion {
        provider,
        session_id,
    };
    summarize_tool_call_inner(conversation, tool_id, &completer).await
}

/// How many characters of a failing tool's error text a summary must quote.
const TOOL_ERROR_QUOTE_CHARS: usize = 300;

/// If the tool pair ended in an error (an `Err` result, `is_error`, or a result
/// text starting with `Error:`), the tool's name and the first
/// `TOOL_ERROR_QUOTE_CHARS` characters of the error text, verbatim.
fn tool_pair_failure(messages: &[&Message]) -> Option<(String, String)> {
    let tool_name = messages
        .iter()
        .flat_map(|m| m.content.iter())
        .find_map(|c| match c {
            MessageContent::ToolRequest(req) => req
                .tool_call
                .as_ref()
                .ok()
                .map(|call| call.name.to_string()),
            _ => None,
        })
        .unwrap_or_else(|| "tool".to_string());

    for content in messages.iter().flat_map(|m| m.content.iter()) {
        let MessageContent::ToolResponse(res) = content else {
            continue;
        };
        let error_text = match &res.tool_result {
            Err(e) => Some(e.message.to_string()),
            Ok(result) => {
                let text = result
                    .content
                    .iter()
                    .filter_map(|c| c.as_text().map(|t| t.text.clone()))
                    .collect::<Vec<_>>()
                    .join("\n");
                if result.is_error == Some(true) || text.trim_start().starts_with("Error:") {
                    Some(text)
                } else {
                    None
                }
            }
        };
        if let Some(text) = error_text {
            let normalized = normalize_whitespace(&text);
            let literal: String = normalized.chars().take(TOOL_ERROR_QUOTE_CHARS).collect();
            if !literal.is_empty() {
                return Some((tool_name, literal));
            }
        }
    }
    None
}

/// Collapse runs of whitespace to single spaces and trim.
fn normalize_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Text of a tool response that failed with a protocol error (`Err`), which
/// `format_message_for_compacting` renders only as `tool_response: [error]`.
fn tool_error_result_text(messages: &[&Message]) -> Option<String> {
    messages
        .iter()
        .flat_map(|m| m.content.iter())
        .find_map(|c| match c {
            MessageContent::ToolResponse(res) => res
                .tool_result
                .as_ref()
                .err()
                .map(|e| e.message.to_string()),
            _ => None,
        })
}

/// Tool pairs summarized at once. Each call is an independent small
/// completion; serial calls put 10 s of Haiku latency on a turn's tail.
const TOOL_PAIR_SUMMARY_CONCURRENCY: usize = 4;

async fn summarize_tool_call_inner(
    conversation: &Conversation,
    tool_id: &str,
    completer: &dyn AccountedFastCompletion,
) -> Result<Message> {
    let messages = conversation.messages();

    let matching_messages: Vec<&Message> = messages
        .iter()
        .filter(|m| {
            m.content.iter().any(|c| match c {
                MessageContent::ToolRequest(req) => req.id == tool_id,
                MessageContent::ToolResponse(resp) => resp.id == tool_id,
                _ => false,
            })
        })
        .collect();

    if matching_messages.is_empty() {
        return Err(anyhow::anyhow!(
            "No messages found for tool id: {}",
            tool_id
        ));
    }

    let mut formatted = matching_messages
        .iter()
        .map(|msg| format_message_for_compacting(msg))
        .collect::<Vec<_>>()
        .join("\n");
    // The generic formatter hides an `Err` result's text; the summarizer
    // needs it to be able to quote it.
    if let Some(error_text) = tool_error_result_text(&matching_messages) {
        formatted.push_str(&format!("\ntool_error_text: {}", error_text));
    }

    let failure = tool_pair_failure(&matching_messages);

    let user_message = Message::user().with_text(formatted);
    let summarization_request = vec![user_message];

    let system_prompt = indoc! {r#"
                Your task is to summarize a tool call & response pair to save tokens.

                Reply with a single message that describes what happened. Typically a tool call
                asks for something using a bunch of parameters and then the result is also some
                structured output. So the tool might ask to look up something on github and the
                reply might be a json document. So you could reply with something like:

                "A call to github was made to get the project status"

                if that is what it was.

                If the tool response is an error, quote the error text verbatim and do
                not state a cause, fix or explanation that the tool did not state itself.
            "#};

    // permagent-dispatch: seam=context_tool_pair_fast_v1 class=wrapped contract=accounted_fast_completion
    let (mut response, _) = completer
        .complete_fast(system_prompt, &summarization_request, &[])
        .await?;

    // A summarizer paraphrasing an error invents causes ("the repo has
    // uncommitted changes") that then stay in context as fact. If the error
    // literal is not in the summary, replace it with a deterministic one.
    if let Some((tool_name, error_literal)) = failure {
        if !normalize_whitespace(&response.as_concat_text()).contains(error_literal.as_str()) {
            response =
                Message::assistant().with_text(format!("{} failed: {}", tool_name, error_literal));
        }
    }

    response.role = Role::User;
    response.created = matching_messages.last().unwrap().created;
    response.metadata = MessageMetadata::agent_only();

    Ok(response.with_generated_id())
}

#[cfg(test)]
pub async fn maybe_summarize_tool_pairs(
    provider: Arc<dyn Provider>,
    session_id: String,
    conversation: Conversation,
    cutoff: usize,
    protect_last_n: usize,
) -> Result<Vec<(Message, String)>, JoinError> {
    let completer = Arc::new(OwnedDirectFastCompletion {
        provider: Arc::clone(&provider),
        session_id,
    });
    maybe_summarize_tool_pairs_inner(provider, conversation, cutoff, protect_last_n, completer)
        .await
}

/// Tool-pair maintenance with the same durable reservation and settlement
/// boundary as foreground replies. The adapter owns the exact provider/session
/// snapshot captured before the task is spawned. Dropping this ends its model
/// calls: a turn that is stopped takes them along.
pub(crate) async fn maybe_summarize_tool_pairs_accounted(
    provider: Arc<dyn Provider>,
    session_id: String,
    conversation: Conversation,
    cutoff: usize,
    protect_last_n: usize,
    completer: Arc<dyn AccountedFastCompletion>,
) -> Result<Vec<(Message, String)>, JoinError> {
    let _ = session_id;
    maybe_summarize_tool_pairs_inner(provider, conversation, cutoff, protect_last_n, completer)
        .await
}

async fn maybe_summarize_tool_pairs_inner(
    provider: Arc<dyn Provider>,
    conversation: Conversation,
    cutoff: usize,
    protect_last_n: usize,
    completer: Arc<dyn AccountedFastCompletion>,
) -> Result<Vec<(Message, String)>, JoinError> {
    // A set of one: unlike a `JoinHandle`, it aborts its task when dropped.
    let mut task = JoinSet::new();
    task.spawn(async move {
        if !tool_pair_summarization_enabled() || provider.manages_own_context() {
            return Vec::new();
        }

        let tool_ids = tool_ids_to_summarize(&conversation, cutoff, protect_last_n);
        // `buffered` runs up to N at once but yields in input order, so the
        // result order stays deterministic (the order of `tool_ids`).
        let conversation = &conversation;
        let completer = completer.as_ref();
        futures::stream::iter(tool_ids)
            .map(|tool_id| async move {
                let result = summarize_tool_call_inner(conversation, &tool_id, completer).await;
                (tool_id, result)
            })
            .buffered(TOOL_PAIR_SUMMARY_CONCURRENCY)
            .filter_map(|(tool_id, result)| async move {
                match result {
                    Ok(summary) => Some((summary, tool_id)),
                    Err(e) => {
                        warn!("Failed to summarize tool pair: {}", e);
                        None
                    }
                }
            })
            .collect::<Vec<_>>()
            .await
    });
    task.join_next().await.unwrap_or_else(|| Ok(Vec::new()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        model::ModelConfig,
        providers::{base::Usage, errors::ProviderError},
    };
    use async_trait::async_trait;
    use rmcp::model::{
        AnnotateAble, CallToolRequestParams, CallToolResult, Content, RawContent, Tool,
    };
    use rmcp::object;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CompactionProbe {
        calls: AtomicUsize,
        context_failures_before_success: usize,
        fail_non_context: bool,
        prompts: std::sync::Mutex<Vec<String>>,
    }

    impl CompactionProbe {
        fn retrying(context_failures_before_success: usize) -> Self {
            Self {
                calls: AtomicUsize::new(0),
                context_failures_before_success,
                fail_non_context: false,
                prompts: std::sync::Mutex::new(Vec::new()),
            }
        }

        fn non_context_failure() -> Self {
            Self {
                calls: AtomicUsize::new(0),
                context_failures_before_success: 0,
                fail_non_context: true,
                prompts: std::sync::Mutex::new(Vec::new()),
            }
        }
    }

    struct FixedSummaryCompletion {
        response: Message,
        usage: Usage,
    }

    #[async_trait]
    impl AccountedFastCompletion for FixedSummaryCompletion {
        async fn complete_fast(
            &self,
            _system: &str,
            _messages: &[Message],
            _tools: &[Tool],
        ) -> Result<(Message, ProviderUsage)> {
            Ok((
                self.response.clone(),
                ProviderUsage::new("fixed-summary-model".to_string(), self.usage),
            ))
        }
    }

    #[async_trait]
    impl AccountedFastCompletion for CompactionProbe {
        async fn complete_fast(
            &self,
            system: &str,
            _messages: &[Message],
            _tools: &[Tool],
        ) -> Result<(Message, ProviderUsage)> {
            let attempt = self.calls.fetch_add(1, Ordering::SeqCst);
            self.prompts.lock().unwrap().push(system.to_string());
            if self.fail_non_context {
                return Err(anyhow::Error::new(ProviderError::NetworkError(
                    "probe network failure".into(),
                ))
                .context("complete_fast physical attempt failed"));
            }
            if attempt < self.context_failures_before_success {
                return Err(
                    anyhow::Error::new(ProviderError::ContextLengthExceeded(format!(
                        "probe prompt too long on attempt {attempt}"
                    )))
                    .context("complete_fast physical attempt failed"),
                );
            }
            Ok((
                Message::assistant().with_text("<mock summary>"),
                ProviderUsage::new("mock-model".to_string(), Usage::default()),
            ))
        }
    }

    fn create_tool_pair(
        call_id: &str,
        response_id: &str,
        tool_name: &str,
        response_text: &str,
    ) -> Vec<Message> {
        vec![
            Message::assistant()
                .with_tool_request(
                    call_id,
                    Ok(CallToolRequestParams::new(tool_name.to_string())),
                )
                .with_id(call_id),
            Message::user()
                .with_tool_response(
                    call_id,
                    Ok(rmcp::model::CallToolResult::success(vec![
                        RawContent::text(response_text).no_annotation(),
                    ])),
                )
                .with_id(response_id),
        ]
    }

    struct MockProvider {
        message: Message,
        config: ModelConfig,
    }

    impl MockProvider {
        fn new(message: Message, context_limit: usize) -> Self {
            Self {
                message,
                config: ModelConfig {
                    model_name: "test".to_string(),
                    context_limit: Some(context_limit),
                    temperature: None,
                    max_tokens: None,
                    toolshim: false,
                    toolshim_model: None,
                    fast_model_config: None,
                    request_params: None,
                    reasoning: None,
                },
            }
        }
    }

    #[async_trait]
    impl Provider for MockProvider {
        fn get_name(&self) -> &str {
            "mock"
        }

        async fn stream(
            &self,
            _model_config: &ModelConfig,
            _session_id: &str,
            _system: &str,
            _messages: &[Message],
            _tools: &[Tool],
        ) -> Result<MessageStream, ProviderError> {
            let message = self.message.clone();
            let usage = ProviderUsage::new("mock-model".to_string(), Usage::default());
            Ok(stream_from_single_message(message, usage))
        }

        fn get_model_config(&self) -> ModelConfig {
            self.config.clone()
        }
    }

    /// Completer fake: sleeps, tracks the peak number of in-flight calls, and
    /// answers with a fixed reply (or a closure of the request text).
    struct SlowCompleter {
        in_flight: std::sync::atomic::AtomicUsize,
        peak: std::sync::atomic::AtomicUsize,
        delay: std::time::Duration,
        reply: String,
    }

    #[async_trait]
    impl AccountedFastCompletion for SlowCompleter {
        async fn complete_fast(
            &self,
            _system: &str,
            _messages: &[Message],
            _tools: &[Tool],
        ) -> Result<(Message, ProviderUsage)> {
            use std::sync::atomic::Ordering;
            let now = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak.fetch_max(now, Ordering::SeqCst);
            tokio::time::sleep(self.delay).await;
            self.in_flight.fetch_sub(1, Ordering::SeqCst);
            Ok((
                Message::assistant().with_text(self.reply.clone()),
                ProviderUsage::new("mock-model".to_string(), Usage::default()),
            ))
        }
    }

    fn slow_completer(reply: &str) -> Arc<SlowCompleter> {
        Arc::new(SlowCompleter {
            in_flight: std::sync::atomic::AtomicUsize::new(0),
            peak: std::sync::atomic::AtomicUsize::new(0),
            delay: std::time::Duration::from_millis(50),
            reply: reply.to_string(),
        })
    }

    #[tokio::test]
    async fn tool_pair_summaries_run_concurrently_in_input_order() {
        // 11 pairs with cutoff 0 -> the first TOOLCALL_SUMMARIZATION_BATCH_SIZE (10).
        let mut messages = Vec::new();
        for i in 0..11 {
            messages.extend(create_tool_pair(
                &format!("call_{i}"),
                &format!("resp_{i}"),
                "shell",
                "fine",
            ));
        }
        let conversation = Conversation::new_unvalidated(messages);
        let completer = slow_completer("did a thing");
        let provider: Arc<dyn Provider> = Arc::new(MockProvider::new(
            Message::assistant().with_text("unused"),
            1000,
        ));

        let results =
            maybe_summarize_tool_pairs_inner(provider, conversation, 0, 0, completer.clone())
                .await
                .unwrap();

        assert_eq!(results.len(), 10);
        let ids: Vec<&str> = results.iter().map(|(_, id)| id.as_str()).collect();
        let expected: Vec<String> = (0..10).map(|i| format!("call_{i}")).collect();
        assert_eq!(ids, expected.iter().map(String::as_str).collect::<Vec<_>>());
        let peak = completer.peak.load(std::sync::atomic::Ordering::SeqCst);
        assert!(
            peak > 1 && peak <= TOOL_PAIR_SUMMARY_CONCURRENCY,
            "peak {peak}"
        );
    }

    /// Holds a sender while its call runs, and never answers.
    struct EndlessCompleter(std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>);

    #[async_trait]
    impl AccountedFastCompletion for EndlessCompleter {
        async fn complete_fast(
            &self,
            _system: &str,
            _messages: &[Message],
            _tools: &[Tool],
        ) -> Result<(Message, ProviderUsage)> {
            let _running = self.0.lock().unwrap().take();
            std::future::pending().await
        }
    }

    #[tokio::test]
    async fn the_summaries_of_a_dropped_turn_end() {
        let conversation =
            Conversation::new_unvalidated((0..=TOOLCALL_SUMMARIZATION_BATCH_SIZE).flat_map(|i| {
                create_tool_pair(&format!("call_{i}"), &format!("resp_{i}"), "shell", "fine")
            }));
        let provider: Arc<dyn Provider> = Arc::new(MockProvider::new(
            Message::assistant().with_text("unused"),
            1000,
        ));
        let (running, has_ended) = tokio::sync::oneshot::channel();
        let completer = Arc::new(EndlessCompleter(std::sync::Mutex::new(Some(running))));
        let calls = Arc::clone(&completer);
        {
            let mut turn = std::pin::pin!(maybe_summarize_tool_pairs_inner(
                provider,
                conversation,
                0,
                0,
                completer
            ));
            while calls.0.lock().unwrap().is_some() {
                assert!(futures::poll!(turn.as_mut()).is_pending());
                tokio::task::yield_now().await;
            }
        }

        let ended = tokio::time::timeout(std::time::Duration::from_secs(10), has_ended).await;
        assert!(ended.expect("the call was dropped").is_err());
    }

    /// The chat of a turn that goes on: a notice for the owner stands after
    /// their message, and an old call never got its answer.
    #[tokio::test]
    async fn a_turn_goes_on_from_a_summary_of_the_repaired_chat() {
        let completion = FixedSummaryCompletion {
            response: Message::assistant().with_text("what was said"),
            usage: Usage::new(Some(13), Some(2), Some(15)),
        };
        let lost_call = Ok(CallToolRequestParams::new("developer__write"));
        let chat = Conversation::new_unvalidated(vec![
            Message::user().with_text("before"),
            Message::assistant().with_tool_request("lost", lost_call),
            Message::user()
                .with_text("Please go on.")
                .with_image("aGk=", "image/png"),
            Message::assistant()
                .with_text("Another model answers.")
                .user_only(),
        ]);

        let (compacted, _) = compact_messages_accounted("test-session", &chat, false, &completion)
            .await
            .unwrap();

        let kept = compacted.messages();
        for (before, after) in chat.messages().iter().zip(kept) {
            assert_eq!(after.content, before.content);
            assert!(!after.is_agent_visible());
        }
        let seen = compacted.agent_visible_messages();
        assert!(!seen.iter().any(Message::is_tool_call), "{seen:?}");
        assert_eq!(seen.last().unwrap().content, chat.messages()[2].content);
        let seen: Vec<String> = seen.iter().map(Message::as_concat_text).collect();
        assert_eq!(
            seen,
            [
                "what was said",
                CONVERSATION_CONTINUATION_TEXT,
                "Please go on."
            ]
        );
    }

    fn error_pair(tool_name: &str, error_text: &str) -> Conversation {
        let mut messages = create_tool_pair("call_e", "resp_e", tool_name, error_text);
        // Mark the response as an error result the way a failing tool does.
        messages[1] = Message::user()
            .with_tool_response(
                "call_e",
                Ok(rmcp::model::CallToolResult::error(vec![RawContent::text(
                    error_text,
                )
                .no_annotation()])),
            )
            .with_id("resp_e");
        Conversation::new_unvalidated(messages)
    }

    #[tokio::test]
    async fn error_summary_without_the_error_text_falls_back_to_verbatim() {
        let err = "Error: Prepared worktree is not pristine before execution";
        let conversation = error_pair("dispatch", err);
        let completer = slow_completer(
            "The dispatch failed because the repo has uncommitted changes that must be cleaned up.",
        );
        let summary = summarize_tool_call_inner(&conversation, "call_e", completer.as_ref())
            .await
            .unwrap();
        assert_eq!(summary.as_concat_text(), format!("dispatch failed: {err}"));
        assert_eq!(summary.role, Role::User);
        assert!(!summary.is_user_visible() && summary.is_agent_visible());
    }

    #[tokio::test]
    async fn error_summary_that_quotes_the_error_is_kept() {
        let err = "Error: Prepared worktree is not pristine before execution";
        let conversation = error_pair("dispatch", err);
        let reply = format!("dispatch returned \"{err}\"");
        let completer = slow_completer(&reply);
        let summary = summarize_tool_call_inner(&conversation, "call_e", completer.as_ref())
            .await
            .unwrap();
        assert_eq!(summary.as_concat_text(), reply);
    }

    #[tokio::test]
    async fn error_summary_keeps_the_error_text_20261019() {
        // Incident: session 20261019_6 - the tool said only this, the summary
        // claimed uncommitted changes, and that stayed in context as fact.
        let err = "Error: Prepared worktree is not pristine before execution";
        let conversation = error_pair("dispatch__manual_dispatch", err);
        let completer = slow_completer(
            "The manual dispatch also failed with the same error - the worktree in the repo has uncommitted changes.",
        );
        let summary = summarize_tool_call_inner(&conversation, "call_e", completer.as_ref())
            .await
            .unwrap();
        let text = summary.as_concat_text();
        assert!(text.contains(err), "{text}");
        assert!(!text.contains("uncommitted"), "{text}");

        // Same incident when the tool failed with a protocol error: the
        // summarizer input must carry the text, and a paraphrase is replaced.
        let mut messages = create_tool_pair("call_e", "resp_e", "dispatch", "unused");
        messages[1] = Message::user()
            .with_tool_response(
                "call_e",
                Err(rmcp::model::ErrorData::internal_error(
                    "Error: Prepared worktree is not pristine\n  before execution",
                    None,
                )),
            )
            .with_id("resp_e");
        let conversation = Conversation::new_unvalidated(messages);
        let summary = summarize_tool_call_inner(&conversation, "call_e", completer.as_ref())
            .await
            .unwrap();
        assert_eq!(
            summary.as_concat_text(),
            "dispatch failed: Error: Prepared worktree is not pristine before execution"
        );
    }

    #[test]
    fn tool_pair_failure_caps_the_quote_and_ignores_successes() {
        let long = format!("Error: {}", "x".repeat(500));
        let conversation = error_pair("shell", &long);
        let msgs: Vec<&Message> = conversation.messages().iter().collect();
        let (name, literal) = tool_pair_failure(&msgs).unwrap();
        assert_eq!(name, "shell");
        assert_eq!(literal.chars().count(), TOOL_ERROR_QUOTE_CHARS);
        assert!(long.starts_with(&literal));

        let ok = Conversation::new_unvalidated(create_tool_pair("c", "r", "shell", "all good"));
        let msgs: Vec<&Message> = ok.messages().iter().collect();
        assert!(tool_pair_failure(&msgs).is_none());
    }

    /// The copy compaction keeps of the last message is still a device's.
    #[tokio::test]
    async fn compaction_keeps_device_provenance() {
        let provider = MockProvider::new(Message::assistant().with_text("<mock summary>"), 100_000);
        let mut mine = Message::user().with_text("from the phone");
        mine.metadata.from_device = true;
        let conversation =
            Conversation::new_unvalidated(vec![mine, Message::assistant().with_text("ok")]);
        let (compacted, _usage) =
            compact_messages(&provider, "test-session-id", &conversation, false)
                .await
                .unwrap();
        let kept = compacted
            .messages()
            .iter()
            .find(|m| m.is_agent_visible() && m.as_concat_text() == "from the phone")
            .expect("the last message is kept");
        assert!(kept.metadata.from_device);
    }

    #[tokio::test]
    async fn test_keeps_tool_request() {
        let response_message = Message::assistant().with_text("<mock summary>");
        let provider = MockProvider::new(response_message, 1);
        let basic_conversation = vec![
            Message::user().with_text("read hello.txt"),
            Message::assistant()
                .with_tool_request("tool_0", Ok(CallToolRequestParams::new("read_file"))),
            Message::user().with_tool_response(
                "tool_0",
                Ok(rmcp::model::CallToolResult::success(vec![
                    RawContent::text("hello, world").no_annotation(),
                ])),
            ),
        ];

        let conversation = Conversation::new_unvalidated(basic_conversation);
        let (compacted_conversation, _usage) =
            compact_messages(&provider, "test-session-id", &conversation, false)
                .await
                .unwrap();

        let agent_conversation = compacted_conversation.agent_visible_messages();

        let _ = Conversation::new(agent_conversation)
            .expect("compaction should produce a valid conversation");
    }

    #[tokio::test]
    async fn context_overflow_retries_with_smaller_real_prompts_and_preserves_code_and_user_state()
    {
        let probe = CompactionProbe::retrying(4);
        let mut messages = vec![Message::user().with_text("Initial user request")];
        messages.push(
            Message::assistant()
                .with_tool_request(
                    "write-call",
                    Ok(CallToolRequestParams::new("developer__write")),
                )
                .with_id("write-call"),
        );
        messages.push(
            Message::user()
                .with_tool_response(
                    "write-call",
                    Ok(CallToolResult::success(vec![RawContent::text(
                        "const preservedSource = 'do not compact me';",
                    )
                    .no_annotation()])),
                )
                .with_id("write-result"),
        );
        let original_write_request_content = messages[1].content.clone();
        let original_write_response_content = messages[2].content.clone();
        for i in 0..10 {
            messages.push(Message::assistant().with_tool_request(
                format!("log-call-{i}"),
                Ok(CallToolRequestParams::new("developer__shell")),
            ));
            messages.push(Message::user().with_tool_response(
                format!("log-call-{i}"),
                Ok(CallToolResult::success(vec![RawContent::text(format!(
                    "transient-log-{i}: {}",
                    "x".repeat(512)
                ))
                .no_annotation()])),
            ));
        }
        let unresolved = "UNRESOLVED USER REQUIREMENT: do not remove the compatibility path until its test passes.";
        messages.push(Message::user().with_text(unresolved));
        let conversation = Conversation::new_unvalidated(messages);

        let (compacted, _) =
            compact_messages_accounted("test-session-id", &conversation, false, &probe)
                .await
                .unwrap();

        let prompts = probe.prompts.lock().unwrap();
        assert_eq!(prompts.len(), 5, "four typed context errors then success");
        let lengths = prompts.iter().map(String::len).collect::<Vec<_>>();
        assert!(
            lengths.windows(2).all(|pair| pair[0] > pair[1]),
            "each retry must send a smaller actually formatted prompt: {lengths:?}"
        );
        assert!(prompts[0].contains("transient-log-0"));
        assert!(!prompts[4].contains("transient-log-0"));
        assert!(
            prompts
                .iter()
                .all(|prompt| !prompt.contains("preservedSource")),
            "code-bearing tool output is routed around lossy summarization"
        );
        drop(prompts);

        let visible = compacted.agent_visible_messages();
        let retained_write_request = visible
            .iter()
            .flat_map(|message| &message.content)
            .find(|part| matches!(part, MessageContent::ToolRequest(request) if request.id == "write-call"))
            .expect("the original code tool request remains in the live context");
        assert_eq!(retained_write_request, &original_write_request_content[0]);
        let retained_write_response = visible
            .iter()
            .flat_map(|message| &message.content)
            .find(|part| matches!(part, MessageContent::ToolResponse(response) if response.id == "write-call"))
            .expect("the paired code tool response remains in the live context");
        assert_eq!(retained_write_response, &original_write_response_content[0]);
        assert!(
            visible
                .iter()
                .any(|message| message.content.iter().any(|part| matches!(
                    part,
                    MessageContent::Text(text) if text.text == unresolved
                ))),
            "the unresolved latest user message is preserved verbatim"
        );
    }

    #[tokio::test]
    async fn non_context_compaction_error_is_not_retried_or_retyped() {
        let probe = CompactionProbe::non_context_failure();
        let messages = vec![Message::user().with_text("small conversation")];
        let error = do_compact(&messages, &probe).await.unwrap_err();
        assert_eq!(probe.calls.load(Ordering::SeqCst), 1);
        assert!(matches!(
            error.downcast_ref::<ProviderError>(),
            Some(ProviderError::NetworkError(message)) if message == "probe network failure"
        ));
    }

    #[tokio::test]
    async fn compaction_persists_only_portable_text_after_accounting_raw_response() {
        let completion = FixedSummaryCompletion {
            response: Message::assistant()
                .with_thinking("private provider reasoning", "sig")
                .with_text("Portable summary text")
                .with_text("\nAdditional retained summary text")
                .with_redacted_thinking("provider signature")
                .with_tool_request(
                    "provider-tool-call",
                    Ok(CallToolRequestParams::new("read_file")),
                )
                .with_tool_response(
                    "provider-tool-call",
                    Ok(CallToolResult::success(vec![RawContent::text(
                        "tool result must not become summary text",
                    )
                    .no_annotation()])),
                ),
            usage: Usage::new(Some(101), Some(37), Some(138)),
        };
        let original = Conversation::new_unvalidated(vec![
            Message::user().with_text("Original context remains available to the user"),
            Message::assistant().with_text("Prior assistant response"),
        ]);
        let original_messages = original.messages().clone();

        let (compacted, usage) =
            compact_messages_accounted("test-session", &original, false, &completion)
                .await
                .unwrap();

        assert_eq!(original.messages(), &original_messages);
        assert_eq!(usage.usage.input_tokens, Some(101));
        assert_eq!(usage.usage.output_tokens, Some(37));
        let summary = compacted
            .agent_visible_messages()
            .into_iter()
            .find(|message| {
                message
                    .content
                    .iter()
                    .any(|part| matches!(part, MessageContent::Text(text) if text.text == "Portable summary text"))
            })
            .expect("sanitized summary is in the compacted agent context");
        assert_eq!(summary.role, Role::User);
        assert_eq!(summary.content.len(), 2);
        assert!(
            matches!(&summary.content[0], MessageContent::Text(text) if text.text == "Portable summary text")
        );
        assert!(
            matches!(&summary.content[1], MessageContent::Text(text) if text.text == "\nAdditional retained summary text")
        );
    }

    #[tokio::test]
    async fn empty_or_non_text_compaction_output_fails_without_changing_context() {
        let invalid_responses = [
            Message::assistant(),
            Message::assistant().with_text(" \n\t "),
            Message::assistant().with_thinking("reasoning only", "sig"),
            Message::assistant().with_redacted_thinking("redacted-only"),
            Message::assistant().with_tool_request(
                "provider-tool-call",
                Ok(CallToolRequestParams::new("read_file")),
            ),
            Message::assistant().with_tool_response(
                "provider-tool-call",
                Ok(CallToolResult::success(vec![RawContent::text(
                    "non-text result only",
                )
                .no_annotation()])),
            ),
        ];

        for response in invalid_responses {
            let completion = FixedSummaryCompletion {
                response,
                usage: Usage::new(Some(13), Some(2), Some(15)),
            };
            let original = Conversation::new_unvalidated(vec![
                Message::user().with_text("Do not lose this original context"),
                Message::assistant().with_text("Existing assistant answer"),
            ]);
            let before = original.messages().clone();

            let error = compact_messages_accounted("test-session", &original, false, &completion)
                .await
                .expect_err("a compaction summary without meaningful text must fail closed");

            assert!(
                error.to_string().contains("no usable text summary"),
                "unexpected error: {error:#}"
            );
            assert_eq!(original.messages(), &before);
        }
    }

    #[tokio::test]
    async fn context_overflow_stops_after_five_progressively_smaller_attempts() {
        let probe = CompactionProbe::retrying(usize::MAX);
        let mut messages = vec![Message::user().with_text("start")];
        for i in 0..10 {
            messages.push(Message::assistant().with_tool_request(
                format!("tool-{i}"),
                Ok(CallToolRequestParams::new("read_file")),
            ));
            messages.push(Message::user().with_tool_response(
                format!("tool-{i}"),
                Ok(CallToolResult::success(vec![
                    RawContent::text(format!("response-{i}: {}", "y".repeat(128))).no_annotation(),
                ])),
            ));
        }

        let error = do_compact(&messages, &probe).await.unwrap_err();
        assert_eq!(probe.calls.load(Ordering::SeqCst), 5);
        assert!(matches!(
            error.downcast_ref::<ProviderError>(),
            Some(ProviderError::ContextLengthExceeded(_))
        ));
        let prompts = probe.prompts.lock().unwrap();
        assert_eq!(prompts.len(), 5);
        let lengths = prompts.iter().map(String::len).collect::<Vec<_>>();
        assert!(
            lengths.windows(2).all(|pair| pair[0] > pair[1]),
            "all five bounded levels should shrink the actual prompt: {lengths:?}"
        );
    }

    #[test]
    fn test_compute_tool_call_cutoff_scales_with_context() {
        // Default threshold (0.8)
        assert_eq!(compute_tool_call_cutoff(128_000, 0.8), 15); // 102K effective
        assert_eq!(compute_tool_call_cutoff(200_000, 0.8), 24); // 160K effective
        assert_eq!(compute_tool_call_cutoff(1_000_000, 0.8), 120); // 800K effective
                                                                   // Clamp at minimum
        assert_eq!(compute_tool_call_cutoff(50_000, 0.8), 10);
        assert_eq!(compute_tool_call_cutoff(10_000, 0.8), 10);
        // Clamp at maximum (500)
        assert_eq!(compute_tool_call_cutoff(10_000_000, 0.8), 500);
        // Lower compaction threshold means earlier summarization
        assert_eq!(compute_tool_call_cutoff(200_000, 0.3), 10); // 60K effective
        assert_eq!(compute_tool_call_cutoff(1_000_000, 0.5), 75); // 500K effective
                                                                  // Invalid threshold falls back to default 0.8
        assert_eq!(compute_tool_call_cutoff(200_000, 0.0), 24); // falls back to 0.8
        assert_eq!(compute_tool_call_cutoff(200_000, -1.0), 24); // falls back to 0.8
    }

    #[test]
    fn test_tool_ids_to_summarize_triggers_at_cutoff_plus_batch() {
        // cutoff=5, so we need >5+10=15 to trigger. 15 exactly should NOT trigger.
        let mut messages = vec![Message::user().with_text("hello")];
        for i in 0..15 {
            messages.extend(create_tool_pair(
                &format!("call{}", i),
                &format!("resp{}", i),
                "read_file",
                "content",
            ));
        }
        let conversation = Conversation::new_unvalidated(messages);
        let result = tool_ids_to_summarize(&conversation, 5, 0);
        assert!(result.is_empty(), "Exactly cutoff+batch should not trigger");

        // 16 tool calls: now exceeds cutoff+10, should return a batch of 10
        let mut messages = vec![Message::user().with_text("hello")];
        for i in 0..16 {
            messages.extend(create_tool_pair(
                &format!("call{}", i),
                &format!("resp{}", i),
                "read_file",
                "content",
            ));
        }
        let conversation = Conversation::new_unvalidated(messages);
        let result = tool_ids_to_summarize(&conversation, 5, 0);
        assert_eq!(result.len(), TOOLCALL_SUMMARIZATION_BATCH_SIZE);
        assert_eq!(result[0], "call0");
        assert_eq!(result[9], "call9");
    }

    #[test]
    fn test_tool_ids_to_summarize_protects_current_turn() {
        // 20 tool pairs, cutoff=2 → 20 > 12, would normally trigger
        let mut messages = vec![Message::user().with_text("hello")];
        for i in 0..20 {
            messages.extend(create_tool_pair(
                &format!("call{}", i),
                &format!("resp{}", i),
                "read_file",
                "content",
            ));
        }
        let conversation = Conversation::new_unvalidated(messages);

        // No protection: 20 eligible, 20 > 12 → batch of 10
        let result = tool_ids_to_summarize(&conversation, 2, 0);
        assert_eq!(result.len(), TOOLCALL_SUMMARIZATION_BATCH_SIZE);

        // Protect last 8: 12 eligible, 12 <= 12 → nothing
        let result = tool_ids_to_summarize(&conversation, 2, 8);
        assert!(
            result.is_empty(),
            "Should not summarize when protected count leaves eligible <= cutoff + batch"
        );

        // Protect last 7: 13 eligible, 13 > 12 → batch of 10
        let result = tool_ids_to_summarize(&conversation, 2, 7);
        assert_eq!(result.len(), TOOLCALL_SUMMARIZATION_BATCH_SIZE);
        assert_eq!(result[0], "call0");
    }

    // ── Code-safe compaction ─────────────────────────────────────────────

    /// LOAD-BEARING: a trajectory carrying a diff (an `edit` tool call's
    /// before/after) survives compaction BYTE-IDENTICAL, while a bulky
    /// priority-0.0 shell log is summarized away. Lossy summarization of code
    /// silently corrupts identifiers/whitespace (arXiv 2506.00307); this proves
    /// the summarizer can never touch a diff.
    #[tokio::test]
    async fn code_and_diffs_survive_compaction_byte_identical() {
        let before = "fn add(a: i32, b: i32) -> i32 {\n    a - b // BUG\n}";
        let after = "fn add(a: i32, b: i32) -> i32 {\n    a + b\n}";
        let expected_args = object!({
            "path": "/repo/src/math.rs",
            "before": before,
            "after": after,
        });

        let convo = vec![
            Message::user().with_text("fix the add bug"),
            // The diff: an `edit` tool call whose args carry the code verbatim.
            Message::assistant()
                .with_tool_request(
                    "edit1",
                    Ok(CallToolRequestParams::new("developer__edit".to_string())
                        .with_arguments(expected_args.clone())),
                )
                .with_id("edit1"),
            Message::user()
                .with_tool_response(
                    "edit1",
                    Ok(CallToolResult::success(vec![Content::text(
                        "Edited /repo/src/math.rs (3 lines -> 3 lines)",
                    )
                    .with_priority(0.0)])),
                )
                .with_id("edit1_resp"),
            // A bulky low-value shell log (priority 0.0) — must be summarized away.
            Message::assistant()
                .with_tool_request(
                    "sh1",
                    Ok(CallToolRequestParams::new("developer__shell".to_string())),
                )
                .with_id("sh1"),
            Message::user()
                .with_tool_response(
                    "sh1",
                    Ok(CallToolResult::success(vec![Content::text(
                        "SHELL_LOG_MARKER: 4000 lines of cargo build output ...",
                    )
                    .with_priority(0.0)])),
                )
                .with_id("sh1_resp"),
        ];

        let provider = MockProvider::new(Message::assistant().with_text("<mock summary>"), 100_000);
        let (compacted, _usage) = compact_messages(
            &provider,
            "test-session-id",
            &Conversation::new_unvalidated(convo),
            false,
        )
        .await
        .unwrap();

        let agent_msgs = compacted.agent_visible_messages();

        // The edit tool call — and thus the diff — survives byte-identical.
        let recovered = agent_msgs
            .iter()
            .flat_map(|m| &m.content)
            .find_map(|c| match c {
                MessageContent::ToolRequest(req) => match req.tool_call.as_ref() {
                    Ok(call) if unprefixed_tool_name(&call.name) == "edit" => Some(call.clone()),
                    _ => None,
                },
                _ => None,
            })
            .expect("the edit tool call must survive compaction verbatim");
        assert_eq!(
            recovered.arguments,
            Some(expected_args),
            "the diff (edit before/after) must survive BYTE-IDENTICAL"
        );

        // The summary replaced the prose/logs; the bulky shell log is gone.
        let agent_text = agent_msgs
            .iter()
            .map(format_message_for_compacting)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            agent_text.contains("<mock summary>"),
            "the non-code summary must be present"
        );
        assert!(
            !agent_text.contains("SHELL_LOG_MARKER"),
            "the priority-0.0 shell log must be summarized away, not preserved verbatim"
        );
    }

    /// `filter_tool_responses` evicts the lowest-priority responses first:
    /// search/shell output stamped `with_priority(0.0)` goes before untagged
    /// (`None`, higher) responses, consuming the priority tags for ordering.
    #[test]
    fn filter_tool_responses_evicts_lowest_priority_first() {
        let response = |id: &str, text: &str, priority: Option<f32>| {
            let content = match priority {
                Some(p) => Content::text(text).with_priority(p),
                None => RawContent::text(text).no_annotation(),
            };
            Message::user()
                .with_tool_response(id, Ok(CallToolResult::success(vec![content])))
                .with_id(id)
        };

        // One 0.0 response between two untagged (None) ones; removing one must
        // drop the 0.0 log, never the untagged responses.
        let msgs = vec![
            response("a", "KEEP_A", None),
            response("b", "LOW_LOG", Some(0.0)),
            response("c", "KEEP_C", None),
        ];
        let kept: Vec<String> = filter_tool_responses(&msgs, 1) // num_to_remove = 1
            .into_iter()
            .map(format_message_for_compacting)
            .collect();
        assert_eq!(kept.len(), 2);
        assert!(kept.iter().any(|t| t.contains("KEEP_A")));
        assert!(kept.iter().any(|t| t.contains("KEEP_C")));
        assert!(
            !kept.iter().any(|t| t.contains("LOW_LOG")),
            "the priority-0.0 response must be evicted before untagged ones"
        );

        // Two 0.0 responses and one untagged; removing two drops BOTH logs and
        // keeps the higher-priority untagged response.
        let msgs = vec![
            response("a", "KEEP_HI", None),
            response("b", "LOW_1", Some(0.0)),
            response("c", "LOW_2", Some(0.0)),
        ];
        let kept: Vec<String> = filter_tool_responses(&msgs, 67) // num_to_remove = 2
            .into_iter()
            .map(format_message_for_compacting)
            .collect();
        assert_eq!(kept.len(), 1);
        assert!(
            kept[0].contains("KEEP_HI"),
            "both priority-0.0 logs evict before the untagged response"
        );
    }

    /// The code/diff classifier keys on the (unprefixed) tool name: file
    /// read/write/edit tools are code-bearing; shell/search are not.
    #[test]
    fn code_bearing_classifier_matches_file_tools_and_ignores_logs() {
        assert_eq!(unprefixed_tool_name("developer__edit"), "edit");
        assert_eq!(unprefixed_tool_name("edit"), "edit");
        assert_eq!(unprefixed_tool_name("a__b__write"), "write");

        assert!(is_code_bearing_tool("edit"));
        assert!(is_code_bearing_tool("developer__write"));
        assert!(is_code_bearing_tool("file_read"));
        assert!(!is_code_bearing_tool("shell"));
        assert!(!is_code_bearing_tool("search"));
        assert!(!is_code_bearing_tool("read_file")); // not one of our read names

        let ids = code_bearing_tool_ids(&[
            Message::assistant().with_tool_request(
                "e",
                Ok(CallToolRequestParams::new("developer__edit".to_string())),
            ),
            Message::assistant().with_tool_request(
                "s",
                Ok(CallToolRequestParams::new("developer__shell".to_string())),
            ),
        ]);
        assert!(ids.contains("e"));
        assert!(!ids.contains("s"));

        // A response is code-bearing iff it answers a code-bearing request.
        let edit_resp = Message::user().with_tool_response(
            "e",
            Ok(CallToolResult::success(vec![
                Content::text("ok").with_priority(0.0)
            ])),
        );
        assert!(is_code_bearing_message(&edit_resp, &ids));
        let shell_resp = Message::user().with_tool_response(
            "s",
            Ok(CallToolResult::success(vec![
                Content::text("log").with_priority(0.0)
            ])),
        );
        assert!(!is_code_bearing_message(&shell_resp, &ids));
    }

    #[test]
    fn force_compaction_knob_parsing() {
        let p = |v: &str| parse_force_compaction_after_turns(Some(v.to_string()));
        assert_eq!(parse_force_compaction_after_turns(None), None);
        assert_eq!(p(""), None);
        assert_eq!(p("0"), None);
        assert_eq!(p("-3"), None);
        assert_eq!(p("soon"), None);
        assert_eq!(p(" 4 "), Some(4));
    }

    #[test]
    fn force_compaction_triggers_once_at_n() {
        let mut done = false;
        // Off: never.
        for turn in 1..=10 {
            assert!(!force_compaction_due(None, turn, &mut done));
        }
        assert!(!done);
        // On at 3: not before, once at 3, never again.
        let fired: Vec<u32> = (1..=8)
            .filter(|turn| force_compaction_due(Some(3), *turn, &mut done))
            .collect();
        assert_eq!(fired, vec![3]);
        // A re-entered turn 3 does not fire again.
        assert!(!force_compaction_due(Some(3), 3, &mut done));
    }
}
