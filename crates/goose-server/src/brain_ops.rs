//! Shared Brain operations extracted from reply.rs and session_events.rs.
//!
//! This module centralises recall injection, chat-turn persistence, and
//! read-only Brain DB connections that were previously duplicated across
//! multiple route handlers.

use chrono::{TimeZone, Utc};
use sqlx::Row;
use std::sync::Arc;

// ── Recall constants & filter ────────────────────────────────────────────

// The spectral_schema.rs historical backfill intentionally pins replicas of
// these values; reconcile any still-NULL injected sets before retuning them.
/// Score floor for recall hits — memories below this are excluded.
pub const RECALL_SCORE_FLOOR: f64 = 0.7;
/// Maximum number of recall hits injected into the system prompt.
pub const RECALL_TOP_K: usize = 3;

/// Filter recall hits by score floor and top-K cap.
/// Input must already be sorted by relevance (upstream guarantee from cascade).
pub fn filter_recall_hits(
    hits: &[spectral::ingest::MemoryHit],
) -> Vec<&spectral::ingest::MemoryHit> {
    hits.iter()
        .filter(|hit| hit.signal_score >= RECALL_SCORE_FLOOR)
        .take(RECALL_TOP_K)
        .collect()
}

const TOP_RECALL_EXCERPT_CHARS: usize = 480;

fn trusted_recall_hit(hit: &spectral::ingest::MemoryHit) -> bool {
    hit.confidence >= 0.8 && !hit.key.trim().is_empty() && !hit.content.is_empty()
}

/// Assemble recall with one source-grounded excerpt first. The generic
/// progressive assembler fills abstracts before deepening, which can spend a
/// small reply budget on breadth and omit the only exact evidence. This
/// wrapper reserves the first slice for the highest-ranked trusted hit, then
/// uses the remainder for bounded breadth; every emitted line carries its
/// stable provenance key.
fn assemble_recall_prompt(hits: &[&spectral::ingest::MemoryHit]) -> (Option<String>, Vec<String>) {
    if hits.is_empty() {
        return (None, Vec::new());
    }
    let budget = permagent::context_layers::AssembleBudget::REPLY.chars();
    let header = "Relevant memories from past context:\n";
    let mut prompt = String::from(header);
    let mut remaining = budget.saturating_sub(header.chars().count());
    let trusted_idx = hits.iter().position(|hit| trusted_recall_hit(hit));
    let mut injected_ids = Vec::new();

    if let Some(index) = trusted_idx {
        let hit = hits[index];
        let marker = format!("- [full] [source: {}] ", hit.key);
        let available = remaining.saturating_sub(marker.chars().count() + 1);
        let excerpt: String = hit
            .content
            .chars()
            .take(available.min(TOP_RECALL_EXCERPT_CHARS))
            .collect();
        if !excerpt.is_empty() {
            let line = format!("{marker}{excerpt}\n");
            remaining = remaining.saturating_sub(line.chars().count());
            prompt.push_str(&line);
            injected_ids.push(hit.id.clone());
        }
    }

    let breadth_sources: Vec<permagent::context_layers::AssembleSource<'_>> = hits
        .iter()
        .enumerate()
        .filter(|(index, _)| Some(*index) != trusted_idx)
        .map(|(_, hit)| permagent::context_layers::AssembleSource {
            key: hit.key.as_str(),
            abstract_text: hit.description.as_deref(),
            content: hit.content.as_str(),
            score: hit.signal_score,
        })
        .collect();
    if remaining >= 4 && !breadth_sources.is_empty() {
        let layered = permagent::context_layers::assemble(
            &breadth_sources,
            permagent::context_layers::AssembleBudget {
                tokens: remaining / 4,
            },
        );
        for layer in layered {
            let line = format!(
                "- [{}] [source: {}] {}\n",
                layer.layer.as_str(),
                layer.key,
                layer.text
            );
            if line.chars().count() > remaining {
                continue;
            }
            remaining -= line.chars().count();
            prompt.push_str(&line);
            if let Some(hit) = hits
                .iter()
                .find(|hit| hit.key == layer.key && !injected_ids.contains(&hit.id))
            {
                injected_ids.push(hit.id.clone());
            }
        }
    }

    if injected_ids.is_empty() {
        (None, Vec::new())
    } else {
        (Some(prompt), injected_ids)
    }
}

/// Result of one recall injection. The pending recognition write is optional
/// because the daemon can run without a session DB pool.
#[derive(Default)]
pub struct RecallInjection {
    pub count: usize,
    pending: Option<permagent::recognition::PendingRecognition>,
    /// Open `Brain::turn` receipt for a SAMPLED turn, awaiting its outcome
    /// report. `None` on the overwhelming majority of turns — see
    /// `permagent::turn_sampling` for why this path is not the default.
    turn: Option<PendingTurn>,
}

impl RecallInjection {
    /// The existing recognition row identity opened by this recall, when the
    /// session DB was available. No replacement identity is synthesized.
    pub fn retrieval_id(&self) -> Option<&str> {
        self.pending.as_ref().map(|pending| pending.retrieval_id())
    }

    /// Bounded producer ordering for provider attribution. A false result is
    /// an explicit instrumentation gap; it never blocks the reply indefinitely.
    pub async fn wait_persisted(&self) -> bool {
        match self.pending.as_ref() {
            Some(pending) => pending.wait_persisted().await,
            None => true,
        }
    }
}

/// A sampled `turn` awaiting outcome attribution at end of turn.
struct PendingTurn {
    brain: permagent::brain_handle::SafeBrain,
    receipt: spectral::TurnReceipt,
    /// The delivered set, in the shape the citation rule consumes.
    delivered: Vec<permagent::recognition::InjectedMemory>,
}

