//! Observation masking: old tool-result bodies are replaced with a short
//! placeholder in the conversation SENT to the model. The stored transcript is
//! never touched.
//!
//! Evidence: JetBrains, "The Complexity Trap" (arXiv 2508.21433) — replacing
//! observations older than the last 10 turns with a placeholder cut SWE-agent's
//! cost per instance ~52-56% at equal or better solve rate, and beat LLM
//! summarisation.
//!
//! Why masking moves in FIXED BLOCKS, not a sliding window. Every provider we
//! use caches an exact prefix at ~0.1x the input price. Masking rewrites an old
//! message, so the prefix breaks at the first newly-masked result and everything
//! after it is re-billed at full price (1.25x on an Anthropic cache write). A
//! window that slides by one turn every turn therefore breaks the cache EVERY
//! turn. Replayed against this machine's 25 longest sessions since 2026-09-10
//! (research_notes/Cheap coding harness on Mac minis/context_cost_measurement.md),
//! with the prefix cache working, a sliding window of 10 cost +67% vs no masking,
//! while a block of 10 (the boundary advances only every 10 turns) came out
//! slightly cheaper (-1.5%) and cut the tokens sent by 9%. The boundary here is
//! a pure function of the conversation, so between advances the masked
//! conversation is byte-identical turn to turn.
//!
//! A block only advances when it PAYS, and masking and the tool-pair summaries
//! are ONE rewrite event. Moving the boundary, or swapping a batch of tool pairs
//! for summaries, re-bills everything after the first change
//! (`rewrite_chars`) at the cache-write price, while the bytes they remove
//! (`masked_chars` + `summary_saved_chars`) save a cached read on each of the
//! next `payback_calls` calls. Session 20261019_6 (TOKEN_AUDIT_20261020.md)
//! advanced twice on small tool results, re-writing 5.7k and 14.7k tokens to
//! save ~0 and ~1.2k per call, and swapped summaries between boundaries for
//! 23k each. [`rewrite_decision`] is the one pure test, with the write penalty of
//! [`DEFAULT_OBS_MASK_WRITE_PENALTY`] (1.25 write / 0.1 cached read, the
//! Anthropic ratio) and [`DEFAULT_OBS_MASK_PAYBACK_CALLS`] calls of payback.
//! All sizes are JSON bytes of the message content, and per-turn host context
//! (MOIM) is not counted: it is not in the stored history, so it must not tip
//! a borderline block.
//!
//! The boundary in force for a session is [`SessionRewrite`], recorded in
//! memory when an event is decided. The agent triggers on STATE, not on the
//! edge: an event is due while the conversation's raw block is past the last
//! block already decided, so a crossing that landed on a cancelled iteration is
//! decided on the next one. A hard fallback ([`fallback_due`]) fires the event
//! regardless of payoff when the history is big enough that a rewrite is
//! cheaper than compaction, so summaries are never starved. With no recorded
//! state (a new session, or after a restart) the boundary is the pure fold
//! [`default_boundary`] of the conversation, which judges each block on masking
//! alone and on the conversation as it stood when the block was reached.
//!
//! The decision reads `repeatable`, which the agent refreshes mid-reply, for
//! both the old and new view; a tool that becomes read-only retroactively
//! changes which old results count as maskable. That was already true of masking.
//!
//! What is masked: only the results of tools that declare themselves read-only
//! (see [`repeatable_tools`]). The model can get such a result back, as of now,
//! by calling the tool again, at no cost beyond the call. Anything else can be
//! the only record of work that cannot be repeated for free, such as a
//! delegated worker's report, a job id, or the output of a command that changed
//! state. Those results stay in full however old they are. The replay above
//! masked every tool, so it overstates what this saves.
//!
//! Pairing: a masked result keeps its `ToolResponse` item and its id, and only
//! its content is swapped for one text item, so every provider format still sees
//! each tool call answered exactly once, in place.

use crate::conversation::message::{Message, MessageContent, ToolResponse};
use crate::cost_router::cache::is_turn_context_text;
use rmcp::model::{CallToolResult, Content, Role, Tool};
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};

/// Config key (and env var) for the number of recent model turns whose tool
/// results are always sent in full. `0` disables masking.
pub const OBS_MASK_TURNS_KEY: &str = "PERMAGENT_OBS_MASK_TURNS";

/// Default window, from the Complexity Trap's M=10.
pub const DEFAULT_OBS_MASK_TURNS: usize = 10;

/// Config key for the cache write penalty, in read-equivalents: what re-writing
/// a byte of prefix costs relative to what one cached read of it saves.
pub const OBS_MASK_WRITE_PENALTY_KEY: &str = "obs_mask_write_penalty";

/// Anthropic's ratio: a cache write is billed at 1.25x the input price, a
/// cached read at 0.1x, so a rewritten byte costs 12.5 reads of it.
pub const DEFAULT_OBS_MASK_WRITE_PENALTY: f64 = 12.5;

/// Config key for the number of calls a removed byte is assumed to keep saving.
pub const OBS_MASK_PAYBACK_CALLS_KEY: &str = "obs_mask_payback_calls";

/// Default payback horizon, the masking window.
pub const DEFAULT_OBS_MASK_PAYBACK_CALLS: usize = 10;

/// The fallback fires when visible tool calls exceed the summarisation cutoff
/// by this much (two summarisation batches of 10).
pub const FALLBACK_EXTRA_TOOL_CALLS: usize = 20;

/// The fallback fires when the history is past this share of the compaction
/// threshold.
pub const FALLBACK_CONTEXT_SHARE: f64 = 0.6;

/// Results shorter than this are sent in full: the placeholder would save
/// almost nothing and the short result (an exit code, a one-line error) is
/// often the failure signal the model needs to keep seeing.
pub const MIN_MASKABLE_CHARS: usize = 400;

/// The configured window: `PERMAGENT_OBS_MASK_TURNS` from config/env, else
/// [`DEFAULT_OBS_MASK_TURNS`]. `0` disables masking.
pub fn configured_keep_turns() -> usize {
    crate::config::Config::global()
        .get_param::<usize>(OBS_MASK_TURNS_KEY)
        .unwrap_or(DEFAULT_OBS_MASK_TURNS)
}

/// The two numbers of the payoff test.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MaskEconomics {
    /// Read-equivalents one rewritten byte costs.
    pub write_penalty: f64,
    /// Calls a removed byte keeps saving.
    pub payback_calls: usize,
}

impl Default for MaskEconomics {
    fn default() -> Self {
        Self {
            write_penalty: DEFAULT_OBS_MASK_WRITE_PENALTY,
            payback_calls: DEFAULT_OBS_MASK_PAYBACK_CALLS,
        }
    }
}

/// The configured economics: `obs_mask_write_penalty` and
/// `obs_mask_payback_calls` from config/env, else the defaults. A negative or
/// non-finite penalty is ignored.
pub fn configured_economics() -> MaskEconomics {
    let config = crate::config::Config::global();
    MaskEconomics {
        write_penalty: config
            .get_param::<f64>(OBS_MASK_WRITE_PENALTY_KEY)
            .ok()
            .filter(|penalty| penalty.is_finite() && *penalty >= 0.0)
            .unwrap_or(DEFAULT_OBS_MASK_WRITE_PENALTY),
        payback_calls: config
            .get_param::<usize>(OBS_MASK_PAYBACK_CALLS_KEY)
            .unwrap_or(DEFAULT_OBS_MASK_PAYBACK_CALLS),
    }
}

