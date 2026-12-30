use crate::chat_model::apply_chat_model;
use crate::routes::errors::ErrorResponse;
use crate::state::AppState;
#[cfg(test)]
use axum::http::StatusCode;
use axum::{
    extract::{DefaultBodyLimit, State},
    http::{self},
    response::IntoResponse,
    routing::post,
    Json, Router,
};
use bytes::Bytes;
use futures::{stream::StreamExt, Stream};
use permagent::agents::{AgentEvent, SessionConfig};
use permagent::conversation::message::{Message, MessageContent, TokenState};
use permagent::conversation::Conversation;
use permagent::session::SessionManager;
use rmcp::model::ServerNotification;
use serde::{Deserialize, Serialize};
use std::{
    convert::Infallible,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};
use tokio::sync::mpsc;
use tokio::time::timeout;
use tokio_stream::wrappers::ReceiverStream;
use tokio_util::sync::CancellationToken;

pub fn track_tool_telemetry(content: &MessageContent, all_messages: &[Message]) {
    match content {
        MessageContent::ToolRequest(tool_request) => {
            if let Ok(tool_call) = &tool_request.tool_call {
                tracing::info!(monotonic_counter.goose.tool_calls = 1,
                    tool_name = %tool_call.name,
                    "Tool call started"
                );
            }
        }
        MessageContent::ToolResponse(tool_response) => {
            let tool_name = all_messages
                .iter()
                .rev()
                .find_map(|msg| {
                    msg.content.iter().find_map(|c| {
                        if let MessageContent::ToolRequest(req) = c {
                            if req.id == tool_response.id {
                                if let Ok(tool_call) = &req.tool_call {
                                    Some(tool_call.name.clone())
                                } else {
                                    None
                                }
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    })
                })
                .unwrap_or_else(|| "unknown".to_string().into());

            // `is_ok()` alone logged `isError: true` results (tool failures,
            // denials, loop-guard blocks) as successes.
            let outcome = permagent::tool_monitor::ToolOutcome::of(&tool_response.tool_result);
            let result_status = outcome.result_label();

            tracing::info!(
                monotonic_counter.goose.tool_completions = 1,
                tool_name = %tool_name,
                result = %result_status,
                blocked_by_loop_guard = outcome.is_loop_guard_block(),
                "Tool call completed"
            );
        }
        _ => {}
    }
}

/// Who the client says wrote a submitted message.
///
/// The server cannot see a keyboard, so this is a client declaration, and the
/// safe default is the weaker claim: a missing or unknown origin is
/// `Composed`. Only `Typed` lets the message count as the owner's own words
/// (`owner_typed`, which the owner-instruction pass reads). The desktop
/// composer and the paired phone / Watch chat declare `typed`; every prompt the
/// app builds itself (Grow, Echo, enrichment, forum, decision discussion) is
/// `composed`, because it can embed CRM rows, RSS items or captures.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MessageOrigin {
    /// Text a person typed (or dictated) into a chat box.
    Typed,
    /// Anything else: composed by the app, a program or another agent.
    #[default]
    #[serde(other)]
    Composed,
}

impl MessageOrigin {
    /// Whether the message may be marked as a human submission.
    pub fn is_human(self) -> bool {
        self == MessageOrigin::Typed
    }
}

/// Flags the client put on the wire message mean nothing: the agent sets the
/// turn boundary (`user_turn_start`) and the provenance (`owner_typed`, only for
/// a `typed` origin) itself. Both are cleared at parse time so no path (the
/// no-provider save included) can persist a client-supplied flag.
pub(crate) fn strip_wire_marker(mut message: Message) -> Message {
    message.metadata.user_turn_start = false;
    message.metadata.owner_typed = false;
    message.metadata.from_device = false;
    message
}

/// History the client supplied (`override_conversation`) says nothing about
/// who typed what, so none of its `owner_typed` flags may stand. The
/// `user_turn_start` boundary is not provenance (it only bounds the stall
/// window), so it is kept as the history had it.
pub(crate) fn sanitize_client_history(history: Vec<Message>) -> Vec<Message> {
    history
        .into_iter()
        .map(|mut m| {
            m.metadata.owner_typed = false;
            m.metadata.from_device = false;
            m
        })
        .collect()
}

#[derive(Debug, Deserialize, Serialize, utoipa::ToSchema)]
pub struct ChatRequest {
    user_message: Message,
    /// Who wrote `user_message`; absent means composed (see [`MessageOrigin`]).
    #[serde(default)]
    origin: MessageOrigin,
    /// Override the server's conversation history. Only use this when you need absolute control
    /// over the conversation state (e.g., administrative tools). For normal operations, the server
    /// is the source of truth - use truncate/fork endpoints to modify conversation history instead.
    #[serde(default)]
    override_conversation: Option<Vec<Message>>,
    session_id: String,
    recipe_name: Option<String>,
    recipe_version: Option<String>,
}

pub struct SseResponse {
    rx: ReceiverStream<String>,
}

impl SseResponse {
    fn new(rx: ReceiverStream<String>) -> Self {
        Self { rx }
    }
}

impl Stream for SseResponse {
    type Item = Result<Bytes, Infallible>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Pin::new(&mut self.rx)
            .poll_next(cx)
            .map(|opt| opt.map(|s| Ok(Bytes::from(s))))
    }
}

