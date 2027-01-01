use crate::middleware::approval::OwnerPresence;
use crate::middleware::auth::{is_mac_app, AuthPrincipal};
use crate::routes::device_turn::{self, ApprovedAction, Device};
use crate::routes::errors::ErrorResponse;
use crate::routes::reply::{get_token_state, track_tool_telemetry, MessageEvent};
use crate::session_event_bus::{RequestGuard, SessionEventBus, SESSION_CLOSING};
use crate::state::AppState;
use axum::{
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{self, HeaderMap},
    response::IntoResponse,
    routing::{get, post},
    Extension, Json, Router,
};
use bytes::Bytes;
use futures::{stream::StreamExt, FutureExt, Stream};
use permagent::agents::execute_commands::command_needs_owner;
use permagent::agents::{store_unanswered_message, AgentEvent, OpenStep, SessionConfig};
use permagent::conversation::message::{Message, TokenState};
use permagent::conversation::Conversation;
use permagent::events::voice_origin::{self, ChatHold};
use permagent::security::owner_gate;
use serde::{Deserialize, Serialize};
use std::{
    convert::Infallible,
    pin::Pin,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    task::{Context, Poll},
    time::{Duration, Instant},
};
use tokio::sync::mpsc;
use tokio::time::{timeout, timeout_at};
use tokio_stream::wrappers::ReceiverStream;
use tokio_util::sync::CancellationToken;

// ── Request / Response types ────────────────────────────────────────────

#[derive(Debug, Deserialize, Serialize, utoipa::ToSchema)]
pub struct SessionReplyRequest {
    /// Client-generated UUIDv7 identifying this request.
    pub request_id: String,
    pub user_message: Message,
    /// Who wrote `user_message`; absent means composed (see `MessageOrigin`).
    #[serde(default)]
    pub origin: super::reply::MessageOrigin,
    #[serde(default)]
    pub override_conversation: Option<Vec<Message>>,
    /// Current UI state sent by the frontend (tab, selection, etc.).
    #[serde(default)]
    pub app_context: Option<AppContext>,
    /// Durable uploads included in this turn. Each ID is validated against the
    /// current session and linked to the persisted user message/request ID.
    #[serde(default)]
    pub attachment_ids: Vec<String>,
    /// Concrete chat route used to prepare inline image blocks. When present,
    /// the daemon must apply this exact route or reject the turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_chat_route: Option<ExpectedChatRoute>,
    /// From a paired device with Face ID: the chat it saw
    /// (`x-permagent-chat-state`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_state: Option<String>,
    /// From a paired device with Face ID: the only unlisted calls this turn
    /// may make.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_actions: Option<Vec<ApprovedAction>>,
}

#[derive(Debug, Clone, Deserialize, Serialize, utoipa::ToSchema)]
pub struct ExpectedChatRoute {
    pub provider: String,
    pub model: String,
}

/// Snapshot of the frontend's current UI state, sent with each chat message.
#[derive(Debug, Clone, Deserialize, Serialize, utoipa::ToSchema)]
pub struct AppContext {
    /// Internal tool_type of the active workspace panel (e.g. "memory", "build").
    pub current_tab: String,
    /// If an overlay is open (e.g. "settings"), its panel name.
    #[serde(default)]
    pub active_panel: Option<String>,
    /// ID of a selected item in the current view (memory ID, recipe ID, etc.).
    #[serde(default)]
    pub selected_id: Option<String>,
    /// Opaque per-view state the receiving component may interpret.
    #[serde(default)]
    pub view_state: Option<serde_json::Value>,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct SessionReplyResponse {
    pub request_id: String,
}

#[derive(Debug, Deserialize, Serialize, utoipa::ToSchema)]
pub struct CancelRequest {
    pub request_id: String,
}

#[derive(Debug, Deserialize, Serialize, utoipa::ToSchema)]
pub struct CancelResponse {
    /// True when a live request was found and its cancellation was triggered —
    /// a terminal `Finish { reason: "stop" }` will follow on the SSE stream.
    /// False when there was nothing to cancel (unknown/stale request_id, e.g.
    /// the turn already finished or the daemon restarted): no terminal frame
    /// will ever arrive for that id, so the client must reconcile its own
    /// streaming state instead of waiting for one.
    pub cancelled: bool,
}

// ── SSE Event Stream Response ───────────────────────────────────────────

/// An SSE response that includes `id:` lines for Last-Event-ID reconnection.
pub struct SseEventStream {
    rx: ReceiverStream<String>,
}

impl SseEventStream {
    fn new(rx: ReceiverStream<String>) -> Self {
        Self { rx }
    }
}

impl Stream for SseEventStream {
    type Item = Result<Bytes, Infallible>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Pin::new(&mut self.rx)
            .poll_next(cx)
            .map(|opt| opt.map(|s| Ok(Bytes::from(s))))
    }
}

impl IntoResponse for SseEventStream {
    fn into_response(self) -> axum::response::Response {
        let body = axum::body::Body::from_stream(self);
        http::Response::builder()
            .header("Content-Type", "text/event-stream")
            .header("Cache-Control", "no-cache")
            .header("Connection", "keep-alive")
            .body(body)
            .unwrap()
    }
}

// ── Helpers ─────────────────────────────────────────────────────────────

fn format_sse_event(seq: u64, json: &str) -> String {
    format!("id: {}\ndata: {}\n\n", seq, json)
}

fn prepared_route_matches(
    expected: &permagent::config::RoleModel,
    actual: Option<&permagent::config::RoleModel>,
) -> bool {
    actual == Some(expected)
}

/// Build the system-prompt-extra block for a "Discuss with {persona}" deep-link
/// (#303). Renders the decision's substance and instructs the agent to open the
/// conversation already knowing it — no persona name is hardcoded here; the
/// agent's identity comes from the global persona prompt, so the opening turn is
/// in character automatically. `detail` already carries attribution, evidence
/// refs, and (for choices) option consequences (decision sink), so it is the
/// richest single field to seed.
///
/// `goal_title` is the decision's goal card title: goal park and review
/// headlines are title-free (D1), so the summary line names the goal itself.
fn format_decision_discussion_block(
    d: &permagent::decisions::Decision,
    goal_title: Option<&str>,
    evidence_block: Option<&str>,
) -> String {
    let mut b = String::from(
        "The user opened this chat from their Decision Inbox to talk through a specific \
decision with you. You already have its full context below — do not ask them to re-explain \
it. Open the conversation in character: briefly recap what the decision is about, what was \
proposed and why, then ask what their question or concern is. Do not give a generic \
\"what would you like to discuss?\" opener.\n\nDecision under discussion:\n",
    );
    b.push_str(&format!(
        "- Summary: {}\n",
        permagent::decisions::headline_with_goal(&d.headline, goal_title)
    ));
    b.push_str(&format!("- Type: {}\n", d.kind));
    b.push_str(&format!("- Status: {}\n", d.status));
    if let Some(ref goal) = d.goal_id {
        b.push_str(&format!("- Related goal id: {}\n", goal));
    }
    if !d.detail.trim().is_empty() {
        b.push_str(&format!("- Details: {}\n", d.detail.trim()));
    }
    // S3 (#429): a session_gate decision additionally hydrates the LIVE
    // supervised-session state from the registry (the DB row is a snapshot
    // from filing time; the session may have moved on — answered, completed,
    // died). The #303 context-load itself is reused verbatim; this only adds
    // the registry's current view for the kinds that have one.
    if d.kind == "session_gate" {
        if let Some(target) = d.payload.get("target_session_id").and_then(|v| v.as_str()) {
            match permagent::agents::platform_extensions::terminal_supervision::session_snapshot(
                target,
            ) {
                Some(snap) => b.push_str(&format!(
                    "- Live session state: {:?}, {} pending gate(s) (project '{}')\n",
                    snap.status,
                    snap.pending_gates.len(),
                    snap.project_slug,
                )),
                None => b.push_str(
                    "- Live session state: unknown — the session is not in the supervision \
                     registry (daemon restarted since the gate was filed?)\n",
                ),
            }
        }
    }
    // Layer 3: structured proof-of-work captured at goal completion, so the
    // review is grounded in ground truth (worktree path, commit SHA, push
    // target, diffstat, worker summary) instead of improvised shell commands
    // against a stale local checkout.
    if let Some(block) = evidence_block {
        b.push('\n');
        b.push_str(block);
        b.push('\n');
    }
    b
}

fn serialize_session_event(seq: u64, request_id: Option<&str>, event: &MessageEvent) -> String {
    // Build JSON payload: { request_id?: string, ...event_fields }
    // We flatten request_id into the event JSON.
    let mut event_json = serde_json::to_value(event).unwrap_or_else(
        |e| serde_json::json!({"type": "Error", "error": format!("Serialization error: {}", e)}),
    );

    if let Some(rid) = request_id {
        if let serde_json::Value::Object(ref mut map) = event_json {
            // Always insert chat_request_id for routing (the chat UUID that
            // the frontend registered its listener under).
            map.insert(
                "chat_request_id".to_string(),
                serde_json::Value::String(rid.to_string()),
            );
            // Also set request_id if the event doesn't already carry one
            // (e.g. Notification events have their own request_id for tool-call matching)
            map.entry("request_id")
                .or_insert_with(|| serde_json::Value::String(rid.to_string()));
        }
    }

    let json_str = serde_json::to_string(&event_json).unwrap_or_default();
    format_sse_event(seq, &json_str)
}

async fn find_chat(
    state: &AppState,
    session_id: &str,
) -> Result<permagent::session::Session, ErrorResponse> {
    state
        .session_manager()
        .get_session(session_id, false)
        .await
        .map_err(|e| match e.is::<permagent::session::SessionNotFound>() {
            true => ErrorResponse::not_found(format!("Session {} not found", session_id)),
            false => ErrorResponse::internal("Could not read this chat."),
        })
}

/// The event bus of a chat that exists, and the chat. Every request except a
/// delete gets its bus here and uses this one to the end.
///
/// A chat without a bus is looked up before it gets one, so a request for a
/// chat that does not exist leaves none behind, also when its client hangs up.
pub(super) async fn bus_of_chat(
    state: &AppState,
    session_id: &str,
) -> Result<(Arc<SessionEventBus>, permagent::session::Session), ErrorResponse> {
    if state.get_event_bus(session_id).await.is_none() {
        find_chat(state, session_id).await?;
    }
    bus_then_chat(state, session_id).await
}

/// The second half of [`bus_of_chat`]: the bus first, then the look at the
/// chat that counts. A delete that finishes before this look shows in it, and
/// one that finishes later has closed this bus, also when it is the delete of
/// a parent chat that takes this one along. A bus taken after the look could
/// be a new, open one.
async fn bus_then_chat(
    state: &AppState,
    session_id: &str,
) -> Result<(Arc<SessionEventBus>, permagent::session::Session), ErrorResponse> {
    let bus = state.get_or_create_event_bus(session_id).await;
    let session = find_chat(state, session_id).await?;
    Ok((bus, session))
}

// ── GET /sessions/{id}/events ───────────────────────────────────────────