/// The raw block boundary: the number of oldest model turns whose tool results
/// are masked, given `model_turns` in the conversation and a window of
/// `keep_turns`, before the payback test in [`rewrite_decision`].
///
/// Advances in blocks of `keep_turns`: with 10, turns 0-19 mask nothing, 20-29
/// mask the first 10, 30-39 the first 20, and so on. So between 10 and 19 of
/// the most recent turns are always in full, and the masked prefix changes only
/// once every `keep_turns` turns.
pub fn mask_boundary(model_turns: usize, keep_turns: usize) -> usize {
    if keep_turns == 0 || model_turns < 2 * keep_turns {
        return 0;
    }
    ((model_turns - keep_turns) / keep_turns) * keep_turns
}

/// The tools whose results may be masked: those that declare themselves
/// read-only (`readOnlyHint: true`), by name as the model calls them.
///
/// Calling a read-only tool again has no side effects, so the model can always
/// get a masked result back (as of now), which is what the [`placeholder`]
/// tells it. Every other tool keeps its results in full. A delegated worker's
/// report, a job id or the output of a command that changed something may be
/// the only record the model has, and running the call again would repeat its
/// side effects and its cost. A tool with no annotation counts as NOT
/// read-only, which is the MCP spec's default for `readOnlyHint`.
pub fn repeatable_tools<'a>(tools: impl IntoIterator<Item = &'a Tool>) -> HashSet<&'a str> {
    tools
        .into_iter()
        .filter(|tool| {
            tool.annotations
                .as_ref()
                .and_then(|annotations| annotations.read_only_hint)
                == Some(true)
        })
        .map(|tool| &*tool.name)
        .collect()
}

/// The placeholder that replaces a masked result. Deterministic (no clock, no
/// counters that change later) so a masked message is byte-identical on every
/// later turn.
///
/// Only a read-only tool's results are ever masked ([`repeatable_tools`]), so
/// the placeholder can tell the model that calling it again is safe.
pub fn placeholder(tool_name: &str, omitted_chars: usize, keep_turns: usize) -> String {
    format!(
        "[observation masked: output of `{tool_name}` ({omitted_chars} chars) omitted from \
         context because it is older than the last {keep_turns} turns. The tool is \
         read-only: call it again if you need this output.]"
    )
}

/// Size of a tool result's content in characters (text and embedded-resource
/// text; any other content by its serialized size).
fn result_chars(result: &CallToolResult) -> usize {
    result
        .content
        .iter()
        .map(|c| {
            if let Some(t) = c.as_text() {
                t.text.chars().count()
            } else {
                serde_json::to_string(c).map(|s| s.len()).unwrap_or(0)
            }
        })
        .sum()
}

/// True for a user message holding tool results and nothing else — what the
/// agent persists for each answered call.
fn is_tool_results_only(message: &Message) -> bool {
    message.role == Role::User
        && !message.content.is_empty()
        && message
            .content
            .iter()
            .all(|c| matches!(c, MessageContent::ToolResponse(_)))
}

/// True for an assistant message shaped like one of the agent's per-call
/// splits of a model response: tool requests plus, at most, the reasoning the
/// agent clones onto each. A response's text only ever rides on its first
/// message, so an assistant message with text always starts a new turn.
fn is_split_call_shape(message: &Message) -> bool {
    message.role == Role::Assistant
        && message.is_tool_call()
        && message.content.iter().all(|c| {
            matches!(
                c,
                MessageContent::ToolRequest(_)
                    | MessageContent::Thinking(_)
                    | MessageContent::RedactedThinking(_)
            )
        })
}

/// The model turn each message belongs to (`None` before the first assistant
/// message), and how many model turns the conversation holds.
///
/// The agent persists ONE model response that made N tool calls as N
/// `assistant(call) → user(result)` pairs (the per-request loop after tool
/// execution in `agent.rs`), and nothing merges them back: they alternate with
/// "tool"-role user messages. An assistant message continues the previous
/// model turn when all of these hold:
///
/// - only tool-result messages sit between it and the previous assistant
///   message (no user text, no nudge — the loop never left the response),
/// - it is split-shaped ([`is_split_call_shape`]), and
/// - its result message carries the same `created` stamp as the previous
///   pair's results. The agent creates every result message of one response
///   together, in one pass before any tool runs; the next response's results
///   are created only once that response has arrived.
///
/// `created` has one-second resolution, so two separate responses that both
/// arrive within the same second read as one turn. That errs toward masking
/// LESS, never more. Grouping depends only on a message, what precedes it and
/// its own result, so appending turns never regroups earlier messages and the
/// masked prefix stays byte-stable between block advances.
pub(crate) fn model_turns(messages: &[Message]) -> (Vec<Option<usize>>, usize) {
    let mut turn_of = Vec::with_capacity(messages.len());
    let mut turns = 0usize;
    // `created` of the tool results since the last assistant message, kept only
    // while nothing but tool results has followed that message.
    let mut results_created: Option<i64> = None;
    for (i, message) in messages.iter().enumerate() {
        if message.role == Role::Assistant {
            let own_results_created = messages
                .get(i + 1)
                .filter(|next| is_tool_results_only(next))
                .map(|next| next.created);
            let continues = results_created.is_some()
                && is_split_call_shape(message)
                && own_results_created == results_created;
            if !continues {
                turns += 1;
            }
            results_created = None;
            turn_of.push(Some(turns - 1));
            continue;
        }
        if is_tool_results_only(message) {
            // The first result message after an assistant message sets the
            // stamp; a later one in the same run must agree with it.
            let previous_assistant = i > 0 && messages[i - 1].role == Role::Assistant;
            results_created = match results_created {
                None if previous_assistant => Some(message.created),
                Some(created) if created == message.created => Some(created),
                _ => None,
            };
        } else {
            results_created = None;
        }
        turn_of.push(turns.checked_sub(1));
    }
    (turn_of, turns)
}

/// The conversation as the model sees it before masking: agent-visible
/// messages only, each reduced to its agent-visible content.
pub fn model_view(messages: &[Message]) -> Vec<Message> {
    messages
        .iter()
        .filter(|m| m.is_agent_visible())
        .map(|m| m.agent_visible_content())
        .collect()
}

/// Why [`rewrite_decision`] did or did not advance the boundary.
pub mod reason {
    /// No new block was reached since the last decision, and nothing forced one.
    pub const NO_BLOCK_REACHED: &str = "no_block_reached";
    /// The event changes nothing the model is sent: nothing to mask or swap.
    pub const NOTHING_TO_MASK: &str = "nothing_to_mask";
    /// Masked plus swapped bytes pay back the rewrite within the horizon.
    pub const PAYS: &str = "pays";
    /// The rewrite costs more than the event saves: keep the previous request.
    pub const DOES_NOT_PAY: &str = "does_not_pay";
    /// The history is big enough that a rewrite is cheaper than compaction.
    pub const FALLBACK: &str = "fallback";
}

/// What the session has decided so far, in the numbering of the conversation
/// the next request is built from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SessionRewrite {
    /// The last raw block (see [`mask_boundary`]) an event was decided for,
    /// whether or not it advanced.
    pub last_block: usize,
    /// The number of oldest model turns masked in what is sent.
    pub mask_boundary: usize,
}

/// What happened at an event, for telemetry (T7) and for gating the tool-pair
/// summaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RewriteDecision {
    /// The event fires: the boundary moves and the summaries are applied.
    pub advanced: bool,
    /// JSON bytes the newly masked results remove from the request.
    pub masked_chars: usize,
    /// JSON bytes the summary swap removes (originals minus summaries).
    pub summary_saved_chars: usize,
    /// JSON bytes of the new request from the first change to the end (masked
    /// bodies removed), which the rewrite re-bills at the cache-write price.
    pub rewrite_chars: usize,
    /// One of the [`reason`] constants.
    pub reason: &'static str,
    /// The state to record for the session after this decision.
    pub state: SessionRewrite,
}

static SESSION_REWRITES: OnceLock<Mutex<HashMap<String, SessionRewrite>>> = OnceLock::new();