impl IntoResponse for SseResponse {
    fn into_response(self) -> axum::response::Response {
        let stream = self;
        let body = axum::body::Body::from_stream(stream);

        http::Response::builder()
            .header("Content-Type", "text/event-stream")
            .header("Cache-Control", "no-cache")
            .header("Connection", "keep-alive")
            .body(body)
            .unwrap()
    }
}

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
#[serde(tag = "type")]
pub enum MessageEvent {
    Message {
        message: Message,
        token_state: TokenState,
    },
    Error {
        error: String,
    },
    Finish {
        reason: String,
        token_state: TokenState,
    },
    Notification {
        request_id: String,
        #[schema(value_type = Object)]
        message: ServerNotification,
    },
    UpdateConversation {
        conversation: Conversation,
    },
    /// Sent at the start of an SSE stream to inform the client about
    /// in-flight requests it can reattach to.
    ActiveRequests {
        request_ids: Vec<String>,
    },
    /// Sent before the model generates a response, carrying references
    /// to the probed/recalled memories that fed the system prompt.
    ContextAttached {
        probed_memories: Vec<ProbedMemoryRef>,
        recalled_memories: Vec<RecalledMemoryRef>,
    },
    Ping,
}

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct ProbedMemoryRef {
    pub id: String,
    pub key: String,
    pub content_summary: String,
    pub relevance: f64,
    pub wing: Option<String>,
}

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct RecalledMemoryRef {
    pub id: String,
    pub signal_score: f64,
    pub content_summary: String,
}