/// Query parameters for the SSE endpoint. `last_event_id` mirrors the
/// `Last-Event-ID` header for EventSource clients, which cannot set request
/// headers when they construct a fresh connection (the browser only sends the
/// header on its own automatic reconnects — not on the manual
/// close-and-reconnect the store's backoff loop performs).
#[derive(Debug, Deserialize)]
pub struct SessionEventsQuery {
    pub last_event_id: Option<String>,
}

#[utoipa::path(
    get,
    path = "/sessions/{id}/events",
    params(
        ("id" = String, Path, description = "Session ID"),
        ("last_event_id" = Option<String>, Query,
         description = "Resume event replay after this sequence number. \
                        Query-param mirror of the Last-Event-ID header for \
                        EventSource clients that cannot set headers."),
    ),
    responses(
        (status = 200, description = "SSE event stream",
         body = MessageEvent,
         content_type = "text/event-stream"),
        (status = 404, description = "Session not found"),
    )
)]
pub async fn session_events(
    State(state): State<Arc<AppState>>,
    Path(session_id): Path<String>,
    Query(query): Query<SessionEventsQuery>,
    headers: HeaderMap,
    principal: Option<Extension<AuthPrincipal>>,
) -> Result<SseEventStream, axum::http::StatusCode> {
    let (bus, _) = bus_of_chat(&state, &session_id)
        .await
        .map_err(|_| axum::http::StatusCode::NOT_FOUND)?;

    // Header wins over the query param: on a browser-native auto-reconnect the
    // header carries a fresher cursor than the URL captured at construction.
    // Both parse leniently — a malformed cursor degrades to a full replay
    // rather than a 400 on the streaming endpoint.
    let last_event_id: Option<u64> = headers
        .get("Last-Event-ID")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse().ok())
        .or_else(|| query.last_event_id.as_deref().and_then(|s| s.parse().ok()));

    let (replay, replay_max_seq, mut live_rx) = match bus.subscribe(last_event_id).await {
        Ok(result) => result,
        Err(_) => {
            // Client's Last-Event-ID has been evicted from the replay buffer.
            // Send a single error event so the client knows to reload.
            let (tx, rx) = mpsc::channel::<String>(1);
            let stream = ReceiverStream::new(rx);
            let seq = 0;
            let error_event = MessageEvent::Error {
                error: "Client too far behind — reload conversation".to_string(),
            };
            let frame = serialize_session_event(seq, None, &error_event);
            tokio::spawn(async move {
                let _ = tx.send(frame).await;
            });
            return Ok(SseEventStream::new(stream));
        }
    };

    let (tx, rx) = mpsc::channel::<String>(256);
    let stream = ReceiverStream::new(rx);
    let task_bus = bus.clone();
    let device = match principal {
        Some(Extension(AuthPrincipal::Device(id))) => Some(id),
        _ => None,
    };

    let forward = async move {
        let bus = task_bus;

        // Notify the client about in-flight requests BEFORE replay so it can
        // register event handlers before replayed events arrive. ALWAYS
        // emitted — an EMPTY list is the "nothing is running" reconciliation
        // signal (C1): after a daemon restart mid-turn there is no terminal
        // Finish/Error anywhere (fresh bus, empty replay buffer), and without
        // this frame a reconnecting client that still believes a turn is live
        // stays wedged on "Agent is responding…" forever. Emitted without an
        // SSE `id:` field so it doesn't regress the client's Last-Event-ID
        // cursor.
        let active_ids = bus.active_request_ids().await;
        let event = MessageEvent::ActiveRequests {
            request_ids: active_ids,
        };
        let json_str = serde_json::to_string(&serde_json::to_value(&event).unwrap_or_default())
            .unwrap_or_default();
        let frame = format!("data: {}\n\n", json_str);
        if tx.send(frame).await.is_err() {
            return;
        }

        // Send replayed events
        for event in &replay {
            let frame =
                serialize_session_event(event.seq, event.request_id.as_deref(), &event.event);
            if tx.send(frame).await.is_err() {
                return;
            }
        }

        // Send live events + heartbeat pings
        let mut heartbeat_interval = tokio::time::interval(Duration::from_millis(500));
        // Heartbeat uses a local counter — not stored in the replay buffer
        let mut heartbeat_seq = 0u64;

        loop {
            tokio::select! {
                _ = heartbeat_interval.tick() => {
                    // Send heartbeat directly without publishing to the bus,
                    // so pings don't evict real events from the replay buffer.
                    // Use a comment-style SSE id so it won't interfere with Last-Event-ID.
                    let frame = format!(": ping {}\n\n", heartbeat_seq);
                    heartbeat_seq += 1;
                    if tx.send(frame).await.is_err() {
                        return;
                    }
                }
                result = live_rx.recv() => {
                    match result {
                        Ok(event) => {
                            // Skip events already covered by replay to avoid duplicates
                            // at the replay/live handoff boundary.
                            if event.seq <= replay_max_seq {
                                continue;
                            }
                            let frame = serialize_session_event(
                                event.seq,
                                event.request_id.as_deref(),
                                &event.event,
                            );
                            if tx.send(frame).await.is_err() {
                                return;
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                            tracing::warn!("SSE subscriber lagged by {} events, closing stream so client reconnects with Last-Event-ID", n);
                            // Close the stream so the client reconnects and
                            // replays missed events from the buffer.
                            return;
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                            return;
                        }
                    }
                }
            }
        }
    };

    tokio::spawn(async move {
        // Revocation is looked at first, so nothing published after it is sent.
        tokio::select! {
            biased;
            () = state.device_registry.until_revoked(device.as_deref()) => {}
            () = forward => {}
        }
    });

    Ok(SseEventStream::new(stream))
}

// ── POST /sessions/{id}/reply ───────────────────────────────────────────

pub async fn session_reply_with_principal(
    state: State<Arc<AppState>>,
    session_id: Path<String>,
    principal: Option<Extension<AuthPrincipal>>,
    presence: Option<Extension<OwnerPresence>>,
    Json(request): Json<SessionReplyRequest>,
) -> Result<Json<SessionReplyResponse>, ErrorResponse> {
    http_reply(
        state.0,
        session_id.0,
        request,
        principal.map(|p| p.0),
        presence.is_some(),
        false,
    )
    .await
}

/// A reply that arrived over HTTP. No principal is not the Mac: the device's
/// limits apply. A device's request is reduced to its plain message before
/// anything reads it.
async fn http_reply(
    state: Arc<AppState>,
    session_id: String,
    mut request: SessionReplyRequest,
    principal: Option<AuthPrincipal>,
    proved: bool,
    private_only: bool,
) -> Result<Json<SessionReplyResponse>, ErrorResponse> {
    refuse_history_override(principal.as_ref(), &request)?;
    let device = (!is_mac_app(principal.as_ref())).then(|| Device {
        id: match &principal {
            Some(AuthPrincipal::Device(id)) => id.clone(),
            _ => String::new(),
        },
        proved,
    });
    if let Some(device) = &device {
        let whole_turn = device.proved && request.approved_actions.is_none();
        request = SessionReplyRequest {
            request_id: request.request_id,
            user_message: request.user_message,
            // Without Face ID, and on a card's follow-up, the text is not
            // taken as typed by the owner.
            origin: if whole_turn {
                request.origin
            } else {
                Default::default()
            },
            override_conversation: None,
            app_context: None,
            attachment_ids: Vec::new(),
            expected_chat_route: None,
            chat_state: request.chat_state,
            approved_actions: request.approved_actions,
        };
    }
    session_reply_inner(state, session_id, request, principal, private_only, device).await
}

/// The chats a paired device may speak in: an ordinary one (private media
/// included), never a worker's or an agent's.
fn device_may_reply(session: &permagent::session::Session) -> bool {
    use permagent::session::session_manager as marks;
    let data = &session.extension_data;
    crate::routes::voice_home::is_plain_chat(session)
        && data
            .get_extension_state(
                marks::GOAL_ID_EXTENSION_NAME,
                marks::GOAL_ID_EXTENSION_VERSION,
            )
            .is_none()
        // `User`, and its parent link is cleared if the parent is deleted.
        && !marks::is_start_agent_child(data)
}

/// Only the Mac's app may replace the history a turn runs on: a paired device
/// sends a message. Checked in the HTTP handlers, so in-process callers of
/// [`session_reply`] are unaffected.
fn refuse_history_override(
    principal: Option<&AuthPrincipal>,
    request: &SessionReplyRequest,
) -> Result<(), ErrorResponse> {
    if request.override_conversation.is_some() && !is_mac_app(principal) {
        return Err(ErrorResponse::forbidden(
            "A paired device cannot replace a chat's history.",
        ));
    }
    Ok(())
}

// The dedicated endpoint prevents an older hub from silently handling an
// explicitly private turn as general chat. It accepts only marked sessions.
async fn private_session_reply(
    State(state): State<Arc<AppState>>,
    Path(session_id): Path<String>,
    principal: Option<Extension<AuthPrincipal>>,
    presence: Option<Extension<OwnerPresence>>,
    Json(request): Json<SessionReplyRequest>,
) -> Result<Json<SessionReplyResponse>, ErrorResponse> {
    let principal = principal.map(|p| p.0);
    http_reply(
        state,
        session_id,
        request,
        principal,
        presence.is_some(),
        true,
    )
    .await
}

/// Take the chat's one turn slot. The guard gives it back if the client hangs up
/// before the reply starts.
async fn take_turn(
    bus: &Arc<SessionEventBus>,
    request_id: &str,
) -> Result<(CancellationToken, RequestGuard), ErrorResponse> {
    let taken = bus.try_register_request(request_id.to_string()).await;
    taken
        .map(|(cancel, registration)| {
            let guard =
                RequestGuard::while_checking(bus.clone(), request_id.to_string(), registration);
            (cancel, guard)
        })
        .map_err(|reason| {
            if reason == SESSION_CLOSING {
                ErrorResponse::conflict(reason)
            } else {
                device_turn::busy()
            }
        })
}