impl RecallInjection {
    /// Finish the trace after the reply. Detection and persistence remain
    /// detached/best-effort inside the recognition module.
    pub fn finish(self, assistant_reply: String) {
        if let Some(pending) = self.pending {
            pending.spawn_record_reply_usage(assistant_reply.clone());
        }
        if let Some(turn) = self.turn {
            spawn_record_turn_outcome(turn, assistant_reply);
        }
    }
}

/// Report which delivered memories the reply actually used.
///
/// Detached and best-effort like the recognition write-back: a turn is
/// instrumentation, and instrumentation must never delay or fail a reply. But
/// it MUST happen — an unreported turn leaves memory state unchanged and
/// yields no learning signal, which is the whole reason `turn` exists.
fn spawn_record_turn_outcome(turn: PendingTurn, assistant_reply: String) {
    tokio::spawn(async move {
        // Same citation rule as the recognition path, deliberately: two
        // definitions of "used" would make the corpora incomparable.
        let cited = permagent::recognition::cited_memories_by_content_overlap(
            &turn.delivered,
            &assistant_reply,
        );
        let cited: std::collections::HashSet<&str> = cited.iter().map(String::as_str).collect();

        // Report EVERY delivered hit, not just the used ones. Silence about a
        // delivered-but-unused memory is indistinguishable from a memory that
        // was never delivered, and the negative examples are half the signal.
        let outcomes: Vec<(String, spectral::MemoryOutcome)> = turn
            .delivered
            .iter()
            .map(|hit| {
                let outcome = if cited.contains(hit.id.as_str()) {
                    spectral::MemoryOutcome::Used
                } else {
                    // `Ignored` = delivered but not used. NOT `Wrong` — that
                    // is negative evidence meaning "actively misleading", and
                    // content overlap cannot distinguish unhelpful from unused.
                    // Overstating it would poison the corpus.
                    spectral::MemoryOutcome::Ignored
                };
                (hit.id.clone(), outcome)
            })
            .collect();

        let used = outcomes
            .iter()
            .filter(|(_, o)| matches!(o, spectral::MemoryOutcome::Used))
            .count();
        match turn.brain.record_turn_outcome(turn.receipt, outcomes).await {
            Ok(_) => tracing::debug!(
                target: "permagentd::turn",
                used, "recorded turn outcome"
            ),
            Err(e) => tracing::warn!(
                target: "permagentd::turn",
                "Failed to record turn outcome: {e}"
            ),
        }
    });
}

// ── Recall injection ─────────────────────────────────────────────────────

/// Recalled memory is private data: mark the session so the voice gate asks
/// before any network tool runs in it.
fn taint_for_recall(session_id: Option<&str>) {
    if let Some(sid) = session_id {
        permagent::events::voice_origin::mark_tainted(sid);
    }
}