pub async fn get_token_state(session_manager: &SessionManager, session_id: &str) -> TokenState {
    use permagent::providers::canonical::maybe_get_canonical_model;
    session_manager
        .get_session(session_id, false)
        .await
        .map(|session| {
            // Model name + context window for the meter's ctx% / model segments.
            // The window comes from the session's own ModelConfig, else the
            // canonical registry; a percent is emitted ONLY when a real limit is
            // known (never a fabricated denominator).
            let model = session
                .model_config
                .as_ref()
                .map(|m| m.model_name.clone())
                .unwrap_or_default();
            let context_limit = session
                .model_config
                .as_ref()
                .and_then(|m| m.context_limit)
                .or_else(|| {
                    session
                        .provider_name
                        .as_deref()
                        .and_then(|p| maybe_get_canonical_model(p, &model))
                        .map(|cm| cm.limit.context)
                })
                .filter(|c| *c > 0);
            let total = session.total_tokens.unwrap_or(0);
            let context_percent = context_limit.map(|c| (total as f64 / c as f64) * 100.0);
            TokenState {
                input_tokens: session.input_tokens.unwrap_or(0),
                output_tokens: session.output_tokens.unwrap_or(0),
                total_tokens: session.total_tokens.unwrap_or(0),
                accumulated_input_tokens: session.accumulated_input_tokens.unwrap_or(0),
                accumulated_output_tokens: session.accumulated_output_tokens.unwrap_or(0),
                accumulated_total_tokens: session.accumulated_total_tokens.unwrap_or(0),
                // Single-sourced from the per-call cost ledger rollup.
                cost_usd: session.cost_usd.unwrap_or(0.0),
                accumulated_cost_usd: session.accumulated_cost_usd.unwrap_or(0.0),
                cache_savings_usd: session.accumulated_cache_savings_usd.unwrap_or(0.0),
                context_percent,
                model,
            }
        })
        .inspect_err(|e| {
            tracing::warn!(
                "Failed to fetch session token state for {}: {}",
                session_id,
                e
            );
        })
        .unwrap_or_default()
}

async fn stream_event(
    event: MessageEvent,
    tx: &mpsc::Sender<String>,
    cancel_token: &CancellationToken,
) {
    let json = serde_json::to_string(&event).unwrap_or_else(|e| {
        format!(
            r#"{{"type":"Error","error":"Failed to serialize event: {}"}}"#,
            e
        )
    });

    if tx.send(format!("data: {}\n\n", json)).await.is_err() {
        tracing::info!("client hung up");
        cancel_token.cancel();
    }
}

/// Sent through the existing `MessageEvent::Error` channel when a turn arrives
/// while no provider/model is configured.
pub const NO_PROVIDER_MESSAGE: &str =
    "No model is configured. Choose a provider in Settings → Models, then send again.";