// Sync session provider/model with current global config so stale
// sessions (created under a previous provider) pick up the user's
// latest Settings choice.
//
// Ordering matters (re-enable-gate epic part B): this must run AFTER
// `try_register_request`. It evicts the cached agent, and doing that
// before the active-request check orphaned a live parked/running turn —
// the turn kept running on the unreachable Arc while a later
// Decision-Inbox answer reached a freshly recreated agent with no waiter.
// A session with an active bus request now 400s above with the agent
// intact, and the swap is deferred to its next idle turn.
//
// This sync is AMBIENT: it fires on a session's next turn whenever the
// process-wide config no longer matches what the session recorded, and the
// session's own user did nothing to cause it. It used to announce itself in
// the transcript ("Model switched: this session now uses X (was Y).") — a
// banner every reopened session printed after any Settings change, in every
// other open tab, and once per surface whenever anything else wrote the
// global provider/model. It reads as a fault the user did not cause.
// An EXPLICIT switch is announced by the surface that performed it: the
// desktop picker calls POST /agent/update_provider, and the harness `/model`
// prints its own one-line confirmation (4ef36237). Neither goes through
// here, so removing the notice costs no user-initiated feedback — it only
// silences the ambient case, which was the whole of the spam.
// An explicit Chat role is applied by `apply_chat_model` below. Replacing
// its already prepared session with the ambient provider here loses the
// session's context and request parameters on every ordinary text turn.
async fn sync_ambient_route(
    state: &Arc<AppState>,
    session_id: &str,
    session_data: &permagent::session::Session,
) {
    if permagent::config::role_model_from_config(permagent::config::ModelRole::Chat).source
        != permagent::config::RoleModelSource::Configured
    {
        let config = permagent::config::Config::global();
        let current_provider = config.get_goose_provider().ok();
        let current_model = config.get_goose_model().ok();

        let provider_stale = current_provider.is_some()
            && current_provider.as_deref() != session_data.provider_name.as_deref();
        let model_stale = current_model.is_some()
            && current_model.as_deref()
                != session_data
                    .model_config
                    .as_ref()
                    .map(|m| m.model_name.as_str());

        // Holding the bus request slot rules out a concurrent interactive
        // turn, but not turns the bus can't see: an orchestrator-driven turn
        // (registered cancel token on the AgentManager — evicting would cancel
        // it) or a turn parked on a tool-confirmation waiter (e.g. driven via
        // the gateway). Defer the whole sync in those cases — skipping only
        // the eviction would persist the new provider in session metadata and
        // make the session look non-stale on the next turn, so the live agent
        // would never pick up the swap.
        let busy_outside_bus = state.agent_manager.is_session_busy(session_id).await
            || state
                .agent_manager
                .session_has_pending_confirmation(session_id)
                .await
            || permagent::events::voice_origin::has_active_session_binding(session_id);

        if (provider_stale || model_stale) && busy_outside_bus {
            tracing::info!(
                session_id = %session_id,
                "Deferring provider/model sync: session has a live turn outside the event bus"
            );
        } else if provider_stale || model_stale {
            let mut update = state.session_manager().update(session_id);
            if let Some(ref provider) = current_provider {
                update = update.provider_name(provider.clone());
            }
            if let Some(ref model_name) = current_model {
                if let Ok(mc) = permagent::model::ModelConfig::new(model_name) {
                    update = update.model_config(mc);
                }
            }
            if let Err(e) = update.apply().await {
                tracing::warn!("Failed to sync session provider: {}", e);
            } else {
                tracing::info!(
                    "Synced session {} provider {:?} -> {:?}",
                    session_id,
                    session_data.provider_name,
                    current_provider
                );
                // Deliberately not announced in the transcript — see the note
                // above the block. The tracing line is the record.
                // Evict cached agent so it gets recreated with the new provider
                let _ = state.agent_manager.remove_session(session_id).await;
            }
        }
    }
}

/// Whether the chat's model runs tools where the turn's limits cannot reach.
/// A model that cannot be read counts as one.
async fn runs_own_tools(state: &Arc<AppState>, session_id: &str) -> bool {
    let Ok(agent) = state.get_agent(session_id.to_string()).await else {
        return true;
    };
    !agent
        .provider()
        .await
        .is_ok_and(|provider| provider.tool_calls_gated())
}

fn model_needs_face_id() -> ErrorResponse {
    device_turn::face_id_required(
        "This model runs its own tools, so it needs Face ID for every message.",
    )
}

/// What a device's turn runs under.
type Admitted = (Option<Arc<owner_gate::TurnGate>>, Option<ChatHold>);

/// The last checks on a device's reply, made while it holds the turn slot: the
/// limits its turn runs under, and for a whole request the hold on the chat it
/// was checked against.
async fn admit_device_turn(
    state: &Arc<AppState>,
    session_id: &str,
    session_data: &permagent::session::Session,
    request: &SessionReplyRequest,
    device: &Device,
    private: bool,
) -> Result<Admitted, ErrorResponse> {
    let approvals = request.approved_actions.as_deref();
    let limited = !device.proved || approvals.is_some();
    // Private media is answered without the agent, its model or its tools.
    if !private {
        sync_ambient_route(state, session_id, session_data).await;
    }
    if limited && !private {
        let agent = state
            .get_agent(session_id.to_string())
            .await
            .map_err(|e| ErrorResponse::conflict(format!("Could not load the chat model: {e}")))?;
        crate::chat_model::apply_chat_model(&agent, session_id).await;
        // The next check must judge the provider that the turn will use.
        if let Err(e) = agent.renew_stale_provider(session_id).await {
            return Err(ErrorResponse::conflict(e.to_string()));
        }
        if runs_own_tools(state, session_id).await {
            return Err(match approvals {
                Some(_) => device_turn::approval_expired(),
                None => model_needs_face_id(),
            });
        }
    }
    let mut approved = Vec::new();
    let mut hold = None;
    if let Some(list) = approvals {
        if private {
            return Err(device_turn::approval_expired());
        }
        let list: Vec<(String, String)> = list
            .iter()
            .map(|a| (a.id.clone(), a.sha256.clone()))
            .collect();
        approved = owner_gate::redeem(session_id, &device.id, &list, Instant::now())
            .ok_or_else(device_turn::approval_expired)?;
    } else if device.proved {
        // Until the model has read the chat: a copied token could otherwise
        // speak a line into it that the owner never saw.
        hold = Some(voice_origin::hold_chat(session_id).ok_or_else(device_turn::busy)?);
        let (seen, _) = super::session::read_chat(state, session_id)
            .await
            .map_err(ErrorResponse::from)?;
        let now =
            device_turn::chat_state(seen.conversation.as_ref().map_or(&[][..], |c| c.messages()));
        if request.chat_state.as_deref() != Some(now.as_str()) {
            return Err(device_turn::chat_moved());
        }
    }
    let gate = limited.then(|| owner_gate::TurnGate::new(session_id, &device.id, approved));
    Ok((gate, hold))
}

// Direct in-process callers have no paired-device identity.
#[utoipa::path(
    post,
    path = "/sessions/{id}/reply",
    params(
        ("id" = String, Path, description = "Session ID"),
    ),
    request_body = SessionReplyRequest,
    responses(
        (status = 200, description = "Request accepted",
         body = SessionReplyResponse),
        (status = 400, description = "Invalid request"),
        (status = 404, description = "Session not found"),
        (status = 424, description = "Agent not initialized"),
        (status = 500, description = "Internal server error"),
    )
)]
#[allow(dead_code)] // for in-process callers of the library; HTTP goes through the wrapper
pub async fn session_reply(
    State(state): State<Arc<AppState>>,
    Path(session_id): Path<String>,
    Json(request): Json<SessionReplyRequest>,
) -> Result<Json<SessionReplyResponse>, ErrorResponse> {
    session_reply_inner(state, session_id, request, None, false, None).await
}