/// The recorded state of a session, if any decision has been recorded.
pub fn session_rewrite(session_id: &str) -> Option<SessionRewrite> {
    SESSION_REWRITES
        .get_or_init(Default::default)
        .lock()
        .ok()
        .and_then(|map| map.get(session_id).copied())
}

/// Record a session's state. Kept in memory only: after a restart the state is
/// rebuilt from the conversation ([`initial_rewrite_state`]).
pub fn record_session_rewrite(session_id: &str, state: SessionRewrite) {
    if let Ok(mut map) = SESSION_REWRITES.get_or_init(Default::default).lock() {
        map.insert(session_id.to_string(), state);
    }
}

/// Size of one content item in JSON bytes. Per-turn host context (MOIM) counts
/// nothing: it never reaches the stored history, so it must not move a block.
fn content_chars(content: &MessageContent) -> usize {
    if let MessageContent::Text(text) = content {
        if is_turn_context_text(&text.text) {
            return 0;
        }
    }
    serde_json::to_string(content).map(|s| s.len()).unwrap_or(0)
}

/// Size of a whole message, the unit every size in a decision is counted in.
fn message_chars(message: &Message) -> usize {
    message.content.iter().map(content_chars).sum()
}

/// Call id -> tool name, for every request in the conversation.
fn tool_names(messages: &[Message]) -> HashMap<&str, &str> {
    let mut tool_names: HashMap<&str, &str> = HashMap::new();
    for message in messages.iter().filter(|m| m.role == Role::Assistant) {
        for content in &message.content {
            if let MessageContent::ToolRequest(request) = content {
                if let Ok(call) = &request.tool_call {
                    tool_names.insert(request.id.as_str(), &*call.name);
                }
            }
        }
    }
    tool_names
}

/// The tool name and size of a result that masking replaces, or `None` when it
/// is kept: an `Err`, a short result, a call whose tool is unknown, and a tool
/// that is not read-only.
fn maskable_result<'a>(
    response: &ToolResponse,
    tool_names: &HashMap<&'a str, &'a str>,
    repeatable: &HashSet<&str>,
) -> Option<(&'a str, usize)> {
    let result = response.tool_result.as_ref().ok()?;
    let chars = result_chars(result);
    if chars < MIN_MASKABLE_CHARS {
        return None;
    }
    // Only a read-only tool's output can be had again for free.
    let name = tool_names.get(response.id.as_str()).copied()?;
    repeatable.contains(name).then_some((name, chars))
}

/// What replaces a masked result: one text item, the error flag kept.
fn masked_result(
    name: &str,
    chars: usize,
    keep_turns: usize,
    result: &CallToolResult,
) -> CallToolResult {
    let mut replacement =
        CallToolResult::success(vec![Content::text(placeholder(name, chars, keep_turns))]);
    replacement.is_error = result.is_error;
    replacement
}

/// JSON bytes the message loses when its maskable results are masked, or `None`
/// when it has none. Results whose call id is in `skip` are already masked in
/// what was sent and do not count.
fn message_saving(
    message: &Message,
    tool_names: &HashMap<&str, &str>,
    repeatable: &HashSet<&str>,
    keep_turns: usize,
    skip: Option<&HashSet<&str>>,
) -> Option<usize> {
    let mut total = 0usize;
    let mut any = false;
    for content in &message.content {
        let MessageContent::ToolResponse(response) = content else {
            continue;
        };
        if skip.is_some_and(|ids| ids.contains(response.id.as_str())) {
            continue;
        }
        let Some((name, chars)) = maskable_result(response, tool_names, repeatable) else {
            continue;
        };
        let Ok(result) = &response.tool_result else {
            continue;
        };
        let before = serde_json::to_string(result).map(|s| s.len()).unwrap_or(0);
        let after = serde_json::to_string(&masked_result(name, chars, keep_turns, result))
            .map(|s| s.len())
            .unwrap_or(0);
        any = true;
        total += before.saturating_sub(after);
    }
    any.then_some(total)
}

/// The raw block boundary of a view: [`mask_boundary`] of its model turns.
/// Cheap: no sizing.
pub fn raw_block(view: &[Message], keep_turns: usize) -> usize {
    mask_boundary(model_turns(view).1, keep_turns)
}

/// The boundary a conversation has when nothing is recorded for its session:
/// the fold of its blocks, each judged on masking alone and on the
/// conversation as it stood when the block was reached (the messages before
/// model turn `block + keep_turns`). Pure, and never changes its mind about a
/// block as the conversation grows. A block that does not pay leaves the
/// boundary where it was; the next block then counts what it left unmasked.
pub fn default_boundary(
    messages: &[Message],
    keep_turns: usize,
    repeatable: &HashSet<&str>,
    economics: &MaskEconomics,
) -> usize {
    let (turn_of, turns) = model_turns(messages);
    let raw = mask_boundary(turns, keep_turns);
    if raw == 0 || repeatable.is_empty() {
        return 0;
    }
    let names = tool_names(messages);
    let mut boundary = 0usize;
    let mut block = keep_turns;
    while block <= raw {
        let reached_at = block + keep_turns;
        let end = turn_of
            .iter()
            .position(|turn| turn.is_some_and(|t| t >= reached_at))
            .unwrap_or(messages.len());
        let mut masked_chars = 0usize;
        let mut first_masked: Option<usize> = None;
        for (i, turn) in turn_of.iter().enumerate().take(end) {
            if !turn.is_some_and(|t| t >= boundary && t < block) {
                continue;
            }
            if let Some(bytes) = message_saving(&messages[i], &names, repeatable, keep_turns, None)
            {
                masked_chars += bytes;
                first_masked.get_or_insert(i);
            }
        }
        let pays = match first_masked {
            None => true,
            Some(first) => {
                let rewrite_chars = messages[first..end]
                    .iter()
                    .map(message_chars)
                    .sum::<usize>()
                    .saturating_sub(masked_chars);
                masked_chars as f64 * economics.payback_calls as f64
                    >= rewrite_chars as f64 * economics.write_penalty
            }
        };
        if pays {
            boundary = block;
        }
        block += keep_turns;
    }
    boundary
}

/// The state of a session with nothing recorded, for the conversation that was
/// last sent: its blocks are already behind it.
pub fn initial_rewrite_state(
    view: &[Message],
    keep_turns: usize,
    repeatable: &HashSet<&str>,
    economics: &MaskEconomics,
) -> SessionRewrite {
    SessionRewrite {
        last_block: raw_block(view, keep_turns),
        mask_boundary: default_boundary(view, keep_turns, repeatable, economics),
    }
}

/// Is a rewrite event due? State, not edge: true while the view's raw block is
/// past the last block decided, so a crossing that was missed (a cancelled
/// iteration) is picked up by the next one. `forced` is [`fallback_due`].
pub fn rewrite_due(
    view: &[Message],
    state: SessionRewrite,
    keep_turns: usize,
    forced: bool,
) -> bool {
    forced || raw_block(view, keep_turns) > state.last_block
}

/// The hard fallback: fire the event regardless of payoff when visible tool
/// calls exceed the summarisation cutoff by [`FALLBACK_EXTRA_TOOL_CALLS`], or
/// the history (estimated at 4 bytes a token) is past
/// [`FALLBACK_CONTEXT_SHARE`] of the compaction threshold. A rewrite is cheaper
/// than the compaction these lead to, and without it summaries would be starved
/// whenever masking does not pay.
pub fn fallback_due(
    view: &[Message],
    tool_call_cutoff: usize,
    context_limit: usize,
    compaction_threshold: f64,
) -> bool {
    let tool_calls = view
        .iter()
        .flat_map(|m| m.content.iter())
        .filter(|c| matches!(c, MessageContent::ToolRequest(_)))
        .count();
    if tool_calls > tool_call_cutoff + FALLBACK_EXTRA_TOOL_CALLS {
        return true;
    }
    if !(compaction_threshold > 0.0 && compaction_threshold < 1.0) || context_limit == 0 {
        return false;
    }
    let bytes: usize = view
        .iter()
        .flat_map(|m| m.content.iter())
        .map(|c| match c {
            MessageContent::Text(t) => t.text.len(),
            MessageContent::ToolResponse(r) => r.tool_result.as_ref().map_or(0, result_chars),
            _ => 0,
        })
        .sum();
    (bytes / 4) as f64 > FALLBACK_CONTEXT_SHARE * compaction_threshold * context_limit as f64
}