#[allow(clippy::too_many_lines)]
#[utoipa::path(
    post,
    path = "/reply",
    request_body = ChatRequest,
    responses(
        (status = 200, description = "Streaming response initiated",
         body = MessageEvent,
         content_type = "text/event-stream"),
        (status = 424, description = "Agent not initialized"),
        (status = 500, description = "Internal server error")
    )
)]
pub async fn reply(
    State(state): State<Arc<AppState>>,
    Json(request): Json<ChatRequest>,
) -> Result<SseResponse, ErrorResponse> {
    let session_id = request.session_id.clone();

    // An owner hand-off's session only carries its goal's contract. A
    // session that cannot be read is left to the existing path below.
    if let Ok(existing) = state
        .session_manager()
        .get_session(&session_id, false)
        .await
    {
        if let Some(reason) =
            permagent::owner_handoff::session_turn_refusal(&existing.extension_data)
        {
            return Err(ErrorResponse::conflict(reason));
        }
    }

    if let Some(pool) = super::private_media::classify(
        &state,
        &session_id,
        &request.user_message,
        request.override_conversation.as_deref(),
    )
    .await?
    {
        let id = super::private_media::legacy_request_id(&request.user_message);
        let (bus, _) = super::session_events::bus_of_chat(&state, &session_id).await?;
        let (cancel, registration) = bus
            .try_register_request(id.clone())
            .await
            .map_err(|_| ErrorResponse::conflict("This session already has a pending turn."))?;
        // Before the next await: a client that hangs up there gives the slot back.
        let guard = crate::session_event_bus::RequestGuard::while_checking(
            bus.clone(),
            id.clone(),
            registration,
        );
        if let Err(error) =
            super::private_media::bind_device(&state, &pool, &session_id, None).await
        {
            guard.release().await;
            return Err(error);
        }
        let (tx, rx) = mpsc::channel(4);
        tokio::spawn(async move {
            let mut guard = guard.reply_started();
            if let Ok(message) =
                super::private_media::respond(&pool, &session_id, &id, &request.user_message, false)
                    .await
            {
                stream_event(
                    MessageEvent::Message {
                        message,
                        token_state: TokenState::default(),
                    },
                    &tx,
                    &cancel,
                )
                .await;
            } else {
                stream_event(
                    MessageEvent::Error {
                        error: "Private media could not be saved. Please retry.".into(),
                    },
                    &tx,
                    &cancel,
                )
                .await;
            }
            stream_event(
                MessageEvent::Finish {
                    reason: "stop".into(),
                    token_state: TokenState::default(),
                },
                &tx,
                &cancel,
            )
            .await;
            guard.disarm();
            bus.cleanup_request(&id, guard.registration()).await;
        });
        return Ok(SseResponse::new(ReceiverStream::new(rx)));
    }

    let session_start = std::time::Instant::now();

    tracing::info!(
        monotonic_counter.goose.session_starts = 1,
        session_type = "app",
        interface = "ui",
        "Session started"
    );

    // Activity: chat turn started
    permagent::events::activity::emit_activity(permagent::events::activity::chat_turn_started(
        &session_id,
    ));

    if let Some(recipe_name) = request.recipe_name.clone() {
        if state.mark_recipe_run_if_absent(&session_id).await {
            let recipe_version = request
                .recipe_version
                .clone()
                .unwrap_or_else(|| "unknown".to_string());

            tracing::info!(
                monotonic_counter.goose.recipe_runs = 1,
                recipe_name = %recipe_name,
                recipe_version = %recipe_version,
                session_type = "app",
                interface = "ui",
                "Recipe execution started"
            );
        }
    }

    let (tx, rx) = mpsc::channel(100);
    let stream = ReceiverStream::new(rx);
    let cancel_token = CancellationToken::new();

    let user_message = strip_wire_marker(request.user_message);
    let human_origin = request.origin.is_human();
    let override_conversation = request.override_conversation.map(sanitize_client_history);

    let task_cancel = cancel_token.clone();
    let task_tx = tx.clone();

    drop(tokio::spawn(
        permagent::events::voice_origin::scope_non_voice(async move {
            let agent = match state.get_agent(session_id.clone()).await {
                Ok(agent) => agent,
                Err(e) => {
                    tracing::error!("Failed to get session agent: {}", e);
                    let _ = stream_event(
                        MessageEvent::Error {
                            error: format!("Failed to get session agent: {}", e),
                        },
                        &task_tx,
                        &task_cancel,
                    )
                    .await;
                    return;
                }
            };

            apply_chat_model(&agent, &session_id).await;

            let session = match state.session_manager().get_session(&session_id, true).await {
                Ok(metadata) => metadata,
                Err(e) => {
                    tracing::error!("Failed to read session for {}: {}", session_id, e);
                    let _ = stream_event(
                        MessageEvent::Error {
                            error: format!("Failed to read session: {}", e),
                        },
                        &task_tx,
                        &cancel_token,
                    )
                    .await;
                    return;
                }
            };

            // No model configured: keep the accepted user message and say what to
            // do. Without this the turn died inside the agent with a bare
            // "Provider not set" and the message was lost (nothing was appended).
            if agent.provider().await.is_err() {
                if let Err(e) = state
                    .session_manager()
                    .add_message(&session_id, &user_message)
                    .await
                {
                    tracing::warn!(
                        "Failed to persist user message for {} while no provider is set: {}",
                        session_id,
                        e
                    );
                }
                stream_event(
                    MessageEvent::Error {
                        error: NO_PROVIDER_MESSAGE.to_string(),
                    },
                    &task_tx,
                    &cancel_token,
                )
                .await;
                return;
            }

            let session_config = SessionConfig {
                id: session_id.clone(),
                schedule_id: session.schedule_id.clone(),
                max_turns: None,
                retry_config: None,
            };

            let mut all_messages = match override_conversation {
                Some(history) => {
                    let conv = Conversation::new_unvalidated(history);
                    if let Err(e) = state
                        .session_manager()
                        .replace_conversation(&session_id, &conv)
                        .await
                    {
                        tracing::warn!(
                            "Failed to replace session conversation for {}: {}",
                            session_id,
                            e
                        );
                    }
                    conv
                }
                None => session.conversation.unwrap_or_default(),
            };
            all_messages.push(user_message.clone());

            // ── Phase 3b: Ambient context from ContextBuilder ──
            {
                if let Some(digest) =
                    crate::brain_ops::inject_ambient_context(&state, &agent, &session_id).await
                {
                    // Emit ContextAttached so the frontend can show citation markers
                    if !digest.probed_memories.is_empty() || !digest.recalled_memories.is_empty() {
                        let probed: Vec<ProbedMemoryRef> = digest
                            .probed_memories
                            .iter()
                            .map(|m| ProbedMemoryRef {
                                id: m.id.clone(),
                                key: m.key.clone(),
                                content_summary: m.content.chars().take(200).collect(),
                                relevance: m.relevance,
                                wing: m.wing.clone(),
                            })
                            .collect();
                        let recalled: Vec<RecalledMemoryRef> = digest
                            .recalled_memories
                            .iter()
                            .map(|m| RecalledMemoryRef {
                                id: m.source.clone().unwrap_or_default(),
                                signal_score: m.signal_score,
                                content_summary: m.content.chars().take(200).collect(),
                            })
                            .collect();
                        stream_event(
                            MessageEvent::ContextAttached {
                                probed_memories: probed,
                                recalled_memories: recalled,
                            },
                            &task_tx,
                            &task_cancel,
                        )
                        .await;
                    }
                }
            }

            // ── Phase 3: Recall from brain before model invocation ──
            let recall_trace = if let Some(brain) = state.brain.as_ref() {
                let user_query = user_message.as_concat_text();
                let recognition_ctx = state.build_recognition_context(Some(&session_id));
                let recognition_pool = state.session_manager().pool_clone().await.ok();
                crate::brain_ops::inject_recall(
                    brain,
                    &agent,
                    &user_query,
                    recognition_ctx,
                    recognition_pool,
                )
                .await
            } else {
                crate::brain_ops::RecallInjection::default()
            };

            let persisted = timeout(Duration::from_millis(250), recall_trace.wait_persisted())
                .await
                .unwrap_or(false);
            if !persisted {
                tracing::debug!(
                    target: "permagentd::recognition",
                    "recognition row did not commit before reply settlement; attribution gap retained"
                );
            }
            let recognition_retrieval_id = recall_trace.retrieval_id().map(str::to_owned);
            let mut stream = match agent
                .reply_with_origin(
                    user_message.clone(),
                    session_config,
                    Some(task_cancel.clone()),
                    recognition_retrieval_id,
                    human_origin,
                )
                .await
            {
                Ok(stream) => stream,
                Err(e) => {
                    tracing::error!("Failed to start reply stream: {:?}", e);
                    stream_event(
                        MessageEvent::Error {
                            error: e.to_string(),
                        },
                        &task_tx,
                        &cancel_token,
                    )
                    .await;
                    return;
                }
            };

            let mut heartbeat_interval = tokio::time::interval(Duration::from_millis(500));
            // 2026-11-06 (QA Area 2 B5/B6): memory capture reads only what THIS
            // turn streamed, plus how the stream ended — `all_messages` holds one
            // message per delta and the previous turns' answers.
            let mut turn_messages: Vec<Message> = Vec::new();
            let mut turn_outcome = crate::brain_ops::TurnOutcome::Completed;
            loop {
                tokio::select! {
                    _ = task_cancel.cancelled() => {
                        tracing::info!("Agent task cancelled");
                        turn_outcome = crate::brain_ops::TurnOutcome::Cancelled;
                        break;
                    }
                    _ = heartbeat_interval.tick() => {
                        stream_event(MessageEvent::Ping, &tx, &cancel_token).await;
                    }
                    response = timeout(Duration::from_millis(500), stream.next()) => {
                        match response {
                            Ok(Some(Ok(AgentEvent::Message(message)))) => {
                                for content in &message.content {
                                    track_tool_telemetry(content, all_messages.messages());
                                }

                                all_messages.push(message.clone());
                                turn_messages.push(message.clone());

                                let token_state = get_token_state(state.session_manager(), &session_id).await;

                                stream_event(MessageEvent::Message { message, token_state }, &tx, &cancel_token).await;
                            }
                            Ok(Some(Ok(AgentEvent::HistoryReplaced(new_messages)))) => {
                                all_messages = new_messages.clone();
                                stream_event(MessageEvent::UpdateConversation {conversation: new_messages}, &tx, &cancel_token).await;

                            }
                            Ok(Some(Ok(AgentEvent::McpNotification((request_id, n))))) => {
                                stream_event(MessageEvent::Notification{
                                    request_id: request_id.clone(),
                                    message: n,
                                }, &tx, &cancel_token).await;
                            }
                            Ok(Some(Ok(AgentEvent::RuntimeOutcome(_)))) => {}

                            Ok(Some(Err(e))) => {
                                tracing::error!("Error processing message: {}", e);
                                turn_outcome = crate::brain_ops::TurnOutcome::Errored;
                                stream_event(
                                    MessageEvent::Error {
                                        error: e.to_string(),
                                    },
                                    &tx,
                                    &cancel_token,
                                ).await;
                                break;
                            }
                            Ok(None) => {
                                break;
                            }
                            Err(_) => {
                                if tx.is_closed() {
                                    // The client went away mid-turn: whatever was
                                    // streamed is a partial answer.
                                    turn_outcome = crate::brain_ops::TurnOutcome::Cancelled;
                                    break;
                                }
                                continue;
                            }
                        }
                    }
                }
            }

            let traced_assistant_reply =
                crate::brain_ops::assemble_turn_assistant_text(&turn_messages);
            recall_trace.finish(traced_assistant_reply);

            // ── Phase 4: Remember turn after response completes ──
            if let Some(brain) = state.brain.as_ref() {
                let user_text = user_message.as_concat_text();
                // This turn's chunks only; nothing when it produced no answer, and
                // a cut-off answer is marked incomplete (QA 2026-11-06 B5/B6).
                let assistant_text =
                    crate::brain_ops::chat_turn_memory_text(&turn_messages, turn_outcome)
                        .unwrap_or_default();
                let turn_idx = all_messages.len();

                if !user_text.is_empty() && !assistant_text.is_empty() {
                    // This turn's tool calls, read here because they are gone by
                    // the time the memory is read back — the corroboration check
                    // in `permagent::session_wing` uses them to recognise a turn
                    // that worked inside a project without naming it.
                    let tool_text = crate::brain_ops::turn_tool_call_text(all_messages.messages());
                    let pool = state.session_manager().pool_clone().await.ok();
                    if let Err(error) = crate::brain_ops::persist_chat_turn(
                        brain.clone(),
                        pool,
                        session_id.clone(),
                        turn_idx,
                        user_message.created,
                        user_text,
                        assistant_text,
                        tool_text,
                        true,
                    )
                    .await
                    {
                        tracing::warn!(target: "permagentd::brain", "chat memory enqueue failed: {error}");
                    }
                }
            }

            let session_duration = session_start.elapsed();

            if let Ok(session) = state.session_manager().get_session(&session_id, true).await {
                let total_tokens = session.total_tokens.unwrap_or(0);
                tracing::info!(
                    monotonic_counter.goose.session_completions = 1,
                    session_type = "app",
                    interface = "ui",
                    exit_type = "normal",
                    duration_ms = session_duration.as_millis() as u64,
                    total_tokens = total_tokens,
                    message_count = session.message_count,
                    "Session completed"
                );

                tracing::info!(
                    monotonic_counter.goose.session_duration_ms =
                        session_duration.as_millis() as u64,
                    session_type = "app",
                    interface = "ui",
                    "Session duration"
                );

                if total_tokens > 0 {
                    tracing::info!(
                        monotonic_counter.goose.session_tokens = total_tokens,
                        session_type = "app",
                        interface = "ui",
                        "Session tokens"
                    );
                }
            } else {
                tracing::info!(
                    monotonic_counter.goose.session_completions = 1,
                    session_type = "app",
                    interface = "ui",
                    exit_type = "normal",
                    duration_ms = session_duration.as_millis() as u64,
                    total_tokens = 0u64,
                    message_count = all_messages.len(),
                    "Session completed"
                );

                tracing::info!(
                    monotonic_counter.goose.session_duration_ms =
                        session_duration.as_millis() as u64,
                    session_type = "app",
                    interface = "ui",
                    "Session duration"
                );
            }

            let final_token_state = get_token_state(state.session_manager(), &session_id).await;

            // Activity: chat turn completed
            permagent::events::activity::emit_activity(
                permagent::events::activity::chat_turn_completed(
                    &session_id,
                    session_start.elapsed().as_millis() as u64,
                    final_token_state.input_tokens,
                    final_token_state.output_tokens,
                ),
            );

            let _ = stream_event(
                MessageEvent::Finish {
                    reason: "stop".to_string(),
                    token_state: final_token_state,
                },
                &task_tx,
                &cancel_token,
            )
            .await;
        }),
    ));
    Ok(SseResponse::new(stream))
}