async fn session_reply_inner(
    state: Arc<AppState>,
    session_id: String,
    mut request: SessionReplyRequest,
    principal: Option<AuthPrincipal>,
    private_only: bool,
    device: Option<Device>,
) -> Result<Json<SessionReplyResponse>, ErrorResponse> {
    let request_id = request.request_id.clone();

    // Validate request_id is a valid UUID
    if uuid::Uuid::parse_str(&request_id).is_err() {
        return Err(ErrorResponse::bad_request(
            "request_id must be a valid UUID",
        ));
    }

    let (bus, mut session_data) = bus_of_chat(&state, &session_id).await?;

    if device.is_some() {
        if !device_may_reply(&session_data) {
            return Err(device_turn::chat_on_mac_only());
        }
        // Only now the message rules: the two refusals come in this order.
        request.user_message = device_turn::rebuild(&request.user_message)?;
    }

    // An owner hand-off's session only carries its goal's contract.
    if let Some(reason) =
        permagent::owner_handoff::session_turn_refusal(&session_data.extension_data)
    {
        return Err(ErrorResponse::conflict(reason));
    }

    if private_only && !super::private_media::is_private(&state, &session_id).await? {
        return Err(ErrorResponse::conflict(
            "Start a private media conversation before sending.",
        ));
    }
    // Everything that refuses a device runs before `classify`, which marks the
    // chat private and starts answering.
    let mut turn_slot = None;
    let mut gate = None;
    let mut hold = None;
    if let Some(device) = &device {
        let text = request.user_message.as_concat_text();
        let private =
            super::private_media::would_take(&state, &session_id, &request.user_message).await?;
        if !device.proved {
            if request.approved_actions.is_some() {
                return Err(device_turn::face_id_required(
                    "Approve this with Face ID on your phone.",
                ));
            }
            if command_needs_owner(&text) {
                return Err(device_turn::face_id_required(
                    "Approve this command with Face ID on your phone, or run it on your Mac.",
                ));
            }
            if private && super::private_media::needs_owner(&text) {
                return Err(device_turn::face_id_required(
                    "Approve this download with Face ID on your phone, or ask on your Mac.",
                ));
            }
        }
        let (cancel, guard) = match take_turn(&bus, &request_id).await {
            Ok(slot) => slot,
            // Before the model is read: that would load an agent again for a
            // chat that is being deleted or gone.
            Err(closing) if closing.message == SESSION_CLOSING => return Err(closing),
            // 428 comes before busy. The running turn's model is read, never
            // changed, while it has the slot.
            Err(busy) => {
                if !device.proved && !private && runs_own_tools(&state, &session_id).await {
                    return Err(model_needs_face_id());
                }
                return Err(busy);
            }
        };
        // The slot can come after a wait for a stopped turn, so the chat passes
        // its checks again as it is now.
        let now = match find_chat(&state, &session_id).await {
            Ok(now) if !device_may_reply(&now) => Err(device_turn::chat_on_mac_only()),
            Ok(now) => match permagent::owner_handoff::session_turn_refusal(&now.extension_data) {
                Some(reason) => Err(ErrorResponse::conflict(reason)),
                // `private` chose what was asked above and which rules hold
                // below.
                None => {
                    super::private_media::would_take(&state, &session_id, &request.user_message)
                        .await
                        .and_then(|still| match still == private {
                            true => Ok(now),
                            false => Err(device_turn::chat_moved()),
                        })
                }
            },
            Err(error) => Err(error),
        };
        session_data = match now {
            Ok(now) => now,
            Err(error) => {
                guard.release().await;
                return Err(error);
            }
        };
        match admit_device_turn(
            &state,
            &session_id,
            &session_data,
            &request,
            device,
            private,
        )
        .await
        {
            Ok(admitted) => (gate, hold) = admitted,
            Err(error) => {
                guard.release().await;
                return Err(error);
            }
        }
        turn_slot = Some((cancel, guard));
    }

    // This decision precedes model sync, recipe and activity telemetry, attachment
    // processing, memory recall, titles and all background projections.
    let classified = super::private_media::classify(
        &state,
        &session_id,
        &request.user_message,
        request.override_conversation.as_deref(),
    )
    .await;
    if classified.is_err() {
        if let Some((_, guard)) = turn_slot.take() {
            guard.release().await;
        }
    }
    if let Some(pool) = classified? {
        let (cancel, guard) = match turn_slot {
            Some(slot) => slot,
            None => take_turn(&bus, &request_id).await?,
        };
        if let Err(error) =
            super::private_media::bind_device(&state, &pool, &session_id, principal.as_ref()).await
        {
            guard.release().await;
            return Err(error);
        }
        let id = request_id.clone();
        tokio::spawn(async move {
            let mut guard = guard.reply_started();
            let result = tokio::select! {
                _ = cancel.cancelled() => None,
                answer = super::private_media::respond(&pool,&session_id,&id,&request.user_message,!request.attachment_ids.is_empty()) => Some(answer),
            };
            if let Some(answer) = result {
                match answer {
                    Ok(message) => {
                        bus.publish(
                            Some(id.clone()),
                            MessageEvent::Message {
                                message,
                                token_state: TokenState::default(),
                            },
                        )
                        .await;
                    }
                    Err(error) => {
                        bus.publish(
                            Some(id.clone()),
                            MessageEvent::Error {
                                error: error.message,
                            },
                        )
                        .await;
                    }
                }
            }
            bus.publish(
                Some(id.clone()),
                MessageEvent::Finish {
                    reason: "stop".into(),
                    token_state: TokenState::default(),
                },
            )
            .await;
            guard.disarm();
            bus.cleanup_request(&id, guard.registration()).await;
        });
        return Ok(Json(SessionReplyResponse { request_id }));
    }

    let expected_chat_route = if let Some(expected) = request.expected_chat_route.as_ref() {
        let expected_role =
            permagent::config::RoleModel::new(expected.provider.clone(), expected.model.clone());
        let session_fallback = session_data
            .provider_name
            .clone()
            .filter(|provider| !provider.trim().is_empty())
            .zip(
                session_data
                    .model_config
                    .as_ref()
                    .map(|m| m.model_name.clone())
                    .filter(|model| !model.trim().is_empty()),
            )
            .map(|(provider, model)| permagent::config::RoleModel::new(provider, model));
        let actual = crate::routes::config_management::effective_session_chat_route(
            permagent::config::role_model_from_config(permagent::config::ModelRole::Chat),
            session_fallback,
        )
        .map(|(route, _)| route)
        .filter(|route| !route.provider.trim().is_empty() && !route.model.trim().is_empty());
        if !prepared_route_matches(&expected_role, actual.as_ref()) {
            return Err(ErrorResponse::conflict(
                "The selected chat model changed while preparing the image. Keep the draft and resend.",
            ));
        }
        Some(expected_role)
    } else {
        None
    };

    let session_start = std::time::Instant::now();

    // Activity: chat turn started
    permagent::events::activity::emit_activity(permagent::events::activity::chat_turn_started(
        &session_id,
    ));

    tracing::info!(
        monotonic_counter.goose.session_starts = 1,
        session_type = "app",
        interface = "ui",
        "Session started"
    );

    if let Some(ref recipe) = session_data.recipe {
        if state.mark_recipe_run_if_absent(&session_id).await {
            tracing::info!(
                monotonic_counter.goose.recipe_runs = 1,
                recipe_name = %recipe.title,
                recipe_version = %recipe.version,
                session_type = "app",
                interface = "ui",
                "Recipe execution started"
            );
        }
    }

    // A device's turn already holds the slot and has synced its model.
    let (cancel_token, slot_guard) = match turn_slot {
        Some(slot) => slot,
        None => take_turn(&bus, &request_id).await?,
    };

    if expected_chat_route.is_none() && device.is_none() {
        sync_ambient_route(&state, &session_id, &session_data).await;
    }

    // Image turns bind their prepared pixels to the route the UI verified.
    // Resolve the agent and switch it before spawning the turn so load/switch
    // failures are visible as an HTTP conflict and the composer can retain its
    // full draft. Normal replies keep the historical best-effort path below.
    let prepared_agent = if let Some(route) = expected_chat_route.as_ref() {
        let agent = match state.get_agent(session_id.clone()).await {
            Ok(agent) => agent,
            Err(e) => {
                slot_guard.release().await;
                return Err(ErrorResponse::conflict(format!(
                    "Could not load the selected image model: {e}"
                )));
            }
        };
        if let Err(e) =
            crate::chat_model::apply_chat_model_expected(&agent, &session_id, route).await
        {
            slot_guard.release().await;
            return Err(ErrorResponse::conflict(format!(
                "Could not apply the selected image model: {e}"
            )));
        }
        Some(agent)
    } else {
        None
    };

    // Link only after strict route loading/application has succeeded. Any
    // failure after request registration explicitly releases the single-turn
    // slot before returning the HTTP error.
    if !request.attachment_ids.is_empty() {
        let pool = match state.session_manager().pool_clone().await {
            Ok(pool) => pool,
            Err(e) => {
                slot_guard.release().await;
                return Err(ErrorResponse::internal(format!(
                    "Failed to open session store: {e}"
                )));
            }
        };
        let linked = match permagent::attachments::link_many_to_message_for_session(
            &pool,
            &session_id,
            &request.attachment_ids,
            &request_id,
        )
        .await
        {
            Ok(linked) => linked,
            Err(e) => {
                slot_guard.release().await;
                return Err(ErrorResponse::internal(format!(
                    "Failed to link attachments: {e}"
                )));
            }
        };
        if !linked {
            slot_guard.release().await;
            return Err(ErrorResponse::bad_request(format!(
                "One or more attachments do not belong to session {}",
                session_id
            )));
        }
    }

    let mut user_message = super::reply::strip_wire_marker(request.user_message);
    // The Mac's own mark, so it goes on after what a client claimed is off.
    if device.is_some() {
        user_message.metadata.from_device = true;
    }
    // Uploaded attachment messages may not carry their own id. Reuse the
    // request id as a stable target for the persisted message row.
    if user_message.id.is_none() {
        user_message.id = Some(request_id.clone());
    }

    // Diagnostic: log incoming content block types
    {
        let mut text_count = 0u32;
        let mut image_count = 0u32;
        let mut other_count = 0u32;
        for content in &user_message.content {
            match content {
                permagent::conversation::message::MessageContent::Text(_) => text_count += 1,
                permagent::conversation::message::MessageContent::Image(_) => image_count += 1,
                _ => other_count += 1,
            }
        }
        tracing::info!(
            text_blocks = text_count,
            image_blocks = image_count,
            other_blocks = other_count,
            total_blocks = user_message.content.len(),
            "[session_reply] user_message content blocks"
        );
    }

    let human_origin = request.origin.is_human();
    let override_conversation = request
        .override_conversation
        .map(super::reply::sanitize_client_history)
        .map(Conversation::new_unvalidated);
    let app_context = request.app_context;

    let task_state = state.clone();
    let task_session_id = session_id.clone();
    let task_request_id = request_id.clone();
    let task_cancel = cancel_token.clone();
    let task_bus = bus.clone();
    let task_prepared_agent = prepared_agent;

    drop(tokio::spawn(owner_gate::scope(
        gate,
        permagent::events::voice_origin::scope_non_voice(async move {
            let mut _guard = slot_guard.reply_started();
            let registration = _guard.registration();

            let publish = |rid: Option<String>, event: MessageEvent| {
                let bus = task_bus.clone();
                async move {
                    bus.publish(rid, event).await;
                }
            };

            // Once begun, this part of the preparation ends even after a Stop.
            // Cut off, it can leave an agent that never gets an extension it
            // was adding (`Agent::sync_extensions_with_config` looks once per
            // change).
            let loading = async {
                if task_cancel.is_cancelled() {
                    return Err("Stopped before the agent was loaded".to_string());
                }
                match task_prepared_agent {
                    Some(agent) => Ok(agent),
                    None => task_state
                        .get_agent(task_session_id.clone())
                        .await
                        .map_err(|e| format!("Failed to get session agent: {e}")),
                }
            }
            .shared();

            // An edited message comes with the history before it.
            let history_replaced = AtomicBool::new(false);
            let replace_history = || async {
                if let Some(history) = &override_conversation {
                    if let Err(e) = task_state
                        .session_manager()
                        .replace_conversation(&task_session_id, history)
                        .await
                    {
                        tracing::warn!(
                            "Failed to replace session conversation for {}: {}",
                            task_session_id,
                            e
                        );
                    }
                }
                history_replaced.store(true, Ordering::Relaxed);
            };

            // Dropped at a Stop, at whichever `await` it stands.
            let prepare = async {
                let agent = loading.clone().await?;
                // Apply the configured CHAT provider/model to this turn after the
                // request has claimed the event-bus slot. `apply_chat_model` is
                // deliberately best-effort: an invalid or unreachable configured
                // route leaves the session provider in place, so a settings mistake
                // cannot take down the user's next reply. Not a part of `loading`:
                // after a Stop it would replace the model of the next turn.
                if expected_chat_route.is_none() {
                    crate::chat_model::apply_chat_model(&agent, &task_session_id).await;
                }
                let session = task_state
                    .session_manager()
                    .get_session(&task_session_id, true)
                    .await
                    .map_err(|e| format!("Failed to read session: {e}"))?;

                let session_config = SessionConfig {
                    id: task_session_id.clone(),
                    schedule_id: session.schedule_id.clone(),
                    max_turns: None,
                    retry_config: None,
                };

                let mut all_messages = match &override_conversation {
                    Some(history) => {
                        replace_history().await;
                        history.clone()
                    }
                    None => session.conversation.unwrap_or_default(),
                };
                all_messages.push(user_message.clone());

                // ── Phase 3b: Ambient context from ContextBuilder ──
                {
                    if let Some(digest) = crate::brain_ops::inject_ambient_context(
                        &task_state,
                        &agent,
                        &task_session_id,
                    )
                    .await
                    {
                        // Emit ContextAttached so the frontend can show citation markers
                        if !digest.probed_memories.is_empty()
                            || !digest.recalled_memories.is_empty()
                        {
                            use crate::routes::reply::{ProbedMemoryRef, RecalledMemoryRef};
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
                            publish(
                                Some(task_request_id.clone()),
                                MessageEvent::ContextAttached {
                                    probed_memories: probed,
                                    recalled_memories: recalled,
                                },
                            )
                            .await;
                        }
                    }
                }

                // ── Phase 3: Recall from brain before model invocation ──
                let recall_trace = if let Some(brain) = task_state.brain.as_ref() {
                    let user_query = user_message.as_concat_text();
                    let recognition_ctx =
                        task_state.build_recognition_context(Some(&task_session_id));
                    let recognition_pool = task_state.session_manager().pool_clone().await.ok();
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

                // ── Phase 3c: Inject app catalog + current UI state ──
                {
                    let catalog = &task_state.app_catalog;
                    agent
                        .extend_system_prompt("app_catalog".to_string(), catalog.to_prompt_block())
                        .await;

                    if let Some(ref ctx) = app_context {
                        let tab_name = catalog
                            .find_by_name(&ctx.current_tab)
                            .or_else(|| {
                                catalog.tabs.iter().find(|e| e.tool_type == ctx.current_tab)
                            })
                            .map(|e| e.name.as_str())
                            .unwrap_or(&ctx.current_tab);
                        let mut block =
                            format!("Current UI state: User is on the {} tab.", tab_name);
                        if let Some(ref panel) = ctx.active_panel {
                            if panel != "chat" {
                                block.push_str(&format!(" They have the {} overlay open.", panel));
                            }
                        }
                        if let Some(ref id) = ctx.selected_id {
                            block.push_str(&format!(" They have selected item {}.", id));
                        }
                        agent
                            .extend_system_prompt("app_context".to_string(), block)
                            .await;
                    }

                    // Decision Inbox deep-link (#303): if the user opened this chat to
                    // discuss a specific decision, load it authoritatively (never trust
                    // the frontend for the substance) and inject its full context so the
                    // agent's opening turn already knows the goal, proposal, and reasoning
                    // — no re-explaining. The id rides app_context.view_state. Recall over
                    // the seed query (Phase 3 inject_recall above) covers Recognition.
                    if let Some(decision_id) = app_context
                        .as_ref()
                        .and_then(|c| c.view_state.as_ref())
                        .and_then(|v| v.get("discuss_decision_id"))
                        .and_then(|v| v.as_str())
                    {
                        match task_state.session_manager().pool_clone().await {
                            Ok(pool) => {
                                match permagent::decisions::get_decision(&pool, decision_id).await {
                                    Ok(Some(decision)) => {
                                        // Load the goal's deterministic completion evidence
                                        // (if any) so Henry reviews ground truth, not a
                                        // stale local checkout.
                                        let goal_card = match decision.goal_id.as_deref() {
                                            Some(goal_id) => {
                                                permagent::cards::get_card(&pool, goal_id)
                                                    .await
                                                    .ok()
                                                    .flatten()
                                            }
                                            None => None,
                                        };
                                        let evidence_block = goal_card
                                        .as_ref()
                                        .and_then(|c| {
                                            c.metadata_json.get("dispatch_evidence").cloned()
                                        })
                                        .as_ref()
                                        .and_then(permagent::agents::platform_extensions::orchestrator::format_dispatch_evidence_full);
                                        agent
                                            .extend_system_prompt(
                                                "discuss_decision".to_string(),
                                                format_decision_discussion_block(
                                                    &decision,
                                                    goal_card.as_ref().map(|c| c.title.as_str()),
                                                    evidence_block.as_deref(),
                                                ),
                                            )
                                            .await;
                                    }
                                    Ok(None) => tracing::warn!(
                                        "discuss_decision: decision {} not found",
                                        decision_id
                                    ),
                                    Err(e) => {
                                        tracing::warn!("discuss_decision: load failed: {}", e)
                                    }
                                }
                            }
                            Err(e) => tracing::warn!("discuss_decision: pool unavailable: {}", e),
                        }
                    }
                }

                Ok::<_, String>((agent, session_config, all_messages, recall_trace))
            };
            let prepared = tokio::select! {
                biased;
                _ = task_cancel.cancelled() => None,
                prepared = prepare => Some(prepared),
            };
            // A Stop can also come while the last part is polled.
            let prepared = prepared.filter(|_| !task_cancel.is_cancelled());
            let (agent, session_config, mut all_messages, recall_trace) = match prepared {
                Some(Ok(prepared)) => prepared,
                Some(Err(error)) => {
                    tracing::error!("No reply in {}: {}", task_session_id, error);
                    publish(Some(task_request_id.clone()), MessageEvent::Error { error }).await;
                    // This Error IS the terminal frame — disarm so the guard's
                    // armed-drop handler doesn't publish a duplicate one.
                    _guard.disarm();
                    task_bus
                        .cleanup_request(&task_request_id, registration)
                        .await;
                    return;
                }
                None => {
                    tracing::info!("Request {} stopped before its reply", task_request_id);
                    let sessions = task_state.session_manager();
                    let close = async {
                        if !history_replaced.load(Ordering::Relaxed) {
                            replace_history().await;
                        }
                        let stored = store_unanswered_message(
                            sessions,
                            &task_session_id,
                            user_message,
                            human_origin,
                        )
                        .await;
                        // The chat has its message: a device may speak into it.
                        drop(hold);
                        stored
                    };
                    let figures = get_token_state(sessions, &task_session_id);
                    let ending = end_reply_stream(
                        &task_bus,
                        registration,
                        true,
                        (),
                        close,
                        (TokenState::default(), figures),
                        |event| publish(Some(task_request_id.clone()), event),
                    );
                    // In this task, so that a delete of the chat waits for it.
                    let _ = tokio::join!(ending, loading);
                    _guard.disarm();
                    task_bus
                        .cleanup_request(&task_request_id, registration)
                        .await;
                    return;
                }
            };

            let step = OpenStep::new();
            let reply = agent
                .reply_in_step(
                    user_message.clone(),
                    session_config,
                    Some(task_cancel.clone()),
                    None,
                    human_origin,
                    step.clone(),
                )
                .await;
            // The chat has been read: a device may speak into it again.
            drop(hold);
            let mut stream = match reply {
                Ok(stream) => stream,
                Err(e) => {
                    tracing::error!("Failed to start reply stream: {:?}", e);
                    publish(
                        Some(task_request_id.clone()),
                        MessageEvent::Error {
                            error: e.to_string(),
                        },
                    )
                    .await;
                    // Terminal frame published — disarm (see above).
                    _guard.disarm();
                    task_bus
                        .cleanup_request(&task_request_id, registration)
                        .await;
                    return;
                }
            };

            let mut cancelled = false;
            let mut known_figures = TokenState::default();
            // 2026-11-06 (QA Area 2 B5/B6): memory capture reads only what THIS
            // turn streamed, plus how the stream ended — `all_messages` holds one
            // message per delta and the previous turns' answers.
            let mut turn_messages: Vec<permagent::conversation::message::Message> = Vec::new();
            let mut turn_outcome = crate::brain_ops::TurnOutcome::Completed;
            loop {
                tokio::select! {
                    // After Stop the stream is not polled again: it could go on
                    // to its next step.
                    biased;
                    _ = task_cancel.cancelled() => {
                        tracing::info!("Agent task cancelled for request {}", task_request_id);
                        cancelled = true;
                        turn_outcome = crate::brain_ops::TurnOutcome::Cancelled;
                        break;
                    }
                    response = timeout(Duration::from_millis(500), stream.next()) => {
                        match response {
                            Ok(Some(Ok(AgentEvent::Message(message)))) => {
                                for content in &message.content {
                                    track_tool_telemetry(content, all_messages.messages());
                                    // #84: track the in-flight tool name on the bus so
                                    // /api/henry/status can surface "working: <tool>".
                                    match content {
                                        permagent::conversation::message::MessageContent::ToolRequest(req) => {
                                            if let Ok(tool_call) = &req.tool_call {
                                                task_bus
                                                    .set_current_tool(
                                                        registration,
                                                        Some(tool_call.name.to_string()),
                                                    )
                                                    .await;
                                            }
                                        }
                                        permagent::conversation::message::MessageContent::ToolResponse(_) => {
                                            task_bus.set_current_tool(registration, None).await;
                                        }
                                        _ => {}
                                    }
                                }
                                all_messages.push(message.clone());
                                turn_messages.push(message.clone());
                                let token_state = get_token_state(
                                    task_state.session_manager(),
                                    &task_session_id,
                                )
                                .await;
                                known_figures = token_state.clone();
                                publish(
                                    Some(task_request_id.clone()),
                                    MessageEvent::Message {
                                        message,
                                        token_state,
                                    },
                                )
                                .await;
                            }
                            Ok(Some(Ok(AgentEvent::HistoryReplaced(new_messages)))) => {
                                all_messages = new_messages.clone();
                                publish(
                                    Some(task_request_id.clone()),
                                    MessageEvent::UpdateConversation {
                                        conversation: new_messages,
                                    },
                                )
                                .await;
                            }
                            Ok(Some(Ok(AgentEvent::McpNotification((notification_request_id, n))))) => {
                                publish(
                                    Some(task_request_id.clone()),
                                    MessageEvent::Notification {
                                        request_id: notification_request_id,
                                        message: n,
                                    },
                                )
                                .await;
                            }
                            Ok(Some(Ok(AgentEvent::RuntimeOutcome(_)))) => {}
                            Ok(Some(Err(e))) => {
                                tracing::error!("Error processing message: {}", e);
                                turn_outcome = crate::brain_ops::TurnOutcome::Errored;
                                publish(
                                    Some(task_request_id.clone()),
                                    MessageEvent::Error {
                                        error: e.to_string(),
                                    },
                                )
                                .await;
                                break;
                            }
                            Ok(None) => {
                                // The stream saw the Stop first and ended for it.
                                if task_cancel.is_cancelled() {
                                    cancelled = true;
                                    turn_outcome = crate::brain_ops::TurnOutcome::Cancelled;
                                }
                                break;
                            }
                            Err(_) => {
                                // Timeout — check if the bus still has subscribers
                                continue;
                            }
                        }
                    }
                }
            }

            let step_sessions = Arc::clone(&agent.config.session_manager);
            let step_session_id = task_session_id.clone();
            let reply_end = end_reply_stream(
                &task_bus,
                registration,
                cancelled,
                stream,
                // Owns the last handle on the step: dropped before its end, it
                // takes the calls that still run with it.
                async move { step.close(&step_sessions, &step_session_id).await },
                (
                    known_figures,
                    get_token_state(task_state.session_manager(), &task_session_id),
                ),
                |event| publish(Some(task_request_id.clone()), event),
            )
            .await;

            let traced_assistant_reply =
                crate::brain_ops::assemble_turn_assistant_text(&turn_messages);
            recall_trace.finish(traced_assistant_reply);

            // ── Phase 4: Remember turn after response completes ──
            // Not for a turn that a delete of its session cut off, also when
            // that delete failed: then the transcript stays, but this turn's
            // memory is not written (see `ClosedForDelete`).
            let skip_capture = reply_end.skip_brain_capture;
            if let Some(brain) = task_state.brain.as_ref().filter(|_| !skip_capture) {
                let user_text = user_message.as_concat_text();
                // This turn's chunks only; nothing when it produced no answer, and
                // a cut-off answer is marked incomplete (QA 2026-11-06 B5/B6).
                let assistant_text =
                    crate::brain_ops::chat_turn_memory_text(&turn_messages, turn_outcome)
                        .unwrap_or_default();
                let turn_idx = all_messages.len();

                if !user_text.is_empty() && !assistant_text.is_empty() {
                    // See reply.rs: tool-call arguments are corroboration evidence
                    // that only exists at write time.
                    let tool_text = crate::brain_ops::turn_tool_call_text(all_messages.messages());
                    let pool = task_state.session_manager().pool_clone().await.ok();
                    if let Err(error) = crate::brain_ops::persist_chat_turn(
                        brain.clone(),
                        pool,
                        task_session_id.clone(),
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

            // Telemetry
            let session_duration = session_start.elapsed();

            if let Ok(session) = task_state
                .session_manager()
                .get_session(&task_session_id, true)
                .await
            {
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

            let final_token_state =
                get_token_state(task_state.session_manager(), &task_session_id).await;

            // Activity: chat turn completed
            permagent::events::activity::emit_activity(
                permagent::events::activity::chat_turn_completed(
                    &task_session_id,
                    session_start.elapsed().as_millis() as u64,
                    final_token_state.input_tokens,
                    final_token_state.output_tokens,
                ),
            );

            if !reply_end.finish_published {
                publish(
                    Some(task_request_id.clone()),
                    MessageEvent::Finish {
                        reason: "stop".to_string(),
                        token_state: final_token_state,
                    },
                )
                .await;
            }

            _guard.disarm();
            task_bus
                .cleanup_request(&task_request_id, registration)
                .await;
        }),
    )));

    Ok(Json(SessionReplyResponse { request_id }))
}

/// What the end of a reply's stream decided for the rest of its task.
struct ReplyEnd {
    /// The Finish frame is already out; the task must not publish another.
    finish_published: bool,
    /// A delete of the session cut the turn off: skip its Brain capture, also
    /// when that delete failed. Then the transcript stays, but this turn's
    /// memory is not written.
    skip_brain_capture: bool,
}

/// How long a stopped turn's Finish waits for its record and its token figures
/// together.
const FINISH_WAIT: Duration = Duration::from_secs(3);

/// End a reply's agent stream once its loop has stopped. The stream is
/// dropped here, never polled again, so nothing of the turn starts and nothing
/// from it is published after this point; a paid call it still held is
/// concluded by its reservation guard.
///
/// A cancelled turn is then closed: `close` stores what its last step did, and
/// from then on the chat takes the next message. Its Finish frame follows at
/// once, because a client reads the chat again on it, and does not wait longer
/// than [`FINISH_WAIT`]. A delete of the session ends `close`, and nothing is
/// stored.
///
/// `figures` are for that frame: the last known ones, and the question for the
/// newest, whose answer counts only if it comes in the same time.
async fn end_reply_stream<S, C, T, P, F>(
    bus: &SessionEventBus,
    registration: u64,
    cancelled: bool,
    stream: S,
    close: C,
    figures: (TokenState, T),
    publish: P,
) -> ReplyEnd
where
    C: std::future::Future<Output = anyhow::Result<()>>,
    T: std::future::Future<Output = TokenState>,
    P: FnOnce(MessageEvent) -> F,
    F: std::future::Future<Output = ()>,
{
    drop(stream);
    if cancelled {
        let finish_by = tokio::time::Instant::now() + FINISH_WAIT;
        let mut closing = std::pin::pin!(async {
            tokio::select! {
                biased;
                _ = bus.cancelled_for_delete(registration) => {}
                closed = close => {
                    if let Err(e) = closed {
                        tracing::error!("Failed to store what a stopped turn did: {e}");
                    }
                }
            }
            // Here, not after the frame: nothing below stores anything.
            bus.record_stored(registration).await;
        });
        let closed = timeout_at(finish_by, closing.as_mut()).await.is_ok();
        let (known, newest) = figures;
        let token_state = timeout_at(finish_by, newest).await.unwrap_or(known);
        publish(MessageEvent::Finish {
            reason: "stop".to_string(),
            token_state,
        })
        .await;
        if !closed {
            closing.await;
        }
    } else {
        bus.record_stored(registration).await;
    }
    ReplyEnd {
        finish_published: cancelled,
        skip_brain_capture: bus.is_cancelled_for_delete(registration).await,
    }
}

// ── POST /sessions/{id}/cancel ──────────────────────────────────────────

#[utoipa::path(
    post,
    path = "/sessions/{id}/cancel",
    params(
        ("id" = String, Path, description = "Session ID"),
    ),
    request_body = CancelRequest,
    responses(
        (status = 200, description = "Honest cancel result", body = CancelResponse),
    )
)]
pub async fn session_cancel(
    State(state): State<Arc<AppState>>,
    Path(session_id): Path<String>,
    Json(request): Json<CancelRequest>,
) -> Json<CancelResponse> {
    // Always 200 with an honest body. "No bus for this session" and "bus has
    // no such request" both mean the same thing to the caller — nothing is
    // running, nothing was cancelled, and no terminal frame is coming — so
    // they share `cancelled: false` rather than an ambiguous 404 (which the
    // client cannot distinguish from a wrong URL, and which previously hid
    // behind an unconditional 200 that lied about cancelling nothing).
    let cancelled = match state.get_event_bus(&session_id).await {
        Some(bus) => bus.cancel_request(&request.request_id).await,
        None => false,
    };
    Json(CancelResponse { cancelled })
}

// ── Route registration ──────────────────────────────────────────────────

pub fn event_routes(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/sessions/{id}/events", get(session_events))
        .with_state(state)
}

/// Shared with the Face ID check, which buffers a signed body before these
/// layers run.
pub(crate) const REPLY_BODY_LIMIT: usize = 50 * 1024 * 1024;
pub(crate) const PRIVATE_REPLY_BODY_LIMIT: usize = 128 * 1024;

pub fn control_routes(state: Arc<AppState>) -> Router {
    Router::new()
        .route(
            "/sessions/{id}/reply",
            post(session_reply_with_principal).layer(DefaultBodyLimit::max(REPLY_BODY_LIMIT)),
        )
        .route(
            "/sessions/{id}/private-media/reply",
            post(private_session_reply).layer(DefaultBodyLimit::max(PRIVATE_REPLY_BODY_LIMIT)),
        )
        .route("/sessions/{id}/cancel", post(session_cancel))
        .with_state(state)
}

#[cfg(test)]
mod reply_end_tests {
    use super::*;
    use std::sync::Mutex as StdMutex;

    /// An agent stream that must never be polled again once its reply ends.
    fn unpollable() -> impl Stream<Item = ()> {
        futures::stream::poll_fn(|_| -> std::task::Poll<Option<()>> {
            panic!("a reply's stream must not be polled after its loop has ended")
        })
    }

    /// The close of a turn that has nothing left to store.
    fn stored() -> std::future::Ready<anyhow::Result<()>> {
        std::future::ready(Ok(()))
    }

    /// Token figures that are there at once.
    fn figures() -> (TokenState, std::future::Ready<TokenState>) {
        let newest = std::future::ready(TokenState::default());
        (TokenState::default(), newest)
    }

    fn recorder() -> (
        Arc<StdMutex<Vec<MessageEvent>>>,
        impl FnOnce(MessageEvent) -> std::future::Ready<()>,
    ) {
        let published = Arc::new(StdMutex::new(Vec::new()));
        let sink = Arc::clone(&published);
        let publish = move |event| {
            sink.lock().unwrap().push(event);
            std::future::ready(())
        };
        (published, publish)
    }

    /// A cancelled reply publishes its Finish at once and exactly once, never
    /// polls the stream again, and leaves the active request list at once.
    #[tokio::test]
    async fn a_cancelled_reply_finishes_at_once() {
        let bus = SessionEventBus::new();
        let (token, r1) = bus.register_request("r1".to_string()).await;
        bus.cancel_request("r1").await;
        assert!(token.is_cancelled());
        assert!(bus.active_request_ids().await.is_empty());
        let (published, publish) = recorder();

        let token_state = figures();
        let end =
            end_reply_stream(&bus, r1, true, unpollable(), stored(), token_state, publish).await;

        {
            let published = published.lock().unwrap();
            assert_eq!(published.len(), 1, "exactly one frame");
            assert!(matches!(published[0], MessageEvent::Finish { .. }));
        }
        assert!(
            end.finish_published,
            "the task must not publish a second Finish"
        );
        assert!(
            !end.skip_brain_capture,
            "a plain cancel keeps the Brain capture"
        );
        assert!(bus.active_request_ids().await.is_empty());
    }

    /// A turn cancelled by its session's delete also skips its Brain capture.
    #[tokio::test]
    async fn a_reply_cancelled_by_a_delete_skips_its_brain_capture() {
        let bus = SessionEventBus::new();
        let (_, r1) = bus.register_request("r1".to_string()).await;
        let _closed = bus.cancel_all_requests_for_delete().await;
        let (published, publish) = recorder();

        let token_state = figures();
        let end =
            end_reply_stream(&bus, r1, true, unpollable(), stored(), token_state, publish).await;

        assert_eq!(published.lock().unwrap().len(), 1);
        assert!(end.skip_brain_capture);
    }

    /// So does a turn that had already been replaced when the delete came.
    #[tokio::test]
    async fn a_replaced_reply_skips_its_brain_capture_in_a_delete() {
        let bus = SessionEventBus::new();
        let (_, r1) = bus.try_register_request("r1".to_string()).await.unwrap();
        bus.cancel_request("r1").await;
        bus.record_stored(r1).await;
        bus.try_register_request("r2".to_string()).await.unwrap();
        let _closed = bus.cancel_all_requests_for_delete().await;
        let (_published, publish) = recorder();

        let token_state = figures();
        let end =
            end_reply_stream(&bus, r1, true, unpollable(), stored(), token_state, publish).await;

        assert!(end.skip_brain_capture);
    }

    /// A reply that was not cancelled publishes nothing here; its task
    /// publishes the Finish after the Brain capture.
    #[tokio::test]
    async fn an_uncancelled_reply_leaves_its_finish_to_the_task() {
        let bus = SessionEventBus::new();
        let (_, r1) = bus.register_request("r1".to_string()).await;
        let (published, publish) = recorder();

        let token_state = figures();
        let close = async { panic!("the loop stores the steps of a turn that nobody stopped") };
        let end =
            end_reply_stream(&bus, r1, false, unpollable(), close, token_state, publish).await;

        assert!(published.lock().unwrap().is_empty());
        assert!(!end.finish_published);
        assert!(!end.skip_brain_capture);
    }

    /// A client reads the chat again on Finish, so the record is there by then.
    /// The next message may come as soon as both are out.
    #[tokio::test(start_paused = true)]
    async fn a_stopped_reply_finishes_after_its_record() {
        let bus = SessionEventBus::new();
        let (_, r1) = bus.try_register_request("r1".to_string()).await.unwrap();
        bus.cancel_request("r1").await;
        let (published, publish) = recorder();
        let before = Arc::clone(&published);
        let close = async {
            tokio::task::yield_now().await;
            assert!(before.lock().unwrap().is_empty(), "Finish came first");
            Ok(())
        };
        let began = tokio::time::Instant::now();

        let token_state = figures();
        end_reply_stream(&bus, r1, true, unpollable(), close, token_state, publish).await;

        assert_eq!(published.lock().unwrap().len(), 1);
        assert!(bus.try_register_request("r2".to_string()).await.is_ok());
        assert!(began.elapsed().is_zero(), "nothing waited for a clock");
    }

    /// Storing takes too long: Finish goes out, the storing goes on, and the
    /// next message still comes after it.
    #[tokio::test(start_paused = true)]
    async fn a_slow_record_holds_the_next_message_but_not_the_finish() {
        let bus = SessionEventBus::new();
        let (_, r1) = bus.try_register_request("r1".to_string()).await.unwrap();
        bus.cancel_request("r1").await;
        let (store, storing) = tokio::sync::oneshot::channel::<()>();
        let (finished, finish) = tokio::sync::oneshot::channel();
        let began = tokio::time::Instant::now();
        let close = async move { Ok(storing.await?) };
        let publish = move |_| {
            let _ = finished.send(());
            std::future::ready(())
        };

        let token_state = figures();
        let ending = end_reply_stream(&bus, r1, true, unpollable(), close, token_state, publish);
        tokio::join!(ending, async {
            finish.await.expect("a Finish frame");
            assert_eq!(began.elapsed().as_secs(), FINISH_WAIT.as_secs());
            let mut next = std::pin::pin!(bus.try_register_request("r2".to_string()));
            assert!(futures::poll!(next.as_mut()).is_pending(), "not stored yet");
            store.send(()).unwrap();
            assert!(next.await.is_ok(), "it is stored now");
        });
    }

    /// The newest token figures do not come. The next message does not wait for
    /// them, and Finish goes out in its time with the known ones.
    #[tokio::test(start_paused = true)]
    async fn late_figures_hold_neither_the_next_message_nor_the_finish() {
        let bus = SessionEventBus::new();
        let (_, r1) = bus.try_register_request("r1".to_string()).await.unwrap();
        bus.cancel_request("r1").await;
        let (published, publish) = recorder();
        let began = tokio::time::Instant::now();
        let known = TokenState {
            total_tokens: 7,
            ..TokenState::default()
        };

        let token_state = (known, std::future::pending());
        let ending = end_reply_stream(&bus, r1, true, unpollable(), stored(), token_state, publish);
        tokio::join!(ending, async {
            let next = bus.try_register_request("r2".to_string()).await;
            assert!(next.is_ok(), "the record is stored");
            assert!(began.elapsed().is_zero(), "it waited for the figures");
        });

        assert_eq!(began.elapsed().as_secs(), FINISH_WAIT.as_secs());
        let published = published.lock().unwrap();
        let [MessageEvent::Finish { token_state, .. }] = &published[..] else {
            panic!("not one Finish frame");
        };
        assert_eq!(token_state.total_tokens, 7);
    }

    /// A delete waits for nobody's grace: the closing turn is dropped, and
    /// nothing of it is stored.
    #[tokio::test(start_paused = true)]
    async fn a_delete_ends_the_closing_of_a_stopped_reply() {
        let bus = SessionEventBus::new();
        let (_, r1) = bus.try_register_request("r1".to_string()).await.unwrap();
        bus.cancel_request("r1").await;
        let (_published, publish) = recorder();
        let began = tokio::time::Instant::now();

        let token_state = figures();
        let close = std::future::pending();
        let ending = end_reply_stream(&bus, r1, true, unpollable(), close, token_state, publish);
        let (end, _closed) = tokio::join!(ending, bus.cancel_all_requests_for_delete());

        assert!(began.elapsed().is_zero(), "it waited for the grace");
        assert!(end.skip_brain_capture);
    }
}

#[cfg(test)]
mod bus_of_chat_tests {
    use super::*;
    use axum::body::Body;
    use permagent::config::GooseMode;
    use permagent::session::session_manager::SessionType;
    use serial_test::serial;
    use tower::ServiceExt;

    /// No chat of these tests gets this id.
    const UNKNOWN: &str = "20000101_1";

    async fn new_state() -> Arc<AppState> {
        crate::test_support::test_root();
        AppState::new(true).await.unwrap()
    }

    async fn new_chat(state: &AppState) -> String {
        state
            .session_manager()
            .create_session(
                crate::test_support::test_root(),
                "bus of a chat".to_string(),
                SessionType::User,
                GooseMode::Auto,
            )
            .await
            .unwrap()
            .id
    }

    /// The whole delete, as the Mac's app asks for it.
    async fn delete_chat(state: &Arc<AppState>, session_id: &str) {
        let request = http::Request::delete(format!("/api/sessions/{session_id}"))
            .extension(AuthPrincipal::Master)
            .body(Body::empty())
            .unwrap();
        let routes = crate::routes::session::routes(state.clone());
        let answer = routes.oneshot(request).await.unwrap();
        assert_eq!(answer.status(), http::StatusCode::OK);
    }

    /// The reply had its bus and had seen its chat when the delete came.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_reply_that_a_delete_overtakes_gets_no_turn() {
        let state = new_state().await;
        let session_id = new_chat(&state).await;
        let (bus, _) = bus_of_chat(&state, &session_id).await.unwrap();
        delete_chat(&state, &session_id).await;

        let refusal = take_turn(&bus, "late").await.err();
        assert_eq!(refusal.expect("it got a turn").message, SESSION_CLOSING);
        assert!(state.get_event_bus(&session_id).await.is_none());
        assert!(!state.agent_manager.has_session(&session_id).await);
    }

    /// A device's message waits for a stopped turn, and meanwhile the chat
    /// becomes a private one, for which other rules hold.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_device_is_refused_when_its_chat_turns_private_while_it_waits() {
        let state = new_state().await;
        let session_id = new_chat(&state).await;
        let bus = state.get_or_create_event_bus(&session_id).await;
        let (_, stopped) = bus.try_register_request("stopped".into()).await.unwrap();
        bus.cancel_request("stopped").await;
        let request = SessionReplyRequest {
            request_id: uuid::Uuid::new_v4().to_string(),
            user_message: Message::user().with_text("hello"),
            origin: Default::default(),
            override_conversation: None,
            app_context: None,
            attachment_ids: Vec::new(),
            expected_chat_route: None,
            chat_state: None,
            approved_actions: None,
        };
        // With Face ID the chat's state is compared anyway.
        let phone = Some(Device {
            id: "phone".to_string(),
            proved: false,
        });
        let (rig, id) = (state.clone(), session_id.clone());
        let mut reply = Box::pin(session_reply_inner(rig, id, request, None, false, phone));
        // Nothing tells that it waits for the slot. It does as soon as it has
        // read the chat, and goes on doing so for 4 s.
        let waited = timeout(Duration::from_secs(2), reply.as_mut()).await;
        assert!(waited.is_err(), "it did not wait for the stopped turn");
        let pool = state.session_manager().pool_clone().await.unwrap();
        sqlx::query("INSERT INTO henry_media_private_sessions(session_id) VALUES (?)")
            .bind(&session_id)
            .execute(&pool)
            .await
            .unwrap();
        bus.record_stored(stopped).await;

        let refusal = reply.await.expect_err("it got a turn");
        assert_eq!(refusal.code, Some("chat_moved"));
        assert!(
            bus.active_request_ids().await.is_empty(),
            "the slot is free"
        );
    }

    /// As if a delete had finished between the two looks: only the second half
    /// runs after it, and that makes a bus first.
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_chat_deleted_between_the_two_looks_leaves_no_bus() {
        let state = new_state().await;
        let session_id = new_chat(&state).await;
        delete_chat(&state, &session_id).await;

        let refusal = bus_then_chat(&state, &session_id).await.err();
        let status = refusal.expect("it found the chat").status;
        assert_eq!(status, http::StatusCode::NOT_FOUND);
        assert!(state.get_event_bus(&session_id).await.is_none());
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn an_unused_bus_goes_with_its_last_holder() {
        let state = new_state().await;
        let first = state.get_or_create_event_bus(UNKNOWN).await;
        let second = state.get_or_create_event_bus(UNKNOWN).await;
        assert!(Arc::ptr_eq(&first, &second));
        drop(first);
        assert!(state.get_event_bus(UNKNOWN).await.is_some());
        drop(second);
        assert!(state.get_event_bus(UNKNOWN).await.is_none());

        // A bus that is no longer the one in the map leaves the new entry.
        let old = state.get_or_create_event_bus(UNKNOWN).await;
        state.remove_event_bus(UNKNOWN).await;
        let new = state.get_or_create_event_bus(UNKNOWN).await;
        drop(old);
        let known = state.get_event_bus(UNKNOWN).await;
        assert!(known.is_some_and(|bus| Arc::ptr_eq(&bus, &new)));

        // One with events stays: a client that comes back replays them.
        new.publish(None, MessageEvent::Ping).await;
        let kept = Arc::downgrade(&new);
        drop(new);
        assert!(state.get_event_bus(UNKNOWN).await.is_some());
        state.remove_event_bus(UNKNOWN).await;
        assert!(kept.upgrade().is_none(), "the delete of a chat frees it");
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn a_reply_that_hangs_up_during_the_look_up_leaves_no_bus() {
        let state = new_state().await;
        let mut look_up = Box::pin(bus_then_chat(&state, UNKNOWN));
        assert!(futures::poll!(look_up.as_mut()).is_pending());
        let made = state.get_event_bus(UNKNOWN).await.is_some();
        assert!(made, "it has its bus and waits for the chat");
        // The server drops a handler whose client has gone.
        drop(look_up);
        assert!(state.get_event_bus(UNKNOWN).await.is_none());
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn an_event_stream_for_an_unknown_chat_leaves_no_bus() {
        let state = new_state().await;
        let answer = session_events(
            State(state.clone()),
            Path(UNKNOWN.to_string()),
            Query(SessionEventsQuery {
                last_event_id: None,
            }),
            HeaderMap::new(),
            None,
        )
        .await;
        assert_eq!(answer.err(), Some(http::StatusCode::NOT_FOUND));
        assert!(state.get_event_bus(UNKNOWN).await.is_none());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use permagent::config::GooseMode;
    use permagent::session::session_manager::SessionType;
    use serial_test::serial;

    #[test]
    fn prepared_image_route_must_match_the_current_effective_route() {
        let expected = permagent::config::RoleModel::new("openai", "gpt-6-sol");
        assert!(prepared_route_matches(&expected, Some(&expected)));
        assert!(!prepared_route_matches(
            &expected,
            Some(&permagent::config::RoleModel::new("openai", "o3-mini"))
        ));
        assert!(!prepared_route_matches(&expected, None));
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn rejected_prepared_provider_leaves_attachments_unlinked_and_releases_slot() {
        crate::test_support::test_root();
        let state = AppState::new(true).await.unwrap();
        let session = state
            .session_manager()
            .create_session(
                std::path::PathBuf::from("/tmp"),
                "prepared image route failure".to_string(),
                SessionType::User,
                GooseMode::default(),
            )
            .await
            .unwrap();
        let config = permagent::config::Config::global();
        let previous_provider = config.get_param::<String>("chat_provider").ok();
        let previous_model = config.get_param::<String>("chat_model").ok();
        config
            .set_param("chat_provider", "missing-test-provider")
            .unwrap();
        config.set_param("chat_model", "test-image-model").unwrap();

        let request_id = uuid::Uuid::new_v4().to_string();
        let result = session_reply(
            State(state.clone()),
            Path(session.id.clone()),
            Json(SessionReplyRequest {
                request_id: request_id.clone(),
                user_message: Message::user().with_text("inspect image"),
                origin: Default::default(),
                override_conversation: None,
                app_context: None,
                attachment_ids: vec!["attachment-that-must-not-link".to_string()],
                expected_chat_route: Some(ExpectedChatRoute {
                    provider: "missing-test-provider".to_string(),
                    model: "test-image-model".to_string(),
                }),
                chat_state: None,
                approved_actions: None,
            }),
        )
        .await;

        match previous_provider {
            Some(value) => config.set_param("chat_provider", value).unwrap(),
            None => config.delete("chat_provider").unwrap(),
        }
        match previous_model {
            Some(value) => config.set_param("chat_model", value).unwrap(),
            None => config.delete("chat_model").unwrap(),
        }

        let error = result.expect_err("the unknown provider must fail before linking");
        assert_eq!(error.status, axum::http::StatusCode::CONFLICT);
        assert!(error
            .message
            .contains("Could not apply the selected image model"));
        let bus = state.get_or_create_event_bus(&session.id).await;
        assert!(bus.active_request_ids().await.is_empty());
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn attachment_link_failure_releases_the_registered_slot() {
        crate::test_support::test_root();
        let state = AppState::new(true).await.unwrap();
        let session = state
            .session_manager()
            .create_session(
                std::path::PathBuf::from("/tmp"),
                "attachment link failure".to_string(),
                SessionType::User,
                GooseMode::default(),
            )
            .await
            .unwrap();
        let request_id = uuid::Uuid::new_v4().to_string();
        let result = session_reply(
            State(state.clone()),
            Path(session.id.clone()),
            Json(SessionReplyRequest {
                request_id: request_id.clone(),
                user_message: Message::user().with_text("inspect image"),
                origin: Default::default(),
                override_conversation: None,
                app_context: None,
                attachment_ids: vec!["attachment-does-not-exist".to_string()],
                expected_chat_route: None,
                chat_state: None,
                approved_actions: None,
            }),
        )
        .await;
        let error = result.expect_err("invalid attachment identity must be rejected");
        assert_eq!(error.status, axum::http::StatusCode::BAD_REQUEST);
        let bus = state.get_or_create_event_bus(&session.id).await;
        assert!(bus.active_request_ids().await.is_empty());
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn saved_session_only_model_is_a_valid_image_route_without_global_defaults() {
        crate::test_support::test_root();
        let state = AppState::new(true).await.unwrap();
        let session = state
            .session_manager()
            .create_session(
                std::path::PathBuf::from("/tmp"),
                "session-only image route".to_string(),
                SessionType::User,
                GooseMode::default(),
            )
            .await
            .unwrap();
        let config = permagent::config::Config::global();
        let keys = [
            "chat_provider",
            "chat_model",
            "GOOSE_PROVIDER",
            "GOOSE_MODEL",
        ];
        let old: Vec<_> = keys
            .iter()
            .map(|key| (*key, config.get_param::<String>(key).ok()))
            .collect();
        let old_env = [
            ("GOOSE_PROVIDER", std::env::var_os("GOOSE_PROVIDER")),
            ("GOOSE_MODEL", std::env::var_os("GOOSE_MODEL")),
        ];
        std::env::remove_var("GOOSE_PROVIDER");
        std::env::remove_var("GOOSE_MODEL");
        config.set_param("chat_provider", "session").unwrap();
        config.set_param("chat_model", "session").unwrap();
        config.delete("GOOSE_PROVIDER").unwrap();
        config.delete("GOOSE_MODEL").unwrap();
        state
            .session_manager()
            .update(&session.id)
            .provider_name("ollama")
            .model_config(permagent::model::ModelConfig::new("llama3.2").unwrap())
            .apply()
            .await
            .unwrap();

        let request_id = uuid::Uuid::new_v4().to_string();
        let result = session_reply(
            State(state.clone()),
            Path(session.id.clone()),
            Json(SessionReplyRequest {
                request_id: request_id.clone(),
                user_message: Message::user().with_text("inspect image"),
                origin: Default::default(),
                override_conversation: None,
                app_context: None,
                attachment_ids: Vec::new(),
                expected_chat_route: Some(ExpectedChatRoute {
                    provider: "ollama".to_string(),
                    model: "llama3.2".to_string(),
                }),
                chat_state: None,
                approved_actions: None,
            }),
        )
        .await;

        for (key, value) in old {
            match value {
                Some(value) => config.set_param(key, value).unwrap(),
                None => config.delete(key).unwrap(),
            }
        }
        for (key, value) in old_env {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }

        let response = result.expect("stored session-only provider/model should be accepted");
        assert_eq!(response.0.request_id, request_id);
        let bus = state.get_or_create_event_bus(&session.id).await;
        bus.cancel_request(&request_id).await;
        tokio::time::timeout(Duration::from_secs(5), async {
            // The cancel empties the active list at once; only this waits for
            // the reply task to end.
            while bus.has_unfinished_requests().await {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("cancelled accepted turn should release its slot");
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn session_route_projection_uses_registry_capability_and_ignores_incomplete_globals() {
        crate::test_support::test_root();
        let state = AppState::new(true).await.unwrap();
        let session = state
            .session_manager()
            .create_session(
                std::path::PathBuf::from("/tmp"),
                "session route projection".to_string(),
                SessionType::User,
                GooseMode::default(),
            )
            .await
            .unwrap();
        let config = permagent::config::Config::global();
        let keys = [
            "chat_provider",
            "chat_model",
            "GOOSE_PROVIDER",
            "GOOSE_MODEL",
        ];
        let old: Vec<_> = keys
            .iter()
            .map(|key| (*key, config.get_param::<String>(key).ok()))
            .collect();
        let old_env = [
            ("GOOSE_PROVIDER", std::env::var_os("GOOSE_PROVIDER")),
            ("GOOSE_MODEL", std::env::var_os("GOOSE_MODEL")),
        ];
        std::env::remove_var("GOOSE_PROVIDER");
        std::env::remove_var("GOOSE_MODEL");
        config.set_param("chat_provider", "session").unwrap();
        config.set_param("chat_model", "session").unwrap();
        config.delete("GOOSE_PROVIDER").unwrap();
        config.delete("GOOSE_MODEL").unwrap();

        let set_saved_route = |model: &str| {
            state
                .session_manager()
                .update(&session.id)
                .provider_name("openai")
                .model_config(permagent::model::ModelConfig::new(model).unwrap())
        };
        set_saved_route("gpt-6-sol").apply().await.unwrap();
        let native = crate::routes::config_management::read_session_chat_route(
            State(state.clone()),
            Path(session.id.clone()),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(
            (native.provider.as_str(), native.model.as_str()),
            ("openai", "gpt-6-sol")
        );
        assert_eq!(native.supports_image_input, Some(true));

        set_saved_route("o3-mini").apply().await.unwrap();
        let text_only = crate::routes::config_management::read_session_chat_route(
            State(state.clone()),
            Path(session.id.clone()),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(text_only.supports_image_input, Some(false));

        // An incomplete global provider preference cannot displace the saved
        // route or produce an empty/partial provider+model pair.
        set_saved_route("gpt-6-sol").apply().await.unwrap();
        config.set_param("GOOSE_PROVIDER", "anthropic").unwrap();
        let with_partial_global = crate::routes::config_management::read_session_chat_route(
            State(state.clone()),
            Path(session.id.clone()),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(
            (
                with_partial_global.provider.as_str(),
                with_partial_global.model.as_str()
            ),
            ("openai", "gpt-6-sol")
        );

        for (key, value) in old {
            match value {
                Some(value) => config.set_param(key, value).unwrap(),
                None => config.delete(key).unwrap(),
            }
        }
        for (key, value) in old_env {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }

    /// Read frames until one carries `data: {json}` and return the JSON.
    async fn next_data_frame(stream: &mut SseEventStream) -> serde_json::Value {
        loop {
            let chunk = tokio::time::timeout(Duration::from_secs(5), stream.next())
                .await
                .expect("frame within 5s")
                .expect("stream still open")
                .unwrap();
            let text = String::from_utf8(chunk.to_vec()).unwrap();
            if let Some(json) = text.lines().find_map(|l| l.strip_prefix("data: ")) {
                return serde_json::from_str(json).unwrap();
            }
        }
    }

    async fn open_events(state: &Arc<AppState>, sid: &str) -> SseEventStream {
        match session_events(
            State(state.clone()),
            Path(sid.to_string()),
            Query(SessionEventsQuery {
                last_event_id: None,
            }),
            HeaderMap::new(),
            None,
        )
        .await
        {
            Ok(stream) => stream,
            Err(status) => panic!("session events should open, got {status}"),
        }
    }

    /// Inbox fix group: goal headlines are title-free (D1), so the
    /// discuss-decision block must name the goal, or the agent opens the
    /// conversation not knowing which goal the user is asking about.
    #[test]
    fn the_discussion_block_names_the_goal() {
        let d = permagent::decisions::Decision {
            id: "d-1".to_string(),
            kind: "unblock".to_string(),
            goal_id: Some("g-1".to_string()),
            project_id: None,
            tier: 1,
            headline: "Goal ran out of time and needs your direction".to_string(),
            detail: "Goal g-1 parked: wallclock cap exhausted".to_string(),
            payload: serde_json::json!({"reason": "wallclock_cap"}),
            rank: None,
            status: "open".to_string(),
            answer: None,
            answer_note: None,
            answer_choice_id: None,
            answer_input: None,
            acted_by: None,
            created_at: "2026-09-26T00:00:00.000Z".to_string(),
            resolved_at: None,
            staged_answer: None,
        };
        let block = format_decision_discussion_block(&d, Some("Add CSV export"), None);
        assert!(
            block.contains(
                "- Summary: Goal ran out of time and needs your direction (goal: Add CSV export)"
            ),
            "{block}"
        );
        let block = format_decision_discussion_block(&d, None, None);
        assert!(block.contains("- Summary: Goal ran out of time and needs your direction\n"));
    }

    /// 2026-11-06 QA flow-tests Area 6 Flow 3 (F7): the phone moved off legacy
    /// `POST /reply` — which cancels the agent the moment its SSE client hangs
    /// up — onto `POST /sessions/{id}/reply` + `GET /sessions/{id}/events`.
    /// That is only durable if dropping the events stream (phone locked,
    /// signal lost) leaves the turn running, and a reconnecting client is told
    /// the turn is still active and gets the frames it missed. Pin both.
    ///
    /// The live turn is modelled exactly as `session_reply` registers it: a
    /// cancel token in the session bus's request slot (driving a real agent
    /// turn would need a model provider, which unit tests must not call).
    #[tokio::test(flavor = "multi_thread")]
    #[serial]
    async fn dropping_the_events_stream_leaves_the_turn_running_and_visible_on_reconnect() {
        crate::test_support::test_root();
        let state = AppState::new(true).await.unwrap();
        let session = state
            .session_manager()
            .create_session(
                std::path::PathBuf::from("/tmp"),
                "F7 phone durability".to_string(),
                SessionType::User,
                GooseMode::default(),
            )
            .await
            .unwrap();
        let sid = session.id.clone();
        let rid = uuid::Uuid::new_v4().to_string();

        let bus = state.get_or_create_event_bus(&sid).await;
        let (turn, registration) = bus.try_register_request(rid.clone()).await.unwrap();

        // The phone opens the session stream and sees its own turn listed.
        let mut stream = open_events(&state, &sid).await;
        let first = next_data_frame(&mut stream).await;
        assert_eq!(first["type"], "ActiveRequests");
        assert_eq!(first["request_ids"], serde_json::json!([rid.clone()]));

        // The phone locks: the client goes away. Give the forwarding task a
        // few heartbeat ticks (500 ms) to notice the closed channel and exit.
        drop(stream);
        tokio::time::sleep(Duration::from_millis(1500)).await;

        assert!(
            !turn.is_cancelled(),
            "a dropped session-events client must not cancel the running turn"
        );
        assert_eq!(bus.active_request_ids().await, vec![rid.clone()]);

        // The turn finishes while nobody is watching.
        bus.publish(
            Some(rid.clone()),
            MessageEvent::Finish {
                reason: "stop".to_string(),
                token_state: get_token_state(state.session_manager(), &sid).await,
            },
        )
        .await;

        // Reconnect: the turn is still reported active (cleanup has not run
        // yet), and the missed terminal frame is replayed, tagged with the
        // request id the phone filters on.
        let mut again = open_events(&state, &sid).await;
        let reopened = next_data_frame(&mut again).await;
        assert_eq!(reopened["type"], "ActiveRequests");
        assert_eq!(reopened["request_ids"], serde_json::json!([rid.clone()]));
        let replayed = next_data_frame(&mut again).await;
        assert_eq!(replayed["type"], "Finish");
        assert_eq!(replayed["chat_request_id"], serde_json::json!(rid.clone()));

        bus.cleanup_request(&rid, registration).await;
        assert!(bus.active_request_ids().await.is_empty());
    }
}