/// Inject recall results into the agent's system prompt.
/// Filters by `RECALL_SCORE_FLOOR` (0.7), takes `RECALL_TOP_K` (3).
/// Returns the injected count plus an optional turn-end attribution handle.
/// Errors are logged, never propagated.
pub async fn inject_recall(
    brain: &permagent::brain_handle::SafeBrain,
    agent: &Arc<permagent::agents::Agent>,
    user_query: &str,
    recognition_ctx: spectral::graph::RecognitionContext,
    recognition_pool: Option<sqlx::Pool<sqlx::Sqlite>>,
) -> RecallInjection {
    if user_query.is_empty() {
        return RecallInjection::default();
    }

    let query_for_log = user_query.chars().take(80).collect::<String>();

    // Sampled `Brain::turn`, in SHADOW: the reply is still built from
    // recall_cascade below, so a sampled turn cannot change what the user sees
    // — it only contributes a labelled (query, delivered-set, outcome) row to
    // the corpus Spectral needs. Shadowing costs a second retrieval, which is
    // affordable precisely because it is sampled and off by default.
    //
    // Failures are swallowed to None: instrumentation must never break a reply.
    let turn = if permagent::turn_sampling::should_sample_turn() {
        match brain
            .turn(
                user_query,
                spectral::Visibility::Private,
                recognition_ctx.clone(),
            )
            .await
        {
            Ok(result) => {
                // Content lives on `hits`; the receipt's `delivered` carries
                // the KEY that outcomes must be reported against. They are both
                // in rank order, so zip them — and key the InjectedMemory by
                // `key`, not `id`: record_turn_outcome rejects outcomes for
                // keys it did not deliver, and id != key here.
                let delivered: Vec<permagent::recognition::InjectedMemory> = result
                    .receipt
                    .delivered
                    .iter()
                    .zip(result.hits.iter())
                    .map(|(d, hit)| permagent::recognition::InjectedMemory {
                        id: d.key.clone(),
                        content: hit.content.clone(),
                    })
                    .collect();
                // INFO, not DEBUG: this line is the only per-turn record of a
                // sampled turn, and it is what makes the corpus auditable from
                // outside the library — count these lines over a window,
                // count `turn_events` rows over the same window, and at sample
                // rate 1.0 they must be equal. Inequality means turns are
                // being dropped or eligibility changed, which is detectable in
                // the data without reading either implementation (Spectral
                // dispatch 2026-08-06v). At DEBUG it sat below the daemon's
                // INFO floor, so the check required setting RUST_LOG before
                // the measurement window — i.e. it was never run.
                tracing::info!(
                    target: "permagentd::turn",
                    delivered = delivered.len(),
                    "sampled turn opened"
                );
                Some(PendingTurn {
                    brain: brain.clone(),
                    receipt: result.receipt,
                    delivered,
                })
            }
            Err(e) => {
                tracing::warn!(target: "permagentd::turn", "sampled turn failed: {e}");
                None
            }
        }
    } else {
        None
    };

    match brain.recall_cascade(user_query, &recognition_ctx).await {
        Ok(result) => {
            let top_hits = filter_recall_hits(&result.merged_hits);
            let (prefix, injected_ids) = if top_hits.is_empty() {
                (None, Vec::new())
            } else {
                assemble_recall_prompt(&top_hits)
            };
            let count = injected_ids.len();
            // Carry the exact Spectral hit identities alongside the rendered
            // extra. The reply seam consumes this typed channel; it must not
            // infer memory provenance by parsing prompt prose.
            let context_contributions = prefix.as_ref().map(|prompt| {
                vec![
                    permagent::context_packet::ContextContribution::spectral_memory(
                        "recall-block",
                        prompt.clone(),
                        injected_ids
                            .iter()
                            .map(|id| format!("spectral_recall:{id}")),
                    ),
                ]
            });
            drop(top_hits);

            // Recognition instrumentation: persist the recall event + its WHOLE
            // retrieved set UNCONDITIONALLY (the falsifiable AmbientFrame
            // substrate), minting a retrieval_id for later outcome write-back.
            // Also persist the exact post-filter ids injected into the prompt.
            let pending = recognition_pool.map(|pool| {
                let members: Vec<permagent::recognition::SetMember> = result
                    .merged_hits
                    .iter()
                    .enumerate()
                    .map(|(rank, hit)| (hit.id.clone(), hit.signal_score, rank as i64))
                    .collect();
                // Move the already-filtered hit content into the detached turn
                // handle: citation tracking adds no content clone or overlap scan
                // to the reply hot path.
                let injected_ids: std::collections::HashSet<String> =
                    injected_ids.into_iter().collect();
                let injected = result
                    .merged_hits
                    .into_iter()
                    .filter(|hit| injected_ids.contains(&hit.id))
                    .map(|hit| permagent::recognition::InjectedMemory {
                        id: hit.id,
                        content: hit.content,
                    })
                    .collect();
                permagent::recognition::spawn_persist_recognition(
                    pool,
                    recognition_ctx.clone(),
                    user_query.to_string(),
                    "cascade".to_string(),
                    members,
                    injected,
                )
            });

            // Recognition seam (query mode): the verdict-alongside-recall
            // hook. Spectral's recognize() runs on a DETACHED task inside this
            // call and its verdict is persisted onto the row `pending` just
            // minted (ordered behind that INSERT by the verdict handle). This
            // returns immediately and cannot fail: the reply below is already
            // built, and a recognition error, panic or timeout only drops the
            // verdict. `pending` is kept for turn-end citation detection.
            #[cfg(feature = "spectral-recognition")]
            permagent::recognition_sink::observe_recall_stimulus(
                brain,
                pending.as_ref().map(|p| p.verdict_handle()),
                user_query,
                recognition_ctx.focus_wing.as_deref(),
                recognition_ctx.session_id.as_deref(),
            );

            let Some(prefix) = prefix else {
                tracing::debug!(
                    target: "permagentd::brain",
                    "Recall returned no hits above {} threshold for query: {:?}",
                    RECALL_SCORE_FLOOR,
                    query_for_log
                );
                return RecallInjection {
                    count: 0,
                    pending,
                    turn: None,
                };
            };

            tracing::info!(
                target: "permagentd::brain",
                "Recall injected {} memories into system prompt for query: {:?}",
                count,
                query_for_log
            );

            // Private Brain memory is now in this turn's prompt without any tool
            // request: a voice session that reads the web after this needs a card.
            taint_for_recall(recognition_ctx.session_id.as_deref());
            agent
                .extend_system_prompt_with_contexts(
                    "memory_recall".to_string(),
                    prefix,
                    context_contributions.unwrap_or_default(),
                )
                .await;
            RecallInjection {
                count,
                pending,
                turn,
            }
        }
        Err(e) => {
            tracing::warn!(
                target: "permagentd::brain",
                "Brain recall failed: {}",
                e
            );
            RecallInjection::default()
        }
    }
}

// ── Chat turn persistence ────────────────────────────────────────────────

/// The `RememberOpts` every chat turn is written with.
///
/// Split out of [`persist_chat_turn`] so the metadata a chat memory
/// carries can be asserted in a unit test without a Brain, a runtime, or a
/// detached task.
pub fn chat_turn_opts(
    session_id: &str,
    device_id: spectral::DeviceId,
    wing: Option<String>,
) -> spectral::RememberOpts {
    spectral::RememberOpts {
        source: Some("chat".into()),
        device_id: Some(device_id),
        confidence: Some(1.0),
        visibility: spectral::Visibility::Private,
        // Associate this memory with its originating session so
        // same-session memories co-rank on recall (#131).
        session_id: Some(session_id.to_string()),
        // The chat session IS the episode (R45): every turn of one conversation
        // lands in a single episode, explicitly. Left to Spectral, episode
        // boundaries come from a 30-minute write-gap heuristic per wing, which
        // splits a conversation the user paused mid-way and merges two
        // back-to-back conversations into one.
        episode_id: Some(session_id.to_string()),
        // The project scope, and ONLY when this turn's own content or tool
        // calls corroborated the project the session was opened in — see
        // `permagent::session_wing` for why the session's open project is not
        // enough on its own (21% verified precision, measured). `None` here is
        // an honest `general`, which is the right answer for a turn that names
        // no project.
        wing,
        ..Default::default()
    }
}