/// Decide the rewrite event for one iteration. Pure.
///
/// `pre` is the view the model would be sent next without the summary swap
/// (stored history plus this iteration's messages) and `post` the same view
/// after the swap (originals hidden, summaries appended); they are equal when
/// nothing is swapped. Both are [`model_view`]s. `state` is what the session
/// decided so far. The decision is made on `post`, the view the NEXT request is
/// built from, in its own turn numbering, so the swap's effect on the turn
/// count is part of it.
///
/// The event is the masking boundary moving to the raw block of `post` and the
/// swap landing together. It fires when
/// `(masked_chars + summary_saved_chars) * payback_calls >= rewrite_chars * write_penalty`,
/// or when `forced`.
/// `masked_chars` counts only results not already masked in what was sent.
/// Results that were masked and fall beyond the new boundary are not credited
/// as a cost; with a swap that hides the oldest pairs this does not arise.
pub fn rewrite_decision(
    pre: &[Message],
    post: &[Message],
    keep_turns: usize,
    repeatable: &HashSet<&str>,
    economics: &MaskEconomics,
    state: SessionRewrite,
    forced: bool,
) -> RewriteDecision {
    let reached = raw_block(pre, keep_turns);
    if !forced && reached <= state.last_block {
        return RewriteDecision {
            advanced: false,
            masked_chars: 0,
            summary_saved_chars: 0,
            rewrite_chars: 0,
            reason: reason::NO_BLOCK_REACHED,
            state,
        };
    }
    let previous_boundary = state.mask_boundary.min(reached);
    let sent_before = mask_with_boundary(pre, keep_turns, repeatable, previous_boundary);

    // The call ids whose results the previous request already carried masked.
    let (pre_turn_of, _) = model_turns(pre);
    let pre_names = tool_names(pre);
    let mut was_masked: HashSet<&str> = HashSet::new();
    for (message, turn) in pre.iter().zip(pre_turn_of.iter()) {
        if message.role == Role::Assistant || !turn.is_some_and(|t| t < previous_boundary) {
            continue;
        }
        for content in &message.content {
            if let MessageContent::ToolResponse(response) = content {
                if maskable_result(response, &pre_names, repeatable).is_some() {
                    was_masked.insert(response.id.as_str());
                }
            }
        }
    }

    // The swap: messages sent before and gone now, and the ones that replace them.
    let post_ids: HashSet<&str> = post.iter().filter_map(|m| m.id.as_deref()).collect();
    let pre_ids: HashSet<&str> = pre.iter().filter_map(|m| m.id.as_deref()).collect();
    let mut removed_chars = 0usize;
    let mut first_removed: Option<usize> = None;
    for (i, message) in sent_before.iter().enumerate() {
        if message
            .id
            .as_deref()
            .is_some_and(|id| !post_ids.contains(id))
        {
            removed_chars += message_chars(message);
            first_removed.get_or_insert(i);
        }
    }
    let added_chars: usize = post
        .iter()
        .filter(|m| m.id.as_deref().is_some_and(|id| !pre_ids.contains(id)))
        .map(message_chars)
        .sum();
    let summary_saved_chars = removed_chars.saturating_sub(added_chars);

    // The masking: results the new boundary masks that were not masked before.
    let target = raw_block(post, keep_turns);
    let (post_turn_of, _) = model_turns(post);
    let post_names = tool_names(post);
    let mut masked_chars = 0usize;
    let mut first_masked: Option<usize> = None;
    if !repeatable.is_empty() {
        for (i, turn) in post_turn_of.iter().enumerate() {
            if !turn.is_some_and(|t| t < target) {
                continue;
            }
            if let Some(bytes) = message_saving(
                &post[i],
                &post_names,
                repeatable,
                keep_turns,
                Some(&was_masked),
            ) {
                masked_chars += bytes;
                first_masked.get_or_insert(i);
            }
        }
    }

    let moved = SessionRewrite {
        last_block: target,
        mask_boundary: target,
    };
    let start = match (first_removed, first_masked) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    let Some(start) = start else {
        return RewriteDecision {
            advanced: true,
            masked_chars: 0,
            summary_saved_chars: 0,
            rewrite_chars: 0,
            reason: reason::NOTHING_TO_MASK,
            state: moved,
        };
    };
    let post_masked = mask_with_boundary(post, keep_turns, repeatable, target);
    let rewrite_chars: usize = post_masked
        .get(start..)
        .unwrap_or_default()
        .iter()
        .map(message_chars)
        .sum();
    let pays = (masked_chars + summary_saved_chars) as f64 * economics.payback_calls as f64
        >= rewrite_chars as f64 * economics.write_penalty;
    let (advanced, why) = if pays {
        (true, reason::PAYS)
    } else if forced {
        (true, reason::FALLBACK)
    } else {
        (false, reason::DOES_NOT_PAY)
    };
    RewriteDecision {
        advanced,
        masked_chars,
        summary_saved_chars,
        rewrite_chars,
        reason: why,
        state: if advanced {
            moved
        } else {
            SessionRewrite {
                last_block: reached,
                mask_boundary: previous_boundary,
            }
        },
    }
}

/// The messages to send: tool results answering the oldest `state` boundary
/// turns replaced with a [`placeholder`]. With no recorded `state` the boundary
/// is [`default_boundary`]; with one it is the recorded boundary, which only a
/// decided event moves, so between events the request is byte-identical turn
/// to turn. Never beyond the conversation's raw block.
pub fn mask_for_request(
    messages: &[Message],
    keep_turns: usize,
    repeatable: &HashSet<&str>,
    economics: &MaskEconomics,
    state: Option<SessionRewrite>,
) -> Vec<Message> {
    let boundary = match state {
        Some(state) => state.mask_boundary.min(raw_block(messages, keep_turns)),
        None => default_boundary(messages, keep_turns, repeatable, economics),
    };
    mask_with_boundary(messages, keep_turns, repeatable, boundary)
}

/// [`mask_for_request`] with no recorded state: the boundary is
/// [`default_boundary`]. Pure: same input, same output.
pub fn mask_old_observations(
    messages: &[Message],
    keep_turns: usize,
    repeatable: &HashSet<&str>,
    economics: &MaskEconomics,
) -> Vec<Message> {
    mask_for_request(messages, keep_turns, repeatable, economics, None)
}