pub fn routes(state: Arc<AppState>) -> Router {
    Router::new()
        .route(
            "/reply",
            post(reply).layer(DefaultBodyLimit::max(50 * 1024 * 1024)),
        )
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_provider_message_is_actionable() {
        assert!(NO_PROVIDER_MESSAGE.contains("Settings"));
        assert!(!NO_PROVIDER_MESSAGE.contains("Provider not set"));
    }

    /// The "Tool call completed" line `track_tool_telemetry` writes for one
    /// `act_on_page` call that came back with `result`.
    fn completion_line(
        result: permagent::mcp_utils::ToolResult<rmcp::model::CallToolResult>,
    ) -> String {
        #[derive(Clone)]
        struct Sink(Arc<std::sync::Mutex<Vec<u8>>>);
        impl std::io::Write for Sink {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let request = Message::assistant().with_tool_request(
            "t1",
            Ok(rmcp::model::CallToolRequestParams::new("act_on_page")),
        );
        let response = Message::user().with_tool_response("t1", result);
        let messages = vec![request, response.clone()];

        let buf = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = Sink(buf.clone());
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::INFO)
            .with_ansi(false)
            .with_writer(move || sink.clone())
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            track_tool_telemetry(&response.content[0], &messages);
        });
        let bytes = buf.lock().unwrap().clone();
        String::from_utf8_lossy(&bytes).to_string()
    }

    #[test]
    fn a_missing_or_unknown_origin_is_composed_never_human() {
        use serde_json::json;
        let parse = |v: serde_json::Value| -> MessageOrigin {
            #[derive(Deserialize)]
            struct Req {
                #[serde(default)]
                origin: MessageOrigin,
            }
            serde_json::from_value::<Req>(v).unwrap().origin
        };
        assert_eq!(parse(json!({})), MessageOrigin::Composed);
        assert_eq!(
            parse(json!({"origin": "composed"})),
            MessageOrigin::Composed
        );
        assert_eq!(parse(json!({"origin": "human"})), MessageOrigin::Composed);
        assert_eq!(parse(json!({"origin": ""})), MessageOrigin::Composed);
        assert!(!parse(json!({})).is_human());
        assert_eq!(parse(json!({"origin": "typed"})), MessageOrigin::Typed);
        assert!(parse(json!({"origin": "typed"})).is_human());
    }

    #[test]
    fn a_marker_on_the_wire_message_is_cleared_before_any_path_can_save_it() {
        let wire = Message::user()
            .with_text("send the draft to Sam")
            .with_owner_typed();
        assert!(wire.metadata.user_turn_start && wire.metadata.owner_typed);
        let clean = strip_wire_marker(wire);
        assert!(!clean.metadata.user_turn_start && !clean.metadata.owner_typed);
        assert_eq!(clean.as_concat_text(), "send the draft to Sam");
        // The no-provider branch saves exactly this value.
        let src = include_str!("reply.rs");
        let src = src.split("#[cfg(test)]\nmod tests").next().unwrap();
        assert!(
            src.contains("let user_message = strip_wire_marker(request.user_message);"),
            "reply.rs must strip the wire marker before the no-provider save"
        );
    }

    #[test]
    fn client_supplied_history_never_keeps_a_turn_marker() {
        let history = vec![
            Message::user()
                .with_text("send the draft to Sam")
                .with_owner_typed(),
            Message::assistant().with_text("ok"),
            Message::user().with_text("again").with_owner_typed(),
        ];
        assert!(history[0].metadata.owner_typed);
        let mut history = history;
        history[0].metadata.from_device = true;
        let clean = sanitize_client_history(history);
        assert_eq!(clean.len(), 3);
        assert!(clean.iter().all(|m| !m.metadata.owner_typed));
        assert!(clean.iter().all(|m| !m.metadata.from_device));
        // The turn boundary is not provenance and stays.
        assert!(clean[0].metadata.user_turn_start && clean[2].metadata.user_turn_start);
        assert_eq!(clean[0].as_concat_text(), "send the draft to Sam");
    }

    #[test]
    fn tool_telemetry_logs_an_is_error_result_as_an_error() {
        use rmcp::model::{CallToolResult, Content};

        let ok = completion_line(Ok(CallToolResult::success(vec![Content::text("done")])));
        assert!(ok.contains("Tool call completed"), "{ok}");
        assert!(ok.contains("tool_name=act_on_page"), "{ok}");
        assert!(ok.contains("result=success"), "{ok}");
        assert!(ok.contains("blocked_by_loop_guard=false"), "{ok}");

        let failed = CallToolResult::error(vec![Content::text("no option matched")]);
        let failed = completion_line(Ok(failed));
        assert!(failed.contains("result=error"), "{failed}");
        assert!(failed.contains("blocked_by_loop_guard=false"), "{failed}");

        let block = "BLOCKED by the runaway-loop guard: `act_on_page` repeated the same result";
        let blocked = completion_line(Ok(CallToolResult::error(vec![Content::text(block)])));
        assert!(blocked.contains("result=error"), "{blocked}");
        assert!(blocked.contains("blocked_by_loop_guard=true"), "{blocked}");
    }

    mod integration_tests {
        use super::*;
        use axum::{body::Body, http::Request};
        use permagent::conversation::message::Message;
        use serial_test::serial;
        use tower::ServiceExt;

        // Builds a real AppState (global session pool) → #[serial] per the
        // standing rule, and pins PERMAGENT_PATH_ROOT to the shared,
        // process-lifetime root so the pool never outlives a per-test tempdir
        // (#858).
        #[tokio::test(flavor = "multi_thread")]
        #[serial]
        async fn test_reply_endpoint() {
            crate::test_support::test_root();
            let state = AppState::new(true).await.unwrap();

            let app = routes(state);

            let request = Request::builder()
                .uri("/reply")
                .method("POST")
                .header("content-type", "application/json")
                .header("x-secret-key", "test-secret")
                .body(Body::from(
                    serde_json::to_string(&ChatRequest {
                        user_message: Message::user().with_text("test message"),
                        override_conversation: None,
                        origin: Default::default(),
                        session_id: "test-session".to_string(),
                        recipe_name: None,
                        recipe_version: None,
                    })
                    .unwrap(),
                ))
                .unwrap();

            let response = app.oneshot(request).await.unwrap();

            assert_eq!(response.status(), StatusCode::OK);
        }
    }
}