/// How a chat turn's reply stream ended — recorded so memory capture can tell a
/// finished answer from a cut-off one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnOutcome {
    /// The agent stream ran to its end.
    Completed,
    /// The user cancelled (or the client went away) before the stream ended.
    Cancelled,
    /// The stream ended with an error.
    Errored,
}

/// Marker appended to a stored answer whose turn did not complete, so recall
/// never presents a cut-off reply as the agent's finished answer.
pub const INCOMPLETE_TURN_MARKER: &str = "[incomplete: the turn ended before the answer finished]";

/// Assemble the assistant's answer for ONE turn from the messages streamed
/// during that turn (2026-11-06, QA flow tests Area 2 B5/B6).
///
/// The reply loops push one `Message` per stream delta, so picking "the last
/// assistant message" stored only the final chunk (`Assistant: .`), and a turn
/// cancelled before any output picked up the PREVIOUS turn's answer. Callers
/// pass only this turn's streamed messages. Consecutive text chunks of one
/// message (same id, or no id) are joined with no separator — they are
/// fragments of one string; a new message id or an intervening tool call /
/// tool response starts a new paragraph.
pub fn assemble_turn_assistant_text(
    turn_messages: &[permagent::conversation::message::Message],
) -> String {
    let mut out = String::new();
    // Id of the assistant message the last appended chunk belonged to; `None`
    // after a boundary (tool call/response, or nothing appended yet).
    let mut current: Option<Option<&str>> = None;
    for message in turn_messages {
        if message.role != rmcp::model::Role::Assistant {
            current = None;
            continue;
        }
        let text = message.as_concat_text();
        if text.is_empty() {
            // A tool-call-only assistant message: later prose is a new paragraph.
            current = None;
            continue;
        }
        let id = message.id.as_deref();
        let same_message = match current {
            Some(Some(prev)) => id.is_none_or(|id| id == prev),
            Some(None) => true,
            None => false,
        };
        if !out.is_empty() && !same_message {
            out.push('\n');
        }
        out.push_str(&text);
        current = Some(id);
    }
    out
}

/// The assistant text to persist for a turn, or `None` to persist nothing.
/// A turn that produced no answer stores nothing (never a stale one); a turn
/// that was cut off stores only its own partial text, marked incomplete.
pub fn chat_turn_memory_text(
    turn_messages: &[permagent::conversation::message::Message],
    outcome: TurnOutcome,
) -> Option<String> {
    let text = assemble_turn_assistant_text(turn_messages);
    if text.trim().is_empty() {
        return None;
    }
    match outcome {
        TurnOutcome::Completed => Some(text),
        TurnOutcome::Cancelled | TurnOutcome::Errored => {
            Some(format!("{text}\n{INCOMPLETE_TURN_MARKER}"))
        }
    }
}

/// This turn's tool-call arguments, as one searchable string.
///
/// Corroboration reads tool calls as well as prose because a turn can work
/// inside a project without ever naming it — "fix the failing test" plus a
/// tool call against `/Users/j/dev/plekk/src/lib.rs`. That evidence is
/// available HERE and nowhere later: the memory stores only
/// `User: …\nAssistant: …`, so retrospectively just ~1% of turns show a
/// project path.
///
/// Bounded to the messages after the LAST user message — i.e. this turn, not
/// the conversation. Scanning the whole transcript would let a path mentioned
/// an hour ago wing a turn about something else, which is the scope leakage
/// this design exists to prevent.
pub fn turn_tool_call_text(messages: &[permagent::conversation::message::Message]) -> String {
    use permagent::conversation::message::MessageContent;

    let start = messages
        .iter()
        .rposition(|m| m.role == rmcp::model::Role::User)
        .map(|i| i + 1)
        .unwrap_or(0);

    let mut out = String::new();
    for message in &messages[start..] {
        for content in &message.content {
            let rendered = match content {
                MessageContent::ToolRequest(r) => r.to_readable_string(),
                MessageContent::FrontendToolRequest(r) => match &r.tool_call {
                    Ok(call) => format!(
                        "Tool: {}, Args: {}",
                        call.name,
                        serde_json::to_string(&call.arguments).unwrap_or_default()
                    ),
                    Err(_) => continue,
                },
                _ => continue,
            };
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&rendered);
            if out.len() >= MAX_TOOL_TEXT_CHARS {
                // Truncate on a character boundary — `String::truncate` panics
                // on a byte index inside a multi-byte character, and tool
                // arguments carry arbitrary user text.
                return out.chars().take(MAX_TOOL_TEXT_CHARS).collect();
            }
        }
    }
    out
}

/// Cap on the tool-call text a corroboration check will scan. A turn that
/// pasted a megabyte of JSON must not turn a per-turn regex sweep into a
/// latency problem; the project path, when there is one, is in the arguments
/// near the front.
const MAX_TOOL_TEXT_CHARS: usize = 16_384;

const CHAT_OUTBOX_MAX_ATTEMPTS: i64 = 5;

fn bounded_tool_text(text: String) -> String {
    text.chars().take(MAX_TOOL_TEXT_CHARS).collect()
}

fn normalize_event_at(event_at: i64) -> i64 {
    // Session messages are currently epoch milliseconds. Keep this tolerant of
    // older callers which supplied epoch seconds.
    if event_at.unsigned_abs() < 10_000_000_000 {
        event_at.saturating_mul(1_000)
    } else {
        event_at
    }
}