/// Replace the bodies of tool results that answer the oldest `boundary` model
/// turns with a [`placeholder`]. Returns the input unchanged when nothing
/// qualifies.
///
/// A tool result "answers" model turn `k` (0-based) when it sits in a user
/// message after the first assistant message of turn `k` and before the first
/// assistant message of turn `k + 1` (see [`model_turns`]). Only results of
/// the tools named in `repeatable` ([`repeatable_tools`]) are ever masked; a
/// result whose call cannot be found (so its tool is unknown) is kept too.
/// Errors (`Err`) and results under [`MIN_MASKABLE_CHARS`] are kept in full; a
/// successful result that reported `is_error` keeps that flag on its
/// placeholder.
///
/// Which results are masked depends on `repeatable` as well as the turn count,
/// so the masked prefix stays byte-stable between events only while the tool
/// set does. It changes when an extension comes or goes.
fn mask_with_boundary(
    messages: &[Message],
    keep_turns: usize,
    repeatable: &HashSet<&str>,
    boundary: usize,
) -> Vec<Message> {
    if boundary == 0 || repeatable.is_empty() {
        return messages.to_vec();
    }
    let (turn_of, _) = model_turns(messages);
    let tool_names = tool_names(messages);

    let mut out = Vec::with_capacity(messages.len());
    for (message, &turn) in messages.iter().zip(turn_of.iter()) {
        if message.role == Role::Assistant {
            out.push(message.clone());
            continue;
        }
        // Results in this message answer model turn `turn`.
        let answers_masked_turn = turn.is_some_and(|t| t < boundary);
        if !answers_masked_turn {
            out.push(message.clone());
            continue;
        }
        let mut masked = message.clone();
        for content in masked.content.iter_mut() {
            let MessageContent::ToolResponse(response) = content else {
                continue;
            };
            let Some((name, chars)) = maskable_result(response, &tool_names, repeatable) else {
                continue;
            };
            let Ok(result) = &response.tool_result else {
                continue;
            };
            let replacement = masked_result(name, chars, keep_turns, result);
            response.tool_result = Ok(replacement);
        }
        out.push(masked);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use rmcp::model::{CallToolRequestParams, ToolAnnotations};

    /// The fixtures' tool: a read-only one, so every old result of it is
    /// maskable and the windowing tests can be about WHICH results are old
    /// enough. Which tools may be masked at all is tested on its own below.
    const READ_TOOL: &str = "developer__read";

    /// A write penalty of zero: every block pays. The windowing tests below are
    /// about WHICH turns are masked, and their 400-character results would not
    /// pay back a rewrite at the default 12.5 (that is tested on its own).
    const ALWAYS_PAYS: MaskEconomics = MaskEconomics {
        write_penalty: 0.0,
        payback_calls: DEFAULT_OBS_MASK_PAYBACK_CALLS,
    };

    fn repeatable() -> HashSet<&'static str> {
        HashSet::from([READ_TOOL])
    }

    fn big(label: &str) -> String {
        format!("{label}: {}", "x".repeat(MIN_MASKABLE_CHARS))
    }

    /// `turns` tool rounds after an opening user message.
    fn session(turns: usize) -> Vec<Message> {
        let mut messages = vec![Message::user().with_text("fix the bug")];
        for t in 0..turns {
            let id = format!("call_{t}");
            messages.push(
                Message::assistant()
                    .with_text(format!("step {t}"))
                    .with_tool_request(&id, Ok(CallToolRequestParams::new(READ_TOOL))),
            );
            messages.push(Message::user().with_tool_response(
                &id,
                Ok(CallToolResult::success(vec![Content::text(big(&id))])),
            ));
        }
        messages
    }

    /// `steps` model responses after an opening user message, each making
    /// `calls` parallel tool calls, persisted the way the agent does: one
    /// `assistant(call) → user(result)` pair per call, the response's text on
    /// its first message, its reasoning cloned onto every one, and every
    /// result of one response sharing a `created` stamp.
    fn parallel_session(steps: usize, calls: usize) -> Vec<Message> {
        let mut messages = vec![Message::user().with_text("fix the bug")];
        for s in 0..steps {
            for c in 0..calls {
                let id = format!("call_{s}_{c}");
                let mut request = Message::assistant();
                if c == 0 {
                    request = request.with_text(format!("step {s}"));
                }
                messages.push(
                    request
                        .with_thinking(format!("plan {s}"), "")
                        .with_tool_request(&id, Ok(CallToolRequestParams::new(READ_TOOL))),
                );
                let mut result = Message::user().with_tool_response(
                    &id,
                    Ok(CallToolResult::success(vec![Content::text(big(&id))])),
                );
                result.created = s as i64;
                messages.push(result);
            }
        }
        messages
    }

    /// One bare tool round: an assistant call (with optional text) and its
    /// result, stamped `created`.
    fn round(id: &str, text: Option<&str>, created: i64) -> Vec<Message> {
        let mut request = Message::assistant();
        if let Some(text) = text {
            request = request.with_text(text);
        }
        let mut result = Message::user().with_tool_response(
            id,
            Ok(CallToolResult::success(vec![Content::text(big(id))])),
        );
        result.created = created;
        vec![
            request.with_tool_request(id, Ok(CallToolRequestParams::new(READ_TOOL))),
            result,
        ]
    }

    fn result_text(message: &Message) -> Option<String> {
        message.content.iter().find_map(|c| match c {
            MessageContent::ToolResponse(r) => r
                .tool_result
                .as_ref()
                .ok()
                .and_then(|res| res.content.first())
                .and_then(|c| c.as_text())
                .map(|t| t.text.clone()),
            _ => None,
        })
    }

    #[test]
    fn boundary_advances_in_whole_blocks() {
        assert_eq!(mask_boundary(0, 10), 0);
        assert_eq!(mask_boundary(19, 10), 0);
        assert_eq!(mask_boundary(20, 10), 10);
        assert_eq!(mask_boundary(29, 10), 10);
        assert_eq!(mask_boundary(30, 10), 20);
        assert_eq!(mask_boundary(45, 10), 30);
        // 0 disables.
        assert_eq!(mask_boundary(1_000, 0), 0);
        // Always at least `keep` recent turns in full.
        for turns in 0..200 {
            let b = mask_boundary(turns, 10);
            assert!(turns - b >= 10 || b == 0, "turns={turns} boundary={b}");
            assert_eq!(b % 10, 0);
        }
    }

    #[test]
    fn short_sessions_are_untouched() {
        let messages = session(19);
        assert_eq!(
            mask_old_observations(&messages, 10, &repeatable(), &ALWAYS_PAYS),
            messages
        );
        let long = session(50);
        assert_eq!(
            mask_old_observations(&long, 0, &repeatable(), &ALWAYS_PAYS),
            long
        );
    }

    #[test]
    fn old_results_become_placeholders_naming_tool_and_size() {
        let messages = session(20);
        let masked = mask_old_observations(&messages, 10, &repeatable(), &ALWAYS_PAYS);
        assert_eq!(masked.len(), messages.len());

        // User message after assistant turn k sits at index 2k + 2.
        let first = result_text(&masked[2]).unwrap();
        assert!(first.starts_with("[observation masked: output of `developer__read`"));
        let original_chars = big("call_0").chars().count();
        assert!(first.contains(&format!("({original_chars} chars)")));
        assert!(first.contains("last 10 turns"));

        // Turns 0..10 masked, 10..20 kept verbatim.
        for k in 0..20 {
            let text = result_text(&masked[2 * k + 2]).unwrap();
            if k < 10 {
                assert!(text.starts_with("[observation masked"), "turn {k}");
            } else {
                assert_eq!(text, big(&format!("call_{k}")), "turn {k}");
            }
        }
        // Assistant messages and the opening user message are untouched.
        assert_eq!(masked[0], messages[0]);
        for k in 0..20 {
            assert_eq!(masked[2 * k + 1], messages[2 * k + 1]);
        }
    }

    #[test]
    fn pairing_is_preserved_for_every_call() {
        let masked = mask_old_observations(&session(35), 10, &repeatable(), &ALWAYS_PAYS);
        let requests: Vec<String> = masked
            .iter()
            .flat_map(|m| m.content.iter())
            .filter_map(|c| match c {
                MessageContent::ToolRequest(r) => Some(r.id.clone()),
                _ => None,
            })
            .collect();
        let responses: Vec<String> = masked
            .iter()
            .flat_map(|m| m.content.iter())
            .filter_map(|c| match c {
                MessageContent::ToolResponse(r) => Some(r.id.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(requests, responses, "every call answered once, in order");
        // And the conversation still passes the provider-facing validator
        // unchanged.
        let (fixed, issues) = crate::conversation::fix_conversation(
            crate::conversation::Conversation::new_unvalidated(masked.clone()),
        );
        assert!(issues.is_empty(), "{issues:?}");
        assert_eq!(fixed.messages(), &masked);
    }

    /// Cache friendliness: between block advances, turn t's masked request is
    /// a byte-prefix of turn t+1's.
    #[test]
    fn masked_prefix_is_stable_between_block_boundaries() {
        // One transcript, sliced per turn: `Message::created` is a wall-clock
        // stamp, so building each turn separately could differ by a second.
        let full = session(46);
        let at = |turns: usize| &full[..1 + 2 * turns];
        for t in 20..45 {
            let now = mask_old_observations(at(t), 10, &repeatable(), &ALWAYS_PAYS);
            let next = mask_old_observations(at(t + 1), 10, &repeatable(), &ALWAYS_PAYS);
            let same_block = mask_boundary(t, 10) == mask_boundary(t + 1, 10);
            let now_json = serde_json::to_string(&now).unwrap();
            let next_prefix = serde_json::to_string(&next[..now.len()]).unwrap();
            assert_eq!(
                now_json == next_prefix,
                same_block,
                "t={t}: prefix must change exactly when the block advances"
            );
        }
    }

    /// `turns` tool rounds whose result in round `t` is `chars(t)` long. Every
    /// message carries an id, as stored messages do.
    fn sized_session(turns: usize, chars: impl Fn(usize) -> usize) -> Vec<Message> {
        let mut messages = vec![Message::user().with_text("fix the bug").with_id("open")];
        for t in 0..turns {
            let id = format!("call_{t}");
            messages.push(
                Message::assistant()
                    .with_text(format!("step {t}"))
                    .with_tool_request(&id, Ok(CallToolRequestParams::new(READ_TOOL)))
                    .with_id(format!("a{t}")),
            );
            messages.push(
                Message::user()
                    .with_tool_response(
                        &id,
                        Ok(CallToolResult::success(vec![Content::text(format!(
                            "{id}: {}",
                            "x".repeat(chars(t))
                        ))])),
                    )
                    .with_id(format!("u{t}")),
            );
        }
        messages
    }

    /// Big old results, small recent ones: the first block pays and later
    /// blocks (masking small results) do not.
    fn big_then_small(turns: usize) -> Vec<Message> {
        sized_session(turns, |t| if t < 10 { 20_000 } else { MIN_MASKABLE_CHARS })
    }

    fn economics() -> MaskEconomics {
        MaskEconomics::default()
    }

    const START: SessionRewrite = SessionRewrite {
        last_block: 0,
        mask_boundary: 0,
    };

    /// The decision for an iteration that swapped nothing.
    fn decide(view: &[Message], state: SessionRewrite, forced: bool) -> RewriteDecision {
        rewrite_decision(view, view, 10, &repeatable(), &economics(), state, forced)
    }

    /// Replace the first `pairs` tool pairs with one summary appended at the
    /// end, the way the agent swaps: originals hidden, summary agent-only.
    fn swapped(messages: &[Message], pairs: usize, summary_chars: usize) -> Vec<Message> {
        let mut out: Vec<Message> = messages.to_vec();
        for message in out.iter_mut().skip(1).take(2 * pairs) {
            message.metadata = message.metadata.with_agent_invisible();
        }
        out.push(
            Message::user()
                .with_text("s".repeat(summary_chars))
                .with_id("summary")
                .agent_only(),
        );
        out
    }

    /// The incident shape (session 20261019_6): ordinary-sized results, a
    /// block boundary reached, and masking would save a few kilobytes while
    /// re-billing the whole request. The boundary must stay where it was.
    #[test]
    fn a_masking_boundary_does_not_advance_when_the_rewrite_costs_more_than_the_masking_saves_20261020(
    ) {
        let messages = session(20);
        let decision = decide(&messages, START, false);
        assert!(!decision.advanced);
        assert_eq!(decision.reason, reason::DOES_NOT_PAY);
        assert!(decision.masked_chars > 0);
        assert!(
            (decision.masked_chars as f64) * 10.0
                < (decision.rewrite_chars as f64) * DEFAULT_OBS_MASK_WRITE_PENALTY,
            "{decision:?}"
        );
        // The block is decided and not retried; the boundary has not moved.
        assert_eq!(
            decision.state,
            SessionRewrite {
                last_block: 10,
                mask_boundary: 0
            }
        );
        assert_eq!(
            mask_for_request(
                &messages,
                10,
                &repeatable(),
                &economics(),
                Some(decision.state)
            ),
            messages
        );
        // And the next iteration is not an event either.
        let next = decide(&messages, decision.state, false);
        assert_eq!(next.reason, reason::NO_BLOCK_REACHED);
    }

    #[test]
    fn a_masking_boundary_advances_when_masking_pays_20261020() {
        let messages = big_then_small(20);
        let decision = decide(&messages, START, false);
        assert!(decision.advanced);
        assert_eq!(decision.reason, reason::PAYS);
        assert!(
            ((decision.masked_chars + decision.summary_saved_chars) as f64) * 10.0
                >= (decision.rewrite_chars as f64) * DEFAULT_OBS_MASK_WRITE_PENALTY,
            "{decision:?}"
        );
        assert_eq!(
            decision.state,
            SessionRewrite {
                last_block: 10,
                mask_boundary: 10
            }
        );
        let sent = mask_for_request(
            &messages,
            10,
            &repeatable(),
            &economics(),
            Some(decision.state),
        );
        assert!(result_text(&sent[2])
            .unwrap()
            .starts_with("[observation masked"));
        assert_eq!(sent[2 * 10 + 2], messages[2 * 10 + 2], "recent turns kept");
    }

    /// The summaries ride the masking event: a block whose masking alone does
    /// not pay is fired by what the swap removes as well, and the savings are
    /// reported separately.
    #[test]
    fn summary_savings_can_tip_a_block_that_masking_alone_would_skip_20261020() {
        let pre = sized_session(20, |t| if t < 10 { 1_000 } else { MIN_MASKABLE_CHARS });
        let alone = decide(&pre, START, false);
        assert_eq!(alone.reason, reason::DOES_NOT_PAY, "{alone:?}");

        let post = swapped(&pre, 10, 300);
        let joint = rewrite_decision(
            &model_view(&pre),
            &model_view(&post),
            10,
            &repeatable(),
            &economics(),
            START,
            false,
        );
        assert!(joint.advanced, "{joint:?}");
        assert_eq!(joint.reason, reason::PAYS);
        assert!(joint.summary_saved_chars > 0);
    }

    /// The agent applies tool-pair summaries on the iteration where this says
    /// the event fired, and on no other. Over a long session that is the one
    /// call that reaches the first block, not the later blocks that do not
    /// pay and not the calls in between.
    #[test]
    fn tool_pair_summaries_are_applied_only_at_a_masking_boundary_20261020() {
        let full = big_then_small(46);
        let mut state = START;
        let mut fired_at = Vec::new();
        for turns in 1..=46 {
            let decision = decide(&full[..1 + 2 * turns], state, false);
            if decision.advanced {
                fired_at.push(turns);
            }
            if turns == 30 || turns == 40 {
                // Later blocks are reached but small results do not pay:
                // each decided once, not retried, no summaries.
                assert_eq!(decision.reason, reason::DOES_NOT_PAY);
            } else if turns != 20 {
                assert_eq!(decision.reason, reason::NO_BLOCK_REACHED, "turns={turns}");
            }
            state = decision.state;
        }
        assert_eq!(fired_at, vec![20], "turns at which the event fired");
    }

    /// The cache property the whole change is for: between events the request
    /// is a byte-prefix of the next, call after call, straight through the raw
    /// block boundaries that did not pay.
    #[test]
    fn between_boundaries_the_sent_conversation_is_byte_identical_turn_to_turn_20261020() {
        let full = big_then_small(46);
        let mut state = START;
        let mut sent: Vec<Vec<Message>> = Vec::new();
        for turns in 1..=46 {
            let view = &full[..1 + 2 * turns];
            state = decide(view, state, false).state;
            sent.push(mask_for_request(
                view,
                10,
                &repeatable(),
                &economics(),
                Some(state),
            ));
        }
        // sent[k] is the request for k + 1 turns. The one rewrite: 19 -> 20.
        let before = serde_json::to_string(&sent[18]).unwrap();
        let after = serde_json::to_string(&sent[19][..sent[18].len()]).unwrap();
        assert_ne!(before, after);
        for k in 19..45 {
            assert_eq!(
                serde_json::to_string(&sent[k]).unwrap(),
                serde_json::to_string(&sent[k + 1][..sent[k].len()]).unwrap(),
                "turns={}: the request must only grow",
                k + 1
            );
        }
    }

    /// The swap changes the turn count of the view the next request is built
    /// from. Deciding on that view keeps the request a byte-prefix of the next
    /// afterwards, through `model_view` and the masking.
    #[test]
    fn a_summary_swap_is_followed_by_a_byte_stable_masked_request_20261020() {
        let full = sized_session(45, |_| 1_500);
        let at = |turns: usize| &full[..1 + 2 * turns];
        let after_swap = |extra: usize| {
            let mut messages = swapped(at(30), 10, 300);
            messages.extend_from_slice(&full[1 + 2 * 30..1 + 2 * (30 + extra)]);
            messages
        };
        let decision = rewrite_decision(
            &model_view(at(30)),
            &model_view(&after_swap(0)),
            10,
            &repeatable(),
            &economics(),
            START,
            true,
        );
        assert!(decision.advanced);
        // 30 turns less 10 swapped pairs leaves 20: the new boundary masks 10.
        assert_eq!(decision.state.mask_boundary, 10);
        let state = decision.state;
        let sent = |extra: usize| {
            mask_for_request(
                &model_view(&after_swap(extra)),
                10,
                &repeatable(),
                &economics(),
                Some(state),
            )
        };
        for extra in 0..9 {
            let now = sent(extra);
            let next = sent(extra + 1);
            assert_eq!(
                serde_json::to_string(&now).unwrap(),
                serde_json::to_string(&next[..now.len()]).unwrap(),
                "extra={extra}"
            );
        }
    }

    /// Hard fallback: when the history is big enough that a rewrite is cheaper
    /// than compaction, the event fires although it does not pay, so summaries
    /// are never starved.
    #[test]
    fn the_fallback_fires_a_rewrite_that_does_not_pay_20261020() {
        let messages = session(20);
        let forced = decide(&messages, START, true);
        assert!(forced.advanced);
        assert_eq!(forced.reason, reason::FALLBACK);

        // Due on tool calls: more than cutoff + 20 visible calls.
        assert!(!fallback_due(&session(30), 10, 0, 0.8));
        assert!(fallback_due(&session(31), 10, 0, 0.8));
        // Due on size: ~20 results of 400+ chars is ~2.1k tokens; 60% of
        // 80% of a 3k window is ~1.4k.
        assert!(fallback_due(&session(20), 500, 3_000, 0.8));
        assert!(!fallback_due(&session(20), 500, 400_000, 0.8));
        // Auto-compaction off: size never forces.
        assert!(!fallback_due(&session(20), 500, 3_000, 0.0));
        // And due also fires with no block reached.
        assert!(rewrite_due(&session(5), START, 10, true));
        assert!(!rewrite_due(&session(5), START, 10, false));
    }

    /// State, not edge: an event whose crossing iteration was skipped (a
    /// cancelled turn) fires on the next iteration that asks, even though the
    /// conversation is already past the crossing.
    #[test]
    fn a_missed_crossing_fires_on_the_next_iteration_20261020() {
        let full = big_then_small(25);
        // Turn 20 is a text-only answer: no tool call, the crossing iteration.
        let mut crossing: Vec<Message> = full[..1 + 2 * 19].to_vec();
        crossing.push(Message::assistant().with_text("here is the answer"));
        assert_eq!(model_turns(&crossing).1, 20);
        assert!(rewrite_due(&crossing, START, 10, false));

        // The crossing was never decided. Five tool rounds later it still is.
        let later = &full[..1 + 2 * 25];
        assert!(rewrite_due(later, START, 10, false));
        let decision = decide(later, START, false);
        assert!(decision.advanced);
        assert_eq!(decision.reason, reason::PAYS);
        assert_eq!(decision.state.mask_boundary, 10);
    }

    /// Per-turn host context is not stored history, so it cannot move a block:
    /// the decision with a MOIM tail on the last user message is the decision
    /// without it.
    #[test]
    fn a_trailing_per_turn_block_cannot_flip_a_borderline_block_20261020() {
        let messages = session(20);
        let mut tailed = messages.clone();
        let last = tailed.pop().unwrap();
        tailed.push(last.with_text(crate::cost_router::cache::wrap_turn_context(
            &"live status ".repeat(40),
        )));
        assert_eq!(
            decide(&tailed, START, false),
            decide(&messages, START, false)
        );
    }

    #[test]
    fn the_default_boundary_skips_a_block_that_does_not_pay_and_never_flips() {
        let full = big_then_small(46);
        for turns in 20..46 {
            let b = default_boundary(&full[..1 + 2 * turns], 10, &repeatable(), &economics());
            assert_eq!(b, 10, "turns={turns}");
        }
        assert_eq!(
            default_boundary(&session(40), 10, &repeatable(), &economics()),
            0
        );
    }

    #[test]
    fn small_results_and_errors_are_kept() {
        let mut messages = vec![Message::user().with_text("go")];
        for t in 0..25 {
            let id = format!("c{t}");
            messages.push(
                Message::assistant()
                    .with_tool_request(&id, Ok(CallToolRequestParams::new(READ_TOOL))),
            );
            let response = match t {
                0 => Ok(CallToolResult::success(vec![Content::text("exit 1")])),
                1 => Err(rmcp::model::ErrorData::internal_error(big("boom"), None)),
                2 => {
                    let mut r = CallToolResult::success(vec![Content::text(big("failed"))]);
                    r.is_error = Some(true);
                    Ok(r)
                }
                _ => Ok(CallToolResult::success(vec![Content::text(big(&id))])),
            };
            // 25 SEQUENTIAL turns: each result is stamped when its own response
            // arrived. Bare calls whose results share one stamp are one
            // response's parallel calls (see `model_turns`), which is not what
            // this fixture means.
            let mut result = Message::user().with_tool_response(&id, response);
            result.created = t as i64;
            messages.push(result);
        }
        let masked = mask_old_observations(&messages, 10, &repeatable(), &ALWAYS_PAYS);
        assert_eq!(masked[2], messages[2], "short result kept");
        assert_eq!(masked[4], messages[4], "Err result kept");
        // A long is_error result is masked but keeps its error flag.
        let MessageContent::ToolResponse(r) = &masked[6].content[0] else {
            panic!("expected a tool response");
        };
        let res = r.tool_result.as_ref().unwrap();
        assert_eq!(res.is_error, Some(true));
        assert!(result_text(&masked[6])
            .unwrap()
            .starts_with("[observation masked"));
    }

    /// A result whose call cannot be found has no known tool, so nothing says
    /// it is safe to call again: it is kept in full. (This test used to
    /// expect a placeholder naming a generic `tool`, which is the unsafe
    /// masking the read-only rule removes.)
    #[test]
    fn results_of_unknown_tool_ids_are_kept() {
        let mut messages = session(20);
        // Orphan the first result's name by renaming its request id.
        if let MessageContent::ToolRequest(r) = &mut messages[1].content[1] {
            r.id = "renamed".into();
        }
        let masked = mask_old_observations(&messages, 10, &repeatable(), &ALWAYS_PAYS);
        assert_eq!(masked[2], messages[2], "orphaned result kept in full");
        // Its neighbours in the masked block are still masked.
        assert!(result_text(&masked[4])
            .unwrap()
            .starts_with("[observation masked"));
    }

    /// The defect: 5 responses of 4 parallel calls are 20 assistant messages
    /// but only 5 model turns, so nothing is old enough to mask. Counting
    /// assistant messages masked the first 10 calls.
    #[test]
    fn parallel_calls_of_one_response_are_one_turn() {
        let messages = parallel_session(5, 4);
        assert_eq!(model_turns(&messages).1, 5);
        assert_eq!(
            mask_old_observations(&messages, 10, &repeatable(), &ALWAYS_PAYS),
            messages
        );
    }

    /// 20 responses of 4 parallel calls: the oldest 10 TURNS are masked and the
    /// newest 10 are sent whole — every call of a turn treated alike.
    #[test]
    fn the_window_keeps_whole_recent_turns_when_calls_run_in_parallel() {
        let (steps, calls) = (20, 4);
        let messages = parallel_session(steps, calls);
        let masked = mask_old_observations(&messages, 10, &repeatable(), &ALWAYS_PAYS);
        for s in 0..steps {
            for c in 0..calls {
                // Result of call k sits at 2k + 2 (after the opening message).
                let at = 2 * (s * calls + c) + 2;
                let text = result_text(&masked[at]).unwrap();
                if s < 10 {
                    assert!(text.starts_with("[observation masked"), "step {s} call {c}");
                } else {
                    assert_eq!(text, big(&format!("call_{s}_{c}")), "step {s} call {c}");
                }
            }
        }
    }

    /// Only a bare call whose result was created with the previous call's
    /// result, with nothing but results in between, continues a turn.
    #[test]
    fn only_a_split_of_the_same_response_continues_a_turn() {
        let turns = |rounds: Vec<Vec<Message>>| {
            let mut messages = vec![Message::user().with_text("go")];
            messages.extend(rounds.into_iter().flatten());
            model_turns(&messages).1
        };
        // Same stamp, bare calls, nothing in between: one response.
        assert_eq!(turns(vec![round("a", None, 7), round("b", None, 7)]), 1);
        // A later stamp: the next response.
        assert_eq!(turns(vec![round("a", None, 7), round("b", None, 8)]), 2);
        // Text on the call: a new response (the agent's splits never carry it).
        assert_eq!(
            turns(vec![round("a", None, 7), round("b", Some("next"), 7)]),
            2
        );
        // The user (or a nudge) spoke in between: a new turn.
        let mut interrupted = round("a", None, 7);
        interrupted.push(Message::user().with_text("also check the tests"));
        assert_eq!(turns(vec![interrupted, round("b", None, 7)]), 2);
    }

    /// Growing the conversation never regroups the messages already in it, so
    /// the masked prefix can stay byte-stable. (Requests end on a user
    /// message; a split is persisted with all its results at once.)
    #[test]
    fn appending_turns_never_regroups_earlier_messages() {
        let full = parallel_session(12, 3);
        let (all, _) = model_turns(&full);
        for end in (1..=full.len()).filter(|&end| full[end - 1].role == Role::User) {
            let (prefix, _) = model_turns(&full[..end]);
            assert_eq!(prefix[..], all[..end], "end={end}");
        }
    }

    /// The block-stability property of `masked_prefix_is_stable_between_block_boundaries`,
    /// with parallel calls: the prefix changes exactly when the TURN count
    /// crosses a block boundary, not when the call count does.
    #[test]
    fn parallel_masked_prefix_is_stable_between_block_boundaries() {
        let calls = 3;
        let full = parallel_session(36, calls);
        let at = |steps: usize| &full[..1 + 2 * calls * steps];
        for t in 20..35 {
            let now = mask_old_observations(at(t), 10, &repeatable(), &ALWAYS_PAYS);
            let next = mask_old_observations(at(t + 1), 10, &repeatable(), &ALWAYS_PAYS);
            let same_block = mask_boundary(t, 10) == mask_boundary(t + 1, 10);
            let now_json = serde_json::to_string(&now).unwrap();
            let next_prefix = serde_json::to_string(&next[..now.len()]).unwrap();
            assert_eq!(
                now_json == next_prefix,
                same_block,
                "t={t}: prefix must change exactly when the block advances"
            );
        }
    }

    /// Only read-only tools are masked, so the placeholder can say that
    /// calling the tool again is safe, and nothing else.
    #[test]
    fn the_placeholder_says_the_masked_call_is_safe_to_repeat() {
        let text = placeholder(READ_TOOL, 5_000, 10);
        assert!(text.starts_with("[observation masked: output of `developer__read` (5000 chars)"));
        assert!(text.contains("older than the last 10 turns"));
        assert!(text.contains("The tool is read-only: call it again"));
    }

    /// The coordinator case: a delegated worker's report, then 25 turns of
    /// read-only reads. The reads' old results are masked. The report, from a
    /// tool that is not declared read-only, never is: it can be the only
    /// record of work that cannot be repeated for free. Before the read-only
    /// rule, masking replaced it after 20 turns like everything else.
    #[test]
    fn results_of_tools_not_declared_read_only_are_never_masked() {
        let tool_round = |id: &str, tool: &str, created: i64| {
            let mut result = Message::user().with_tool_response(
                id,
                Ok(CallToolResult::success(vec![Content::text(big(id))])),
            );
            result.created = created;
            vec![
                Message::assistant()
                    .with_text(format!("turn {created}"))
                    .with_tool_request(id, Ok(CallToolRequestParams::new(tool.to_string()))),
                result,
            ]
        };
        let mut messages = vec![Message::user().with_text("coordinate the fix")];
        messages.extend(tool_round("dispatch", "orchestrator__delegate", 0));
        for t in 1..=25 {
            messages.extend(tool_round(&format!("read_{t}"), READ_TOOL, t));
        }
        assert_eq!(model_turns(&messages).1, 26);

        let masked = mask_old_observations(&messages, 10, &repeatable(), &ALWAYS_PAYS);
        assert_eq!(
            masked[2], messages[2],
            "the worker's report is kept in full"
        );
        // Turns 1..10 are reads in the masked block; 10.. are recent.
        for t in 1..=25 {
            let text = result_text(&masked[2 * t + 2]).unwrap();
            if t < 10 {
                assert!(text.starts_with("[observation masked"), "turn {t}");
            } else {
                assert_eq!(text, big(&format!("read_{t}")), "turn {t}");
            }
        }
        // With no read-only tool at all, nothing is masked.
        assert_eq!(
            mask_old_observations(&messages, 10, &HashSet::new(), &ALWAYS_PAYS),
            messages
        );
    }

    /// Read-only means `readOnlyHint: true` and nothing less: `false`, an
    /// annotation without the hint, and no annotation at all (the MCP default
    /// is not read-only) all keep a tool's results in full.
    #[test]
    fn repeatable_tools_are_those_declared_read_only() {
        let tool = |name: &'static str, annotations: Option<ToolAnnotations>| {
            let plain = Tool::new(name, "a tool", serde_json::Map::new());
            match annotations {
                Some(annotations) => plain.annotate(annotations),
                None => plain,
            }
        };
        let tools = [
            tool(
                "developer__read",
                Some(ToolAnnotations::new().read_only(true)),
            ),
            tool(
                "developer__shell",
                Some(ToolAnnotations::new().read_only(false)),
            ),
            tool(
                "notes__write",
                Some(ToolAnnotations::with_title("Write").destructive(false)),
            ),
            tool("orchestrator__delegate", None),
        ];
        assert_eq!(
            repeatable_tools(tools.iter()),
            HashSet::from(["developer__read"])
        );
    }
}