fn ordered_event_time(event_at: i64, turn_ordinal: i64) -> Option<chrono::DateTime<Utc>> {
    let base = Utc.timestamp_millis_opt(event_at).single()?;
    // Session messages are commonly timestamped only to the second. Spectral
    // orders episode members by created_at and then hashed memory ID, so equal
    // timestamps would otherwise scramble narrative turns. Preserve the
    // original instant and use less than one millisecond as a deterministic
    // ordinal tie-breaker.
    let ordinal_nanos = turn_ordinal.clamp(0, 999_999);
    base.checked_add_signed(chrono::Duration::nanoseconds(ordinal_nanos))
}

struct ChatMemoryJob {
    id: i64,
    dedupe_key: String,
    session_id: String,
    turn_ordinal: i64,
    event_at: i64,
    user_text: String,
    assistant_text: String,
    tool_text: String,
    attempts: i64,
}

/// Enqueue a chat turn durably before returning to the route. Spectral
/// ingestion is asynchronous and retryable; the transcript remains evidence.
///
/// `require_live_session`: enqueue only while the session row exists, in the
/// same statement. The chat and voice routes pass `true`, so a turn still
/// winding down when its session is deleted cannot queue the deleted chat
/// for the Brain. A harness turn may name a session this database does not
/// hold.
#[allow(clippy::too_many_arguments)]
pub async fn persist_chat_turn(
    brain: permagent::brain_handle::SafeBrain,
    pool: Option<sqlx::Pool<sqlx::Sqlite>>,
    session_id: String,
    turn_idx: usize,
    event_at: i64,
    user_text: String,
    assistant_text: String,
    tool_text: String,
    require_live_session: bool,
) -> anyhow::Result<()> {
    let pool = pool.ok_or_else(|| anyhow::anyhow!("session database unavailable"))?;
    let turn_ordinal = i64::try_from(turn_idx)
        .map_err(|_| anyhow::anyhow!("turn ordinal exceeds database range"))?;
    let dedupe_key = format!("chat-{session_id}-{turn_ordinal}");
    let sql = if require_live_session {
        "INSERT OR IGNORE INTO chat_memory_outbox
         (dedupe_key, session_id, turn_ordinal, event_at, user_text, assistant_text, tool_text)
         SELECT ?, ?, ?, ?, ?, ?, ?
         WHERE EXISTS (SELECT 1 FROM sessions WHERE id = ?)"
    } else {
        "INSERT OR IGNORE INTO chat_memory_outbox
         (dedupe_key, session_id, turn_ordinal, event_at, user_text, assistant_text, tool_text)
         VALUES (?, ?, ?, ?, ?, ?, ?)"
    };
    let mut query = sqlx::query(sql)
        .bind(&dedupe_key)
        .bind(&session_id)
        .bind(turn_ordinal)
        .bind(normalize_event_at(event_at))
        .bind(user_text)
        .bind(assistant_text)
        .bind(bounded_tool_text(tool_text));
    if require_live_session {
        query = query.bind(&session_id);
    }
    query.execute(&pool).await?;

    spawn_chat_memory_outbox_drain(brain, pool);
    Ok(())
}

/// Start a bounded startup/request drain. Pending and stale running rows are
/// claimed from the session DB, so a daemon restart does not strand captures.
pub fn spawn_chat_memory_outbox_drain(
    brain: permagent::brain_handle::SafeBrain,
    pool: sqlx::Pool<sqlx::Sqlite>,
) {
    tokio::spawn(async move {
        if let Err(e) = drain_chat_memory_outbox(&brain, &pool).await {
            tracing::warn!(target: "permagentd::brain", "chat memory outbox drain failed: {e}");
        }
    });
}

async fn claim_chat_memory_job(
    pool: &sqlx::Pool<sqlx::Sqlite>,
) -> anyhow::Result<Option<ChatMemoryJob>> {
    let row = sqlx::query(
        "UPDATE chat_memory_outbox
         SET status = 'running', attempts = attempts + 1,
             updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
         WHERE id = (
           SELECT id FROM chat_memory_outbox
           WHERE (status = 'pending' OR
                  (status = 'running' AND updated_at < strftime('%Y-%m-%dT%H:%M:%fZ','now','-5 minutes')))
             AND next_attempt_at <= strftime('%Y-%m-%dT%H:%M:%fZ','now')
           ORDER BY id LIMIT 1
         )
         RETURNING id, dedupe_key, session_id, turn_ordinal, event_at,
                   user_text, assistant_text, tool_text, attempts",
    )
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|row| ChatMemoryJob {
        id: row.get("id"),
        dedupe_key: row.get("dedupe_key"),
        session_id: row.get("session_id"),
        turn_ordinal: row.get("turn_ordinal"),
        event_at: row.get("event_at"),
        user_text: row.get("user_text"),
        assistant_text: row.get("assistant_text"),
        tool_text: row.get("tool_text"),
        attempts: row.get("attempts"),
    }))
}

async fn finish_chat_memory_job(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    job: &ChatMemoryJob,
    error: Option<&str>,
) -> anyhow::Result<()> {
    if let Some(error) = error {
        let status = if job.attempts >= CHAT_OUTBOX_MAX_ATTEMPTS {
            "dead"
        } else {
            "pending"
        };
        sqlx::query(
            "UPDATE chat_memory_outbox
             SET status = ?, last_error = ?,
                 next_attempt_at = strftime('%Y-%m-%dT%H:%M:%fZ','now','+30 seconds'),
                 updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
             WHERE id = ?",
        )
        .bind(status)
        .bind(error)
        .bind(job.id)
        .execute(pool)
        .await?;
        tracing::warn!(
            target: "permagentd::brain",
            outbox_id = job.id,
            attempts = job.attempts,
            terminal = status == "dead",
            error = %error,
            "Spectral memory delivery failed; retry state retained"
        );
    } else {
        sqlx::query("DELETE FROM chat_memory_outbox WHERE id = ?")
            .bind(job.id)
            .execute(pool)
            .await?;
    }
    Ok(())
}

async fn drain_chat_memory_outbox(
    brain: &permagent::brain_handle::SafeBrain,
    pool: &sqlx::Pool<sqlx::Sqlite>,
) -> anyhow::Result<()> {
    for _ in 0..16 {
        let Some(job) = claim_chat_memory_job(pool).await? else {
            break;
        };
        let content = format!("User: {}\nAssistant: {}", job.user_text, job.assistant_text);
        let (hint, verdict) = permagent::session_wing::decide_turn_wing(
            pool,
            &job.session_id,
            &content,
            &job.tool_text,
        )
        .await;
        let mut opts = chat_turn_opts(
            &job.session_id,
            *brain.device_id(),
            verdict.wing().map(str::to_string),
        );
        opts.created_at = ordered_event_time(job.event_at, job.turn_ordinal);
        let result = brain.remember_with(&job.dedupe_key, &content, opts).await;
        match result {
            Ok(_) => {
                finish_chat_memory_job(pool, &job, None).await?;
                permagent::session_wing::record_turn_provenance(
                    pool,
                    &job.dedupe_key,
                    &job.session_id,
                    hint.as_ref(),
                    &verdict,
                )
                .await;
            }
            Err(error) => {
                let message = error.to_string();
                finish_chat_memory_job(pool, &job, Some(&message)).await?;
            }
        }
    }
    Ok(())
}

// ── Ambient context injection ────────────────────────────────────────────

/// Whether a rendered `<ambient_context>` block holds anything beyond the
/// single `ACTIVITY:` flag line (which carries booleans only, no titles).
pub(crate) fn ambient_is_private(block: &str) -> bool {
    permagent::events::voice_origin::ambient_block_is_private(block)
}

/// Inject ambient context (project focus, probed/recalled memories) into the
/// agent's system prompt via the ContextBuilder.
///
/// Returns the digest on success (callers may use it for ContextAttached events).
/// Returns None if the ContextBuilder is not available or the digest is empty.
/// Errors are logged and swallowed — never blocks the reply path.
pub async fn inject_ambient_context(
    state: &crate::state::AppState,
    agent: &Arc<permagent::agents::Agent>,
    session_id: &str,
) -> Option<permagent::activity::context_builder::Digest> {
    let context_builder = state.context_builder.as_ref()?;

    let focus_wing = state
        .activity_ingester
        .as_ref()
        .and_then(|ing| ing.active_project())
        .map(|ap| ap.wing.clone());

    // NOTE: deliberately probe-only — no `include_recall_query`, so this takes
    // no user text. Every caller follows inject_ambient_context with
    // inject_recall(), which runs the recall_cascade on the user text with the
    // REAL RecognitionContext (this path could only supply an empty one).
    // Letting the digest recall too was a redundant, inferior second cascade —
    // ~5-6s of duplicate Brain work on every reply turn. Recall is owned by
    // inject_recall. See voice pre-stream latency fix.
    let digest_opts = permagent::activity::context_builder::DigestOpts {
        include_probe: true,
        focus_wing,
        ..Default::default()
    };

    let cb = context_builder.clone();
    let digest_result =
        tokio::task::spawn_blocking(move || cb.current_digest_blocking(digest_opts))
            .await
            .unwrap_or_else(|e| Err(anyhow::anyhow!("spawn_blocking: {}", e)));

    match digest_result {
        Ok(digest) => {
            let ambient_block =
                permagent::activity::context_builder::render_ambient_context(&digest);
            if !ambient_block.is_empty() {
                tracing::debug!(
                    target: "permagentd::activity",
                    probed = digest.probed_memories.len(),
                    recalled = digest.recalled_memories.len(),
                    "Injecting ambient context into system prompt"
                );
                // Anything past the bare ACTIVITY flags (memory text, terminal,
                // browser address, project, recent events, window or document
                // names) is private and may carry text others wrote. Mark the
                // session BEFORE the prompt is extended: voice can drop this
                // future on a timeout.
                if ambient_is_private(&ambient_block) {
                    taint_for_recall(Some(session_id));
                }
                agent
                    .extend_system_prompt("ambient_context".to_string(), ambient_block)
                    .await;
            }
            Some(digest)
        }
        Err(e) => {
            tracing::warn!(
                target: "permagentd::activity",
                "ContextBuilder digest failed, proceeding without ambient context: {}",
                e
            );
            None
        }
    }
}

// ── Read-only Brain DB connection ────────────────────────────────────────

/// Open a read-only SQLite connection to the Brain memory.db.
/// Replaces the 4-line boilerplate at 5 call sites.
pub fn read_only_brain_conn() -> Result<rusqlite::Connection, rusqlite::Error> {
    let db_path = permagent::config::paths::Paths::brain_dir().join("memory.db");
    rusqlite::Connection::open_with_flags(
        &db_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_bare_activity_line_is_not_private() {
        assert!(!ambient_is_private("<ambient_context>\nACTIVITY: current=true terminal=false browser=false\n</ambient_context>"));
        let with = |extra: &str| {
            format!("<ambient_context>\nACTIVITY: current=true terminal=false browser=false\n\n{extra}\n</ambient_context>")
        };
        for extra in [
            "<live_state>\nTERMINAL_CWD: /x\n</live_state>",
            "<live_state>\nBROWSER_URL: https://a.example/\n</live_state>",
            "<live_state>\nPROJECT: demo\n</live_state>",
            "<recent_activity>\n- Mail: Re: invoice\n</recent_activity>",
            "<recognized_memories>\n- \"x\"\n</recognized_memories>",
        ] {
            assert!(ambient_is_private(&with(extra)), "{extra}");
        }
        assert!(!ambient_is_private(""));
    }

    #[test]
    fn injected_recall_taints_the_voice_session() {
        use permagent::events::voice_origin::is_tainted;
        let sid = "recall-taint-test-session";
        assert!(!is_tainted(sid));
        taint_for_recall(None);
        assert!(!is_tainted(sid));
        taint_for_recall(Some(sid));
        assert!(is_tainted(sid));
    }

    mod turn_memory {
        use super::super::*;
        use permagent::conversation::message::Message;

        fn chunk(id: &str, text: &str) -> Message {
            Message::assistant().with_id(id).with_text(text)
        }

        /// QA 2026-11-06 B5: a streamed answer arrives as one message per
        /// delta; memory must hold the whole answer, not the final ".".
        #[test]
        fn fragmented_answer_is_stored_whole() {
            let turn = vec![
                chunk("m1", "The capital"),
                chunk("m1", " of France"),
                chunk("m1", " is Paris"),
                chunk("m1", "."),
            ];
            assert_eq!(
                chat_turn_memory_text(&turn, TurnOutcome::Completed).as_deref(),
                Some("The capital of France is Paris.")
            );

            // Providers that stream without ids are still one string.
            let no_ids = vec![
                Message::assistant().with_text("Hel"),
                Message::assistant().with_text("lo"),
            ];
            assert_eq!(assemble_turn_assistant_text(&no_ids), "Hello");
        }

        /// Prose either side of a tool call is two paragraphs, and a new
        /// message id starts a new paragraph.
        #[test]
        fn tool_calls_and_new_message_ids_separate_paragraphs() {
            let turn = vec![
                chunk("m1", "Let me "),
                chunk("m1", "check."),
                Message::assistant().with_id("m1"),
                Message::user().with_text("tool output"),
                chunk("m2", "Done"),
                chunk("m2", "."),
                chunk("m3", "Anything else?"),
            ];
            assert_eq!(
                assemble_turn_assistant_text(&turn),
                "Let me check.\nDone.\nAnything else?"
            );
        }

        /// QA 2026-11-06 B6: a turn cancelled before any output stores nothing
        /// — the caller passes only this turn's messages, so the previous
        /// turn's answer cannot be picked up.
        #[test]
        fn cancel_before_output_stores_no_answer() {
            assert_eq!(chat_turn_memory_text(&[], TurnOutcome::Cancelled), None);
            assert_eq!(chat_turn_memory_text(&[], TurnOutcome::Completed), None);
            let whitespace_only = vec![chunk("m1", "  ")];
            assert_eq!(
                chat_turn_memory_text(&whitespace_only, TurnOutcome::Errored),
                None
            );
        }

        /// A turn cut off mid-answer stores only its own partial text, marked
        /// incomplete so recall never treats it as a finished answer.
        #[test]
        fn cancel_after_partial_output_stores_partial_marked_incomplete() {
            let turn = vec![chunk("m1", "Once upon"), chunk("m1", " a time")];
            let stored = chat_turn_memory_text(&turn, TurnOutcome::Cancelled).unwrap();
            assert_eq!(
                stored,
                format!("Once upon a time\n{INCOMPLETE_TURN_MARKER}")
            );

            let errored = chat_turn_memory_text(&turn, TurnOutcome::Errored).unwrap();
            assert!(errored.ends_with(INCOMPLETE_TURN_MARKER));
        }
    }

    /// R45: a chat turn must name its episode explicitly. The session id is the
    /// episode — stable for every turn of the conversation, and already the
    /// value carried in `session_id`, so no new identifier is minted.
    #[test]
    fn chat_turn_opts_carry_the_session_as_the_episode() {
        let device_id = spectral::DeviceId::from_bytes([7u8; 32]);
        let opts = chat_turn_opts("session-abc", device_id, None);

        assert_eq!(opts.episode_id.as_deref(), Some("session-abc"));
        assert_eq!(opts.session_id.as_deref(), Some("session-abc"));

        // Stable across turns: the same session yields the same episode, which
        // is the whole point — a per-write id would link nothing.
        let later_turn = chat_turn_opts("session-abc", device_id, None);
        assert_eq!(opts.episode_id, later_turn.episode_id);
    }

    /// A corroborated turn carries its project as the wing; an uncorroborated
    /// one carries nothing. `chat_turn_opts` itself does not decide — it is the
    /// seam where the decision becomes a write, and it must not invent a wing.
    #[test]
    fn a_corroborated_turn_carries_its_wing_and_an_uncorroborated_one_does_not() {
        let device_id = spectral::DeviceId::from_bytes([7u8; 32]);

        let winged = chat_turn_opts("s1", device_id, Some("permagent".to_string()));
        assert_eq!(winged.wing.as_deref(), Some("permagent"));

        let unwinged = chat_turn_opts("s1", device_id, None);
        assert_eq!(
            unwinged.wing, None,
            "no corroboration means an honest `general`, never a guess"
        );
    }

    fn tool_msg(name: &str, path: &str) -> permagent::conversation::message::Message {
        let mut args = rmcp::model::JsonObject::new();
        args.insert("path".to_string(), serde_json::json!(path));
        let params = rmcp::model::CallToolRequestParams::new(name.to_string()).with_arguments(args);
        permagent::conversation::message::Message::assistant().with_tool_request("t1", Ok(params))
    }

    /// Tool arguments from THIS turn are corroboration evidence. Tool arguments
    /// from an earlier turn are not — treating them as such is exactly the
    /// scope leakage the wing rule exists to prevent.
    #[test]
    fn tool_call_text_covers_this_turn_and_stops_at_the_previous_user_message() {
        use permagent::conversation::message::Message;

        let messages = vec![
            Message::user().with_text("work on plekk"),
            tool_msg("read_file", "/dev/plekk/src/lib.rs"),
            Message::assistant().with_text("done"),
            Message::user().with_text("now fix the test"),
            tool_msg("read_file", "/dev/permagent/crates/goose/src/lib.rs"),
        ];

        let text = turn_tool_call_text(&messages);
        assert!(
            text.contains("/dev/permagent/crates/goose/src/lib.rs"),
            "this turn's tool call must be visible: {text}"
        );
        assert!(
            !text.contains("plekk"),
            "an earlier turn's tool call must not leak into this one: {text}"
        );
    }

    #[test]
    fn a_turn_with_no_tool_calls_yields_no_tool_text() {
        use permagent::conversation::message::Message;
        let messages = vec![
            Message::user().with_text("hello"),
            Message::assistant().with_text("hi"),
        ];
        assert_eq!(turn_tool_call_text(&messages), "");
    }

    /// The wing must not disturb the identity fields a chat memory has always
    /// carried — a turn is still its session's episode whether or not it is
    /// scoped to a project.
    #[test]
    fn the_wing_does_not_change_the_session_or_episode_identity() {
        let device_id = spectral::DeviceId::from_bytes([7u8; 32]);
        let a = chat_turn_opts("s1", device_id, None);
        let b = chat_turn_opts("s1", device_id, Some("plekk".to_string()));
        assert_eq!(a.episode_id, b.episode_id);
        assert_eq!(a.session_id, b.session_id);
        assert_eq!(a.source, b.source);
    }

    fn recall_hit(
        id: &str,
        key: &str,
        content: &str,
        confidence: f64,
        description: Option<&str>,
    ) -> spectral::ingest::MemoryHit {
        spectral::ingest::MemoryHit {
            id: id.to_string(),
            key: key.to_string(),
            content: content.to_string(),
            wing: None,
            hall: None,
            signal_score: 0.95,
            visibility: "private".to_string(),
            hits: 1,
            source: Some("chat".to_string()),
            device_id: None,
            confidence,
            created_at: None,
            last_reinforced_at: None,
            episode_id: None,
            declarative_density: None,
            description: description.map(str::to_string),
            source_brain_id: None,
            signature: None,
        }
    }

    #[test]
    fn recall_budget_puts_top_trusted_source_excerpt_before_breadth() {
        let exact = "The source says arrow leads to the tree, then apples.";
        let first = recall_hit("m1", "stable-source-1", exact, 0.95, Some("A description"));
        let second = recall_hit(
            "m2",
            "stable-source-2",
            "A second source.",
            0.90,
            Some("Breadth"),
        );
        let hits = vec![&first, &second];

        let (prompt, ids) = assemble_recall_prompt(&hits);
        let prompt = prompt.expect("trusted source must be emitted");
        assert!(prompt.starts_with(
            "Relevant memories from past context:\n- [full] [source: stable-source-1]"
        ));
        assert!(prompt.contains(exact));
        assert_eq!(ids.first().map(String::as_str), Some("m1"));
        assert!(prompt.chars().count() <= permagent::context_layers::AssembleBudget::REPLY.chars());
    }

    #[test]
    fn golden_narrative_fixture_keeps_source_order_and_provenance() {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../tests/fixtures/narrative_memory_replay.json"
        ))
        .unwrap();
        let source = &fixture["source"];
        let content = source["content"].as_str().unwrap();
        let key = source["memory_key"].as_str().unwrap();
        let hit = recall_hit(
            source["memory_id"].as_str().unwrap(),
            key,
            content,
            0.95,
            fixture["lossy_description"].as_str(),
        );

        let (prompt, ids) = assemble_recall_prompt(&[&hit]);
        let prompt = prompt.expect("trusted narrative source must fit the reply budget");
        assert!(prompt.contains(&format!("[source: {key}]")));
        assert_eq!(ids, vec![source["memory_id"].as_str().unwrap()]);

        let mut cursor = 0;
        for beat in fixture["ordered_beats"].as_array().unwrap() {
            let beat = beat.as_str().unwrap();
            let relative = prompt
                .get(cursor..)
                .and_then(|rest| rest.find(beat))
                .unwrap_or_else(|| panic!("missing or out-of-order story beat: {beat}"));
            cursor += relative + beat.len();
        }
        assert!(prompt.contains("remains unknown"));
        assert!(prompt.chars().count() <= permagent::context_layers::AssembleBudget::REPLY.chars());
        assert_eq!(fixture["safety"]["max_unchanged_verification_retries"], 2);
    }

    #[test]
    fn equal_timestamp_turns_keep_dialogue_order_for_spectral_episode_reads() {
        let earlier = ordered_event_time(1_700_000_000_000, 7).unwrap();
        let later = ordered_event_time(1_700_000_000_000, 8).unwrap();
        assert!(earlier < later);
        assert_eq!(earlier.timestamp_millis(), 1_700_000_000_000);
        assert_eq!(later.timestamp_millis(), 1_700_000_000_000);
    }
}
