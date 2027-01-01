//! Permagent Event Bus — global broadcast channel for runtime events.
//!
//! Every meaningful runtime action emits a [`PermagentEvent`] via [`emit()`].
//! WebSocket handlers and other consumers call [`subscribe()`] to receive a
//! live stream plus access to the replay buffer (last 1000 events).

pub mod activity;
pub mod clipboard_intercept;
pub mod nav_intercept;
pub mod voice_origin;
pub mod voice_pronounce;
pub mod voice_remainder;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;
use tokio::sync::{broadcast, oneshot};
use uuid::Uuid;

/// Self-knowledge descriptor for the World View surface — the live 3D
/// visualization fed by this event bus over `/events`. Co-located here;
/// aggregated by `crate::agents::self_knowledge`. Static — always-on,
/// editorial-only.
pub const WORLD_VIEW_FEATURE: crate::agents::self_knowledge::FeatureDescriptor =
    crate::agents::self_knowledge::FeatureDescriptor {
        id: "world_view",
        display_name: "World View",
        category: crate::agents::self_knowledge::FeatureCategory::Surface,
        what_it_does: "A live 3D world where your agents are embodied and animate from your real memory recall, worker state and events streamed over /events. It opens on a compact habitat of places that navigate_app opens by section (the app map lists them); the wider campus keeps the rotunda, with real active goals lit over the working bay and the Librarian pulling a book during real describe runs. Selecting an agent opens its desk; its Chat is the shared orchestrator conversation, and briefs and questions only open drafts",
        why_it_matters: "The user can watch your background activity in real time, press T for a guided camera tour, pick any agent from the roster to follow in third-person and open its live HUD, and drive the followed agent on foot with the arrow keys or WASD",
        state_source: crate::agents::self_knowledge::StateSource::Static,
        teaching: &[],
    };

/// Self-knowledge descriptor for the Execution trace surface — a live view over
/// this same event bus. Lets the agent point the user at the raw event stream to
/// inspect what the runtime is doing. Static: editorial, no live status claim.
/// Lives as the Activity page inside Settings (2026-08 Console consolidation) —
/// the agent opens it via `navigate_app("Trace")`, which deep-links to
/// History → Activity.
pub const TRACE_FEATURE: crate::agents::self_knowledge::FeatureDescriptor =
    crate::agents::self_knowledge::FeatureDescriptor {
        id: "trace",
        display_name: "Execution trace",
        category: crate::agents::self_knowledge::FeatureCategory::Surface,
        what_it_does: "A live, chronological readout of the runtime's most recent events straight off the running system's event streams — the Activity segment of the History tab, each entry a timestamp and event type as tool calls, worker activity, navigations, and lifecycle signals fire in real time. It reflects the whole running system and needs no session id",
        why_it_matters: "It is the low-level, in-the-moment 'what is the system doing right now' view for inspecting or debugging behavior as it happens — distinct from the Activity timeline, which is the curated, durable record of what your agents did; when the user wants to watch the raw event stream or see what just fired under the hood, bring them here",
        state_source: crate::agents::self_knowledge::StateSource::Static,
        teaching: &[],
    };

/// Buffer size for the broadcast channel and replay buffer (Section I risk mitigation).
const EVENT_BUFFER_SIZE: usize = 1000;

// ── Global singleton ────────────────────────────────────────────────────────

struct EventBusInner {
    tx: broadcast::Sender<PermagentEvent>,
    buffer: Mutex<VecDeque<PermagentEvent>>,
}

static EVENT_BUS: LazyLock<EventBusInner> = LazyLock::new(|| {
    let (tx, _) = broadcast::channel(EVENT_BUFFER_SIZE);
    EventBusInner {
        tx,
        buffer: Mutex::new(VecDeque::with_capacity(EVENT_BUFFER_SIZE)),
    }
});

// ── Public API ──────────────────────────────────────────────────────────────

/// Emit an event to all subscribers. Silently drops if no receivers.
pub fn emit(event: PermagentEvent) {
    // Buffer for replay
    if let Ok(mut buf) = EVENT_BUS.buffer.lock() {
        // Durable notification replay uses stable IDs. Replaying an already
        // buffered event must not create a second live interruption.
        if buf.iter().any(|existing| existing.id == event.id) {
            return;
        }
        buf.push_back(event.clone());
        while buf.len() > EVENT_BUFFER_SIZE {
            buf.pop_front();
        }
    }
    let _ = EVENT_BUS.tx.send(event);
}

/// Subscribe to the live event stream.
pub fn subscribe() -> broadcast::Receiver<PermagentEvent> {
    EVENT_BUS.tx.subscribe()
}

/// One-shot acknowledgement for an app navigation delivered over `/events`.
/// The acknowledgement means the frontend selected the requested route in its
/// store; it does not claim the browser painted or the user saw the view.
static APP_NAVIGATION_ACKS: LazyLock<Mutex<HashMap<String, oneshot::Sender<bool>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub struct AppNavigationAckWaiter {
    event_id: String,
    receiver: oneshot::Receiver<bool>,
}

impl AppNavigationAckWaiter {
    /// Wait a bounded interval for the matching UI route-selection response.
    /// Dropping/timing out removes the correlation entry so late or duplicate
    /// messages cannot acknowledge a later request.
    pub async fn wait(mut self, timeout: Duration) -> Option<bool> {
        let result = tokio::time::timeout(timeout, &mut self.receiver)
            .await
            .ok()
            .and_then(Result::ok);
        cancel_app_navigation_ack(&self.event_id);
        result
    }
}

impl Drop for AppNavigationAckWaiter {
    fn drop(&mut self) {
        cancel_app_navigation_ack(&self.event_id);
    }
}

pub fn register_app_navigation_ack(event_id: &str) -> Option<AppNavigationAckWaiter> {
    let (sender, receiver) = oneshot::channel();
    let mut pending = APP_NAVIGATION_ACKS.lock().ok()?;
    if pending.contains_key(event_id) {
        return None;
    }
    pending.insert(event_id.to_string(), sender);
    Some(AppNavigationAckWaiter {
        event_id: event_id.to_string(),
        receiver,
    })
}

/// Accept only the first acknowledgement for a currently pending event id.
/// Unknown, stale, duplicated or fabricated ids are ignored.
pub fn acknowledge_app_navigation(event_id: &str, accepted: bool) -> bool {
    let sender = APP_NAVIGATION_ACKS
        .lock()
        .ok()
        .and_then(|mut pending| pending.remove(event_id));
    sender.is_some_and(|sender| sender.send(accepted).is_ok())
}

fn cancel_app_navigation_ack(event_id: &str) {
    if let Ok(mut pending) = APP_NAVIGATION_ACKS.lock() {
        pending.remove(event_id);
    }
}

/// Is the Mac's own app open right now?
///
/// `emit` silently drops when nobody listens, which is correct for
/// fire-and-forget notifications but a LIE for the request/response bridges
/// that ride this bus (open a website, read the page, change the tab): with
/// the app closed (a phone-only session, the daemon being launchd-managed and
/// independent) those requests vanish and the agent waits for nothing.
/// Callers that need the app must ask this first and say so plainly.
pub fn mac_app_attached() -> bool {
    MAC_APP_SOCKETS.load(Ordering::Relaxed) > 0
}

/// A request that only a browser panel of the Mac's app can answer. Each kind
/// has a socket of its own, so each is asked about on its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrowserPanel {
    /// Snapshots and actions.
    Act,
    /// The text of the page.
    Content,
}

impl BrowserPanel {
    fn sockets(self) -> &'static AtomicUsize {
        match self {
            Self::Act => &ACT_PANEL_SOCKETS,
            Self::Content => &CONTENT_PANEL_SOCKETS,
        }
    }
}

/// How many browser panels of the Mac's app are there to answer `panel`
/// requests. The app can be open with none: the panel exists only while it is
/// on a workspace that was visited and is not hidden there.
pub fn browser_panels(panel: BrowserPanel) -> usize {
    panel.sockets().load(Ordering::Relaxed)
}

/// Sockets of the Mac's own app on `/events`, the panels' included.
///
/// NOT `tx.receiver_count()`: the daemon itself holds permanent subscribers
/// (the notification router, the state-sync loops). And not every websocket
/// client: a paired phone and `permagent activity tail` listen too, and
/// neither can show a page.
static MAC_APP_SOCKETS: AtomicUsize = AtomicUsize::new(0);
static ACT_PANEL_SOCKETS: AtomicUsize = AtomicUsize::new(0);
static CONTENT_PANEL_SOCKETS: AtomicUsize = AtomicUsize::new(0);

/// RAII guard for one socket that the `/events` route has established to be the
/// Mac's own app. The route holds it for the life of the connection, so a
/// dropped socket (closed, crashed, network-lost) is uncounted without the
/// handler having to remember an unregister on every exit path.
pub struct MacAppGuard {
    panel: Option<BrowserPanel>,
}

impl MacAppGuard {
    pub fn register(panel: Option<BrowserPanel>) -> Self {
        MAC_APP_SOCKETS.fetch_add(1, Ordering::Relaxed);
        if let Some(panel) = panel {
            panel.sockets().fetch_add(1, Ordering::Relaxed);
        }
        Self { panel }
    }
}

impl Drop for MacAppGuard {
    fn drop(&mut self) {
        if let Some(panel) = self.panel {
            panel.sockets().fetch_sub(1, Ordering::Relaxed);
        }
        MAC_APP_SOCKETS.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Get a snapshot of buffered events (up to last 1000).
pub fn buffered_events() -> Vec<PermagentEvent> {
    EVENT_BUS
        .buffer
        .lock()
        .map(|buf| buf.iter().cloned().collect())
        .unwrap_or_default()
}

/// Get buffered events after a given event ID. Returns None if the ID is not
/// found in the buffer (gap detected).
pub fn buffered_events_after(resume_from: &str) -> Option<Vec<PermagentEvent>> {
    let buf = EVENT_BUS.buffer.lock().ok()?;
    let pos = buf.iter().position(|e| e.id == resume_from);
    pos.map(|idx| buf.iter().skip(idx + 1).cloned().collect())
}

// ── Agent runtime-state registry (#348) ──────────────────────────────────────
//
// The authoritative, real-lifecycle source of an agent's coarse runtime state.
// Fed by the actual reply loop (`crate::agents::agent::Agent::reply_internal` via
// a Drop guard) — `working` is a live in-flight ref-count and `error` is a real
// failure latch, NOT the #288 interim-A derived-on-tick guess (which capped at
// `available`/`working` and could only SIMULATE error). Read by the World View
// signals: the `/api/henry/status` poll and the agent-state tick both consult
// this so the live `/events` push and the 2s poll agree on a real error instead
// of clobbering it.

/// An agent's coarse runtime state, as rendered by the World View HUD.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AgentRuntimeState {
    /// At least one reply turn is in flight (amber).
    Working,
    /// Idle, ready, no error (cyan steady-state).
    Available,
    /// The last reply turn ended in a real failure; latched until the next turn
    /// starts (red).
    Error,
}

impl AgentRuntimeState {
    /// HUD state string consumed directly by the frontend `agent_state_changed`
    /// handler and `mapHenryState`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Working => "working",
            Self::Available => "available",
            Self::Error => "error",
        }
    }
}

#[derive(Default)]
struct AgentRuntime {
    /// In-flight reply turns. Ref-counted so concurrent sessions compose.
    active: i64,
    /// Latched after a real failure; cleared when the next turn starts.
    errored: bool,
}

static AGENT_RUNTIME: LazyLock<Mutex<HashMap<String, AgentRuntime>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Real lifecycle hook: an agent has started a reply turn. Increments the
/// in-flight count and clears any prior error latch (new work = recovery).
pub fn record_agent_working(agent_id: &str) {
    if let Ok(mut m) = AGENT_RUNTIME.lock() {
        let e = m.entry(agent_id.to_string()).or_default();
        e.active += 1;
        e.errored = false;
    }
}

/// Real lifecycle hook: an agent finished a reply turn cleanly.
pub fn record_agent_done(agent_id: &str) {
    if let Ok(mut m) = AGENT_RUNTIME.lock() {
        if let Some(e) = m.get_mut(agent_id) {
            e.active = (e.active - 1).max(0);
        }
    }
}

/// Real lifecycle hook: an agent's reply turn ended in a real failure. Latches
/// `error` until the next turn starts.
pub fn record_agent_error(agent_id: &str) {
    if let Ok(mut m) = AGENT_RUNTIME.lock() {
        let e = m.entry(agent_id.to_string()).or_default();
        e.active = (e.active - 1).max(0);
        e.errored = true;
    }
}

/// Current runtime state, or `None` if the agent has never run a turn (callers
/// fall back to their own heuristic). An in-flight turn outranks a stale error
/// latch — work in progress means the agent is working, not failed.
pub fn agent_runtime_state(agent_id: &str) -> Option<AgentRuntimeState> {
    let m = AGENT_RUNTIME.lock().ok()?;
    let e = m.get(agent_id)?;
    Some(if e.active > 0 {
        AgentRuntimeState::Working
    } else if e.errored {
        AgentRuntimeState::Error
    } else {
        AgentRuntimeState::Available
    })
}

/// Whether the agent is currently latched in a real error state.
pub fn agent_errored(agent_id: &str) -> bool {
    matches!(
        agent_runtime_state(agent_id),
        Some(AgentRuntimeState::Error)
    )
}

// ── Event types ─────────────────────────────────────────────────────────────

/// The canonical event envelope (Section C.3).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PermagentEvent {
    pub id: String,
    #[serde(rename = "type")]
    pub event_type: PermagentEventType,
    pub timestamp: DateTime<Utc>,
    pub payload: Value,
    /// Server-side replay marker (#770 follow-up). `Some(true)` ONLY on frames
    /// a WebSocket handler re-delivers from its replay buffer on (re)connect;
    /// `None` everywhere else, which serializes to *no field at all* — live
    /// frames stay byte-identical to the pre-marker wire, and older clients
    /// simply ignore the extra key on replayed ones.
    ///
    /// Never set by emitters: replayedness is a property of one *delivery*,
    /// not of the event (the same buffered event replays to a reconnecting
    /// client while another client received it live), so [`emit`] traffic and
    /// the buffer always carry `None` and the `/events` route stamps its own
    /// clone per delivery via [`PermagentEvent::into_replayed`].
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub replayed: Option<bool>,
}

impl PermagentEvent {
    /// Create a new event with auto-generated UUIDv7 and current timestamp.
    pub fn new(event_type: PermagentEventType, payload: Value) -> Self {
        Self {
            id: Uuid::now_v7().to_string(),
            event_type,
            timestamp: Utc::now(),
            payload,
            replayed: None,
        }
    }

    /// Stamp this delivery as a buffer replay (see the `replayed` field doc).
    /// Consumes and returns the event so replay loops can mark their owned
    /// clone inline without touching the buffered original.
    pub fn into_replayed(mut self) -> Self {
        self.replayed = Some(true);
        self
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PermagentEventType {
    // Daemon lifecycle
    DaemonStarted,
    DaemonStopped,
    // Task lifecycle
    TaskCreated,
    TaskStarted,
    TaskCompleted,
    TaskFailed,
    // Memory
    MemoryAdded,
    MemoryRecalled,
    // Entity / knowledge graph
    EntityAdded,
    EntityUpdated,
    // Decision inbox
    DecisionCreated,
    /// A verdict was PROPOSED on a channel that cannot authenticate (voice).
    /// The decision is still open and still unanswered — this only tells the
    /// confirm surface there is something to offer in one tap (D29).
    DecisionStaged,
    /// A voice turn tried a side-effecting tool (shell, file write, goal
    /// advance/dispatch, board change, decision creation, ...). It did NOT run.
    /// Payload is a `VoiceConfirmRequest`; the UI renders a Confirm / Dismiss
    /// card and answers through the voice confirm route.
    VoiceConfirmRequested,
    /// A pending voice confirm was approved, denied or lapsed.
    VoiceConfirmResolved,
    /// The suite-wide CURRENT chat session changed (the owner 2026-10-14: a new
    /// or selected chat applies to every chat surface: desktop dock, Orb,
    /// World voice, phone, watch). Payload: `{session_id, name, origin_client}`.
    CurrentChatSessionChanged,
    /// An external event appended to a conversation. Only its opaque session ID is broadcast.
    SessionMessageAppended,
    DecisionResolved,
    /// Option A: the independent review an owner's Approve started changed
    /// state. The decision is still open unless the state is `approved`.
    /// Payload: `{decision_id, goal_id, job_id, state}`; clients refetch
    /// `GET /api/decisions/{id}/review` for the full job view.
    DecisionReviewChanged,
    // Agent runtime state
    AgentStateChanged,
    /// Distinguishes malformed model output from tool execution failure because
    /// those failure classes require different fixes.
    ToolArgumentsInvalid,
    // Skills
    SkillProposed,
    SkillSaved,
    SkillTriggered,
    SkillRetired,
    // Session / Chat
    MessageReceived,
    StreamChunk,
    // Integration
    IntegrationConnected,
    IntegrationError,
    // Activity awareness layer (Phase 1)
    Activity,
    // Librarian
    LibrarianDescribeStarted,
    LibrarianDescribeToken,
    LibrarianDescribeRetry,
    LibrarianDescribeCompleted,
    // Browser content extraction
    BrowserContentRequested,
    /// The agent asked the in-app browser to open a URL (#567). The frontend
    /// bridge listens and routes it to the Build tab's browser.
    BrowserNavigateRequested,
    /// The agent asked for a snapshot of the open page's interactive elements
    /// (#649). The frontend bridge injects the grounding script and POSTs the
    /// stamped a11y refs back.
    BrowserSnapshotRequested,
    /// The agent asked to act on a ref — click / type / select (#649). Payload
    /// carries the ref, action and value; the frontend performs it and POSTs a
    /// fresh snapshot back.
    BrowserActRequested,
    // App navigation (chat agent → frontend)
    AppNavigate,
    // App action — act WITHIN a surface, not just navigate to it (chat agent →
    // frontend): toggle a Build pane, open/close/detach the chat dock, etc.
    AppAction,
    // App open-item — the last mile past a tab: open a SPECIFIC item by id (chat
    // agent → frontend): a goal's detail modal, a project's Grow planner, etc.
    AppOpenItem,
    // App clipboard — paste-ready text the user asked to copy (chat agent →
    // frontend). Voice turns intercept this and send it on `/voice` instead so
    // the copy lands on the device that is listening, not the daemon host.
    AppClipboard,
    // Project terminal launch (chat agent → frontend Build tab)
    ProjectLaunch,
    // Terminal supervision (S2, #428): a supervised Claude Code session hit a
    // permission gate (`control_request`/`can_use_tool`) — detected by the
    // deterministic stream-json parser, zero LLM. S3's inbox bridge consumes
    // this.
    TerminalGateDetected,
    // Terminal supervision (S2, #428): a previously detected gate is no longer
    // pending — an answer was observed in the session's stream (`answered`) or
    // the session reached a terminal state (`session_ended`).
    TerminalGateCleared,
    // Goal lifecycle (create / transition / park / requeue / failure / delete)
    GoalStateChanged,
    /// One goal worker sent another an agent-to-agent message (Prime A2A).
    /// The payload carries WHO and HOW MUCH — from/to goal ids, the body's
    /// SHA-256 and its length — and deliberately not the body: an audit trail
    /// for instructions passing between agents has to prove the message
    /// existed without republishing what it said.
    #[serde(rename = "a2a_message")]
    A2aMessage,
    // Echo/Watcher — the agent proactively resurfaces something worth your
    // attention (a dormant Brain thread today; project news/analytics later).
    ProactiveNudge,
    // Notification routing (#66). These are delivery instructions emitted by
    // the daemon router, never raw workflow facts. Clients should notify only
    // from these events, which keeps per-user policy out of every producer.
    NotificationRouted,
    NotificationDigestReady,
    // ── Multi-client liveness (#629): emitted on REAL writes only, so a second
    // open client refreshes the affected surface instead of going stale. ──
    /// A workspace's persisted layout changed (PUT /api/workspaces/{id}/layout).
    WorkspaceChanged,
    /// A project or one of its owned collections (tags / people-assoc /
    /// memories-assoc / documents / notes) changed. Payload's `change` names
    /// the collection so clients can refresh narrowly.
    ProjectChanged,
    /// Two directory people were merged into one. Payload carries the
    /// survivor, the duplicate that is now gone, and the merge id (the undo
    /// handle). Clients drop the duplicate from any open view rather than
    /// waiting for a refetch to 404.
    PersonMerged,
    /// A person's project association changed (associate / disassociate).
    PersonChanged,
    /// The agent's primary persona was edited (PUT /api/agent/identity).
    IdentityChanged,
    /// The chat-session list changed (created / deleted / renamed / forked).
    SessionChanged,
    /// A scheduled job changed (created / updated / deleted / paused /
    /// unpaused / run started / run finished). The Automate tab subscribes
    /// to this instead of polling `/schedule/list` on a tight interval —
    /// added for the 2026-08-25 "schedule polling storm" health-review fix.
    ScheduleChanged,
    SessionSpendChanged,
    /// One or more configuration keys were written or removed. Emitted from
    /// the shared `Config` writer itself (`config::base`), NOT from the HTTP
    /// handlers, so an agent-originated write announces itself exactly like a
    /// human one — that is the whole point of the frame.
    ///
    /// Payload carries KEY NAMES ONLY, never values. `secret: true` marks a
    /// keychain/secret-store write: the name is still announced (Settings has
    /// to know the row changed) but nothing about the value is, not even its
    /// length.
    ConfigChanged,
    /// The finance ledger changed (watchlist / note / position / transactions).
    /// Emitted from `finance_ledger`, the single writer both the Finance HTTP
    /// routes and the agent's `platform__finance` tools go through.
    FinanceChanged,
    /// A file landed in the Downloads inbox (`POST /api/inbox`, the in-app
    /// browser's download bridge). Distinct from `ProjectChanged`'s
    /// `"documents"` change, which fires when a file is later *routed*
    /// somewhere — this fires on arrival, before the user has chosen a
    /// destination, so the Downloads pane can toast even for a file nobody
    /// has routed yet.
    InboxFileReceived,
    /// The agent proposed a Home dashboard layout (a template or a composed
    /// set of cards) via `preview_dashboard_layout` (dagK home-templates
    /// lane). NEVER a persisted change — the daemon does not touch
    /// `dashboard.json` for this event, only `apply_dashboard_layout` does.
    /// The frontend catches this and shows the current-vs-proposed overlay
    /// (Apply / Keep current / Try another); P9 (predictable adaptive UIs)
    /// is why this is a proposal event and not a silent write.
    DashboardLayoutPreview,
}

// ── Convenience constructors ────────────────────────────────────────────────

pub fn daemon_started(version: &str, config_path: &str, spectral_path: &str) -> PermagentEvent {
    PermagentEvent::new(
        PermagentEventType::DaemonStarted,
        serde_json::json!({
            "version": version,
            "config_path": config_path,
            "spectral_path": spectral_path,
        }),
    )
}

pub fn daemon_stopped(reason: &str) -> PermagentEvent {
    PermagentEvent::new(
        PermagentEventType::DaemonStopped,
        serde_json::json!({ "reason": reason }),
    )
}

/// One agent-to-agent message, delivered. `body_sha256` and `body_len`
/// fingerprint the body; the body itself is NOT carried. `actor` is the worker
/// the sending goal is assigned to, or "system".
pub fn a2a_message(
    from_goal: &str,
    to_goal: &str,
    body_sha256: &str,
    body_len: usize,
    steered: bool,
    actor: &str,
) -> PermagentEvent {
    PermagentEvent::new(
        PermagentEventType::A2aMessage,
        serde_json::json!({
            "from_goal": from_goal,
            "to_goal": to_goal,
            "body_sha256": body_sha256,
            "body_len": body_len,
            "steered": steered,
            "actor": actor,
        }),
    )
}

pub fn task_created(task_id: &str, description: &str, tool: Option<&str>) -> PermagentEvent {
    PermagentEvent::new(
        PermagentEventType::TaskCreated,
        serde_json::json!({
            "task_id": task_id,
            "description": description,
            "tool": tool,
        }),
    )
}

pub fn task_started(task_id: &str, session_id: &str) -> PermagentEvent {
    PermagentEvent::new(
        PermagentEventType::TaskStarted,
        serde_json::json!({
            "task_id": task_id,
            "session_id": session_id,
        }),
    )
}

pub fn task_completed(task_id: &str, output: &Value, duration_ms: u64) -> PermagentEvent {
    PermagentEvent::new(
        PermagentEventType::TaskCompleted,
        serde_json::json!({
            "task_id": task_id,
            "output": output,
            "duration_ms": duration_ms,
        }),
    )
}

pub fn task_failed(task_id: &str, error: &str) -> PermagentEvent {
    PermagentEvent::new(
        PermagentEventType::TaskFailed,
        serde_json::json!({
            "task_id": task_id,
            "error": error,
        }),
    )
}

pub fn memory_added(
    memory_id: &str,
    key: &str,
    category: &str,
    wing: Option<&str>,
) -> PermagentEvent {
    PermagentEvent::new(
        PermagentEventType::MemoryAdded,
        serde_json::json!({
            "memory_id": memory_id,
            "key": key,
            "category": category,
            "wing": wing,
        }),
    )
}

/// Emitted when an agent actively recalls memories via Brain search.
/// Payload discipline: query/counts/source only — never the recalled content.
pub fn memory_recalled(query: &str, hit_count: usize, source: &str) -> PermagentEvent {
    PermagentEvent::new(
        PermagentEventType::MemoryRecalled,
        serde_json::json!({
            "query": query,
            "hit_count": hit_count,
            "source": source,
        }),
    )
}

/// Emitted when a memory annotation surfaces an entity reference for the first
/// time (a new node on the knowledge graph). Payload: id/type only, no content.
pub fn entity_added(entity_id: &str, entity_type: &str) -> PermagentEvent {
    PermagentEvent::new(
        PermagentEventType::EntityAdded,
        serde_json::json!({
            "entity_id": entity_id,
            "entity_type": entity_type,
        }),
    )
}

/// Emitted when an already-known entity is referenced again by a new annotation.
pub fn entity_updated(entity_id: &str, entity_type: &str) -> PermagentEvent {
    PermagentEvent::new(
        PermagentEventType::EntityUpdated,
        serde_json::json!({
            "entity_id": entity_id,
            "entity_type": entity_type,
        }),
    )
}

/// Emitted when a decision lands in the inbox. Payload: id/kind/tier only —
/// never the headline/detail (those are user-facing content).
pub fn decision_created(decision_id: &str, kind: &str, tier: i64) -> PermagentEvent {
    PermagentEvent::new(
        PermagentEventType::DecisionCreated,
        serde_json::json!({
            "decision_id": decision_id,
            "kind": kind,
            "tier": tier,
        }),
    )
}

/// Emitted whenever a goal card's lifecycle changes: creation, a checked
/// transition, park, requeue, a failure-latch, or deletion. Consumers refetch
/// the active-goal set, so the payload is informational. `from` is `None` on
/// creation; `to` is `"deleted"` on removal.
pub fn goal_state_changed(
    goal_id: &str,
    project_id: Option<&str>,
    from: Option<&str>,
    to: &str,
    actor: &str,
) -> PermagentEvent {
    // Lane V1: `verification_integrity.review_reached` is no longer counted
    // here. Entering the Review column is not a review (sympy-14711 reported
    // `review_reached=1` with no reviewer); it is counted where a reviewer
    // actually answers (`orchestrator::review_goal_diff_with_cross_family_reviewer`).
    PermagentEvent::new(
        PermagentEventType::GoalStateChanged,
        serde_json::json!({
            "goal_id": goal_id,
            "project_id": project_id,
            "from": from,
            "to": to,
            "actor": actor,
        }),
    )
}

/// Emitted when a spoken (or otherwise unauthenticated) verdict is staged
/// against a still-open decision. Payload: ids/classifications only — never the
/// headline. This is NOT a resolution: consumers should refresh the inbox so
/// the staged row can offer its one-tap commit, nothing more.
pub fn decision_staged(
    decision_id: &str,
    kind: &str,
    answer: &str,
    staged_via: &str,
    tier: i64,
) -> PermagentEvent {
    PermagentEvent::new(
        PermagentEventType::DecisionStaged,
        serde_json::json!({
            "decision_id": decision_id,
            "kind": kind,
            "answer": answer,
            "staged_via": staged_via,
            "tier": tier,
        }),
    )
}

/// Emitted when a voice turn is stopped at a side-effecting tool and needs an
/// on-screen confirm. See [`voice_origin::VoiceConfirmRequest`] for the payload.
pub fn voice_confirm_requested(req: &voice_origin::VoiceConfirmRequest) -> PermagentEvent {
    PermagentEvent::new(
        PermagentEventType::VoiceConfirmRequested,
        serde_json::to_value(req).unwrap_or(Value::Null),
    )
}

/// The current chat session moved. `origin_client` names the surface that
/// asked (so it can skip re-switching itself); other surfaces follow.
pub fn current_chat_session_changed(
    session_id: &str,
    name: &str,
    origin_client: &str,
) -> PermagentEvent {
    PermagentEvent::new(
        PermagentEventType::CurrentChatSessionChanged,
        serde_json::json!({
            "session_id": session_id,
            "name": name,
            "origin_client": origin_client,
        }),
    )
}

/// Emitted when a pending voice confirm is resolved (`outcome`: approved,
/// denied, expired).
pub fn voice_confirm_resolved(session_id: &str, confirm_id: &str, outcome: &str) -> PermagentEvent {
    PermagentEvent::new(
        PermagentEventType::VoiceConfirmResolved,
        serde_json::json!({
            "session_id": session_id,
            "confirm_id": confirm_id,
            "outcome": outcome,
        }),
    )
}

/// Option A: an owner-started independent review changed state
/// (`pending|running|approved|not_approved|uncertain|failed|cancelled|interrupted`).
/// Payload: ids and the state only.
pub fn decision_review_changed(
    decision_id: &str,
    goal_id: &str,
    job_id: &str,
    state: &str,
) -> PermagentEvent {
    PermagentEvent::new(
        PermagentEventType::DecisionReviewChanged,
        serde_json::json!({
            "decision_id": decision_id,
            "goal_id": goal_id,
            "job_id": job_id,
            "state": state,
        }),
    )
}

/// Emitted when a decision is answered. Payload: ids/classifications only.
pub fn decision_resolved(
    decision_id: &str,
    kind: &str,
    answer: &str,
    acted_by: &str,
    tier: i64,
) -> PermagentEvent {
    PermagentEvent::new(
        PermagentEventType::DecisionResolved,
        serde_json::json!({
            "decision_id": decision_id,
            "kind": kind,
            "answer": answer,
            "acted_by": acted_by,
            "tier": tier,
        }),
    )
}

/// Emitted when an agent's coarse runtime state transitions (idle/working/
/// available/error). `state` is a HUD state string the World View renders
/// directly. As of #348 the emitter sources `state` from the real lifecycle
/// registry ([`agent_runtime_state`]) rather than the #288 interim-A derive.
pub fn agent_state_changed(agent_id: &str, name: &str, state: &str) -> PermagentEvent {
    PermagentEvent::new(
        PermagentEventType::AgentStateChanged,
        serde_json::json!({
            "agent_id": agent_id,
            "name": name,
            "state": state,
        }),
    )
}

pub fn skill_proposed(
    description: &str,
    tool_used: &str,
    argument_shape_hash: &str,
    occurrence_count: i64,
    source_task_ids: &[String],
) -> PermagentEvent {
    PermagentEvent::new(
        PermagentEventType::SkillProposed,
        serde_json::json!({
            "description": description,
            "tool_used": tool_used,
            "argument_shape_hash": argument_shape_hash,
            "occurrence_count": occurrence_count,
            "source_task_ids": source_task_ids,
        }),
    )
}

pub fn skill_saved(skill_id: &str, name: &str, trigger_type: &str) -> PermagentEvent {
    PermagentEvent::new(
        PermagentEventType::SkillSaved,
        serde_json::json!({
            "skill_id": skill_id,
            "name": name,
            "trigger_type": trigger_type,
        }),
    )
}

pub fn skill_triggered(skill_id: &str, execution_id: &str, trigger_type: &str) -> PermagentEvent {
    PermagentEvent::new(
        PermagentEventType::SkillTriggered,
        serde_json::json!({
            "skill_id": skill_id,
            "execution_id": execution_id,
            "trigger_type": trigger_type,
        }),
    )
}

/// A saved skill was auto-archived by the retirement sweep for never firing
/// within the grace window.
pub fn skill_retired(skill_id: &str, name: &str) -> PermagentEvent {
    PermagentEvent::new(
        PermagentEventType::SkillRetired,
        serde_json::json!({
            "skill_id": skill_id,
            "name": name,
        }),
    )
}

pub fn message_received(session_id: &str, role: &str, content_preview: &str) -> PermagentEvent {
    PermagentEvent::new(
        PermagentEventType::MessageReceived,
        serde_json::json!({
            "session_id": session_id,
            "role": role,
            "content_preview": content_preview,
        }),
    )
}

pub fn stream_chunk(session_id: &str, content: &str, done: bool) -> PermagentEvent {
    PermagentEvent::new(
        PermagentEventType::StreamChunk,
        serde_json::json!({
            "session_id": session_id,
            "content": content,
            "done": done,
        }),
    )
}

pub fn integration_connected(provider: &str, scopes: &[String]) -> PermagentEvent {
    PermagentEvent::new(
        PermagentEventType::IntegrationConnected,
        serde_json::json!({
            "provider": provider,
            "scopes": scopes,
        }),
    )
}

pub fn integration_error(provider: &str, error: &str) -> PermagentEvent {
    PermagentEvent::new(
        PermagentEventType::IntegrationError,
        serde_json::json!({
            "provider": provider,
            "error": error,
        }),
    )
}

pub fn librarian_describe_started(memory_key: &str, started_at: &str) -> PermagentEvent {
    PermagentEvent::new(
        PermagentEventType::LibrarianDescribeStarted,
        serde_json::json!({ "memory_key": memory_key, "started_at": started_at }),
    )
}

pub fn librarian_describe_token(memory_key: &str, token: &str) -> PermagentEvent {
    PermagentEvent::new(
        PermagentEventType::LibrarianDescribeToken,
        serde_json::json!({ "memory_key": memory_key, "token": token }),
    )
}

pub fn librarian_describe_retry(memory_key: &str, attempt: u32) -> PermagentEvent {
    PermagentEvent::new(
        PermagentEventType::LibrarianDescribeRetry,
        serde_json::json!({ "memory_key": memory_key, "attempt": attempt }),
    )
}

pub fn librarian_describe_completed(
    memory_key: &str,
    description: &str,
    duration_ms: u64,
    quality: crate::agents::platform_extensions::librarian::DescriptionQuality,
) -> PermagentEvent {
    PermagentEvent::new(
        PermagentEventType::LibrarianDescribeCompleted,
        serde_json::json!({
            "memory_key": memory_key,
            "description": description,
            "duration_ms": duration_ms,
            "quality": quality,
        }),
    )
}

pub fn app_navigate(
    tab: &str,
    tool_type: &str,
    panel_type: &str,
    section: Option<&str>,
    state: Option<&serde_json::Value>,
    reason: &str,
) -> PermagentEvent {
    PermagentEvent::new(
        PermagentEventType::AppNavigate,
        serde_json::json!({
            "tab": tab,
            "tool_type": tool_type,
            "panel_type": panel_type,
            "section": section,
            "state": state,
            "reason": reason,
        }),
    )
}

/// Emitted when the chat agent wants to ACT within a surface rather than just
/// navigate to it — toggle a Build pane, open/close/detach the chat dock, etc.
/// Sibling to [`app_navigate`]: the daemon never touches the DOM; the frontend
/// dispatcher catches this and calls the matching store action. `surface` +
/// `action` are validated against the app_conductor action catalog before this
/// is emitted, so the frontend can trust the pair.
pub fn app_action(
    surface: &str,
    action: &str,
    params: Option<&serde_json::Value>,
    reason: &str,
) -> PermagentEvent {
    PermagentEvent::new(
        PermagentEventType::AppAction,
        serde_json::json!({
            "surface": surface,
            "action": action,
            "params": params,
            "reason": reason,
        }),
    )
}

/// Emitted when the chat agent wants the user's local clipboard to hold
/// paste-ready text (a post, a speech, a blurb they asked to copy). The
/// daemon never writes the pasteboard itself — that would copy on the hub
/// Mac, not an iPhone talking over `/voice`. Voice turns intercept this
/// (see [`clipboard_intercept`]) and flush the body down `/voice` as soon
/// as the tool returns, so the listening device can copy while it is still
/// in the foreground. Text chat emits here so the Command Center copies in
/// the focused window.
pub fn app_clipboard(text: &str, reason: &str) -> PermagentEvent {
    PermagentEvent::new(
        PermagentEventType::AppClipboard,
        serde_json::json!({
            "text": text,
            "reason": reason,
        }),
    )
}

/// Emitted when the chat agent wants to open a SPECIFIC item — the last mile
/// past a tab. Sibling to [`app_action`]: the daemon never touches the DOM; the
/// frontend dispatcher catches this and calls the matching store seam that
/// already backs the human button (goal → `openGoalDetail`, grow →
/// `growProject`). `kind` is validated against the app_conductor item catalog
/// before this is emitted, so the frontend can trust it. `card_id` is only set
/// for kinds that need a second id (a goal's card); `project_id` is required for
/// every kind.
pub fn app_open_item(
    kind: &str,
    project_id: &str,
    card_id: Option<&str>,
    reason: &str,
) -> PermagentEvent {
    PermagentEvent::new(
        PermagentEventType::AppOpenItem,
        serde_json::json!({
            "kind": kind,
            "project_id": project_id,
            "card_id": card_id,
            "reason": reason,
        }),
    )
}

/// Emitted when the agent's `preview_dashboard_layout` tool proposes a Home
/// layout (dagK home-templates lane). `layout` is the full
/// `{ cards: [...] }` shape the frontend already knows how to render
/// (`DashboardLayoutData`); `template_id` is `None` for an ad-hoc composed
/// layout. The daemon never persists on this call — only
/// `apply_dashboard_layout` (a separate, explicit tool) writes
/// `dashboard.json` — so the frontend's overlay is always inspectable before
/// anything changes (P9, `HOME_TEMPLATES_RESEARCH.md`).
pub fn dashboard_layout_preview(
    template_id: Option<&str>,
    layout: &serde_json::Value,
    reason: &str,
) -> PermagentEvent {
    PermagentEvent::new(
        PermagentEventType::DashboardLayoutPreview,
        serde_json::json!({
            "template_id": template_id,
            "layout": layout,
            "reason": reason,
        }),
    )
}

/// Emitted when the chat agent asks the frontend to open a project-aware
/// terminal in the Build tab. Mirrors [`app_navigate`]: the agent does not
/// spawn the PTY directly — the command-center catches this and calls the
/// existing `createProjectTab` launch path (BuildView → terminal.rs).
///
/// `supervised_session_id` (S1, #427) tags a SUPERVISED stream-json Claude
/// Code launch with its loop session id (`sup-<uuid>`). The frontend ignores
/// it today; S2's session registry (#428) uses it to correlate the loop
/// session with the PTY the tab spawns. `None` for plain launches.
pub fn project_launch(
    root_path: &str,
    label: &str,
    command: Option<&str>,
    project_slug: &str,
    reason: &str,
    supervised_session_id: Option<&str>,
) -> PermagentEvent {
    PermagentEvent::new(
        PermagentEventType::ProjectLaunch,
        serde_json::json!({
            "root_path": root_path,
            "label": label,
            "command": command,
            "project_slug": project_slug,
            "reason": reason,
            "supervised_session_id": supervised_session_id,
        }),
    )
}

/// S2 (#428): a supervised Claude Code session hit a permission gate — a
/// `control_request`/`can_use_tool` NDJSON line arrived on its PTY stream and
/// the deterministic parser classified it. Everything S3 needs to raise a
/// `session_gate` decision rides in the payload: the addressing pair
/// (`supervised_session_id` + `pty_session_id`, the S5 relay address), the
/// project/goal association, and the gate itself (`request_id`, `tool_name`,
/// `input`, `tool_use_id` — echoed back verbatim in an `allow` answer).
pub fn terminal_gate_detected(
    supervised_session_id: &str,
    pty_session_id: Option<&str>,
    project_slug: &str,
    kind: crate::agents::platform_extensions::terminal_supervision::SupervisedSessionKind,
    root_path: &str,
    gate: &crate::agents::platform_extensions::terminal_supervision::PendingGate,
) -> PermagentEvent {
    PermagentEvent::new(
        PermagentEventType::TerminalGateDetected,
        serde_json::json!({
            "supervised_session_id": supervised_session_id,
            "pty_session_id": pty_session_id,
            "project_slug": project_slug,
            "session_kind": kind,
            "root_path": root_path,
            "request_id": gate.request_id,
            "tool_name": gate.tool_name,
            "input": gate.input,
            "tool_use_id": gate.tool_use_id,
            "detected_at": gate.detected_at.to_rfc3339(),
        }),
    )
}

/// S2 (#428): a detected gate stopped being pending. `reason` is `"answered"`
/// (a `control_response` for its `request_id` was observed in the session's
/// stream — hand-typed today, S5-relayed later) or `"session_ended"` (the
/// session reached a terminal state with the gate still open).
pub fn terminal_gate_cleared(
    supervised_session_id: &str,
    request_id: &str,
    reason: &str,
) -> PermagentEvent {
    PermagentEvent::new(
        PermagentEventType::TerminalGateCleared,
        serde_json::json!({
            "supervised_session_id": supervised_session_id,
            "request_id": request_id,
            "reason": reason,
        }),
    )
}

/// Echo/Watcher (#672): the agent proactively surfaces something worth
/// interrupting for — a dormant Brain thread, project news, or (with the
/// Financier) an overbought sell signal on an open holding. News/dormant
/// nudges are gentle and rare; `sell_signal` is daily-per-symbol and does
/// not consume that taste budget. `kind` names the signal source so the UI
/// can style/route it.
pub fn proactive_nudge(
    kind: &str,
    subject: &str,
    message: &str,
    count: i64,
    last_ts: &str,
    url: Option<&str>,
    project: Option<(&str, &str)>,
) -> PermagentEvent {
    PermagentEvent::new(
        PermagentEventType::ProactiveNudge,
        serde_json::json!({
            "kind": kind,
            "subject": subject,
            "message": message,
            "count": count,
            "last_ts": last_ts,
            // The active project this nudge is grounded in, when there is one
            // (project-news grounding, audit 2026-08-11) — lets a client
            // deep-link to the project rather than a generic tab.
            "project_id": project.map(|(id, _)| id),
            "project_name": project.map(|(_, name)| name),
            // The thing the nudge is ABOUT. A news nudge that cannot be opened
            // is a strictly worse version of not being told: it spends the
            // user's attention and gives them nowhere to put it. The client has
            // read this key since the feature shipped (`notifications.ts`
            // `p.url ?? p.link ?? p.source_url` → `openInBrowser`); the server
            // just never sent it, so every article nudge was a dead end.
            "url": url,
        }),
    )
}

/// A workflow event passed the user's notification policy for an immediate
/// channel. `source_event_id` makes delivery idempotent for clients.
pub fn notification_routed(
    source_event_id: &str,
    user_id: &str,
    severity: &str,
    channel: &str,
    source_type: &str,
    source_payload: &Value,
) -> PermagentEvent {
    PermagentEvent::new(
        PermagentEventType::NotificationRouted,
        serde_json::json!({
            "source_event_id": source_event_id,
            "user_id": user_id,
            "severity": severity,
            "channel": channel,
            "source_type": source_type,
            "source_payload": source_payload,
        }),
    )
}

/// Batch boundary emitted after the day's individually routed digest entries.
/// `count` lets clients present one grouped affordance instead of N toasts.
pub fn notification_digest_ready(user_id: &str, count: i64) -> PermagentEvent {
    PermagentEvent::new(
        PermagentEventType::NotificationDigestReady,
        serde_json::json!({ "user_id": user_id, "count": count }),
    )
}

// ── Multi-client liveness constructors (#629) ───────────────────────────────
// Discipline: call these ONLY after the write succeeded — events fire on real
// mutations, never on attempts. Payloads carry ids + a `change` discriminator,
// never row bodies (payload discipline: clients refetch, the bus doesn't carry
// state).

/// A workspace's persisted layout changed. `change` is `"layout"` today.
pub fn workspace_changed(workspace_id: &str, change: &str) -> PermagentEvent {
    PermagentEvent::new(
        PermagentEventType::WorkspaceChanged,
        serde_json::json!({
            "workspace_id": workspace_id,
            "change": change,
        }),
    )
}

/// A project (or an owned collection of it) changed. `change` ∈
/// `created|updated|deleted|touched|tags|memories|documents|notes|growth_actions`.
pub fn project_changed(project_id: &str, change: &str) -> PermagentEvent {
    PermagentEvent::new(
        PermagentEventType::ProjectChanged,
        serde_json::json!({
            "project_id": project_id,
            "change": change,
        }),
    )
}

/// A file landed in the Downloads inbox. `size_bytes` and `source_host` are
/// best-effort context for the toast (source_host is the download's origin
/// hostname when known, e.g. "example.com" from `original_url`); `status` is
/// the row's initial lifecycle state (`received`) so a client never has to
/// guess it. No disk path, no content — the row is the durable record.
pub fn inbox_file_received(
    filename: &str,
    size_bytes: Option<i64>,
    source_host: Option<&str>,
    status: &str,
) -> PermagentEvent {
    PermagentEvent::new(
        PermagentEventType::InboxFileReceived,
        serde_json::json!({
            "filename": filename,
            "size_bytes": size_bytes,
            "source_host": source_host,
            "status": status,
        }),
    )
}

/// A person changed. `change` ∈
/// `associated|disassociated|created|updated|meeting|merged|deleted`.
pub fn person_changed(project_id: &str, entity_uuid: &str, change: &str) -> PermagentEvent {
    PermagentEvent::new(
        PermagentEventType::PersonChanged,
        serde_json::json!({
            "project_id": project_id,
            "entity_uuid": entity_uuid,
            "change": change,
        }),
    )
}

/// Two people were merged. `survivor_uuid` is the id that lives on;
/// `duplicate_uuid` no longer resolves. `merge_id` is the undo handle
/// (`POST /api/people/merges/{merge_id}/undo`).
pub fn person_merged(survivor_uuid: &str, duplicate_uuid: &str, merge_id: &str) -> PermagentEvent {
    PermagentEvent::new(
        PermagentEventType::PersonMerged,
        serde_json::json!({
            "survivor_uuid": survivor_uuid,
            "duplicate_uuid": duplicate_uuid,
            "merge_id": merge_id,
        }),
    )
}

/// The primary persona was edited — clients re-read `/api/agent/identity`.
pub fn identity_changed(display_name: &str) -> PermagentEvent {
    PermagentEvent::new(
        PermagentEventType::IdentityChanged,
        serde_json::json!({
            "display_name": display_name,
        }),
    )
}

/// The chat-session list changed. `change` ∈ `created|deleted|renamed|forked`.
pub fn session_changed(session_id: &str, change: &str) -> PermagentEvent {
    PermagentEvent::new(
        PermagentEventType::SessionChanged,
        serde_json::json!({
            "session_id": session_id,
            "change": change,
        }),
    )
}

/// A session's running spend moved. Payload carries the figures themselves
/// rather than ids alone — the one documented exception to this bus's "clients
/// refetch, the bus doesn't carry state" rule, and it is deliberate.
///
/// The rule exists so a frame cannot go stale between emit and read. These
/// numbers cannot: they are a monotonic rollup already committed to
/// `cost_ledger`, and the emitter has just read them from it. Refetching
/// instead would mean the Build meter issues an HTTP round trip per turn for a
/// number the frame was holding, on the surface whose entire complaint was that
/// it does not move while the user works.
///
/// `session_id` is the CLI harness's OWN session — the one that owns the ledger
/// rows — not the browser's chat session. Those have always been different ids,
/// which is why a meter wired to the chat session read $0.00 for a whole day of
/// coding.
///
/// `final_turn` marks the announcement made as the session closes, so the meter
/// can keep showing a finished session's total instead of decaying to nothing.
pub fn session_spend_changed(spend: SessionSpend<'_>) -> PermagentEvent {
    let mut payload = serde_json::json!({
        "session_id": spend.session_id,
        "turn_usd": spend.turn_usd,
        "session_usd": spend.session_usd,
        "today_usd": spend.today_usd,
        "total_tokens": spend.total_tokens,
        "provider": spend.provider,
        "model": spend.model,
        "working_dir": spend.working_dir,
        "estimated": spend.estimated,
        "final_turn": spend.final_turn,
    });
    // Keep the legacy wire shape byte-compatible for emitters that do not
    // have a projection yet. The daemon spend seam always supplies this
    // canonical payload; older producers should not gain a surprising null
    // field merely because the event contract grew an optional extension.
    if let Some(budget) = spend.budget {
        payload["budget"] = budget.clone();
    }
    PermagentEvent::new(PermagentEventType::SessionSpendChanged, payload)
}

/// The figures one [`session_spend_changed`] announcement carries.
#[derive(Debug, Clone, Copy, Default)]
pub struct SessionSpend<'a> {
    pub session_id: &'a str,
    /// The most recent turn's cost, USD.
    pub turn_usd: f64,
    /// The session's running total, USD — `SUM(cost_ledger.cost_usd)`.
    pub session_usd: f64,
    /// Every session's spend since UTC midnight, USD.
    pub today_usd: f64,
    pub total_tokens: i64,
    pub provider: Option<&'a str>,
    pub model: Option<&'a str>,
    pub working_dir: Option<&'a str>,
    /// The last call's cost was a fail-closed estimate, not a published rate.
    ///
    /// The meter must say so. `worst_case_pricing` charges the most expensive
    /// rate in the whole registry when a model has no row, which is the right
    /// way to fail — the spend cap fires early — and the wrong thing to render
    /// as a bare dollar amount, because the user would read a safety margin as
    /// a bill.
    pub estimated: bool,
    pub final_turn: bool,
    /// Serialized `budget-projection.v1`; optional for callers that emit a
    /// legacy-compatible event without a projection.
    pub budget: Option<&'a Value>,
}

/// A scheduled job changed. `change` ∈
/// `created|updated|deleted|paused|unpaused|run_started|run_finished`.
pub fn schedule_changed(schedule_id: &str, change: &str) -> PermagentEvent {
    PermagentEvent::new(
        PermagentEventType::ScheduleChanged,
        serde_json::json!({
            "schedule_id": schedule_id,
            "change": change,
        }),
    )
}

/// One or more configuration keys were written or removed. `change` ∈
/// `set|deleted`. `secret` marks a write to the secret store.
///
/// **Payload discipline is a security boundary here, not a style rule.** The
/// frame carries key NAMES only. A `config_changed` for `OPENAI_API_KEY` says
/// that key changed and nothing else — not the value, not a prefix, not a
/// length. Anyone tempted to add the value for a client's convenience should
/// note that this bus is replayed to every connected client from a 1000-frame
/// buffer, so a value put here outlives the request that set it.
pub fn config_changed<S: AsRef<str>>(keys: &[S], change: &str, secret: bool) -> PermagentEvent {
    let names: Vec<&str> = keys.iter().map(|k| k.as_ref()).collect();
    PermagentEvent::new(
        PermagentEventType::ConfigChanged,
        serde_json::json!({
            "keys": names,
            "change": change,
            "secret": secret,
        }),
    )
}

/// The finance ledger changed. `kind` ∈ `watchlist|note|position|transactions`
/// and `change` ∈ `created|updated|deleted|imported|recategorized`.
///
/// Ids are deliberately absent: the Finance view reads one aggregate
/// (`GET /api/finance`) and has no per-row fetch to point an id at, so an id
/// would be a field with no reader — the same "serde field never bound" trap
/// the news-nudge `url` regression came from.
pub fn finance_changed(kind: &str, change: &str) -> PermagentEvent {
    PermagentEvent::new(
        PermagentEventType::FinanceChanged,
        serde_json::json!({
            "kind": kind,
            "change": change,
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn app_navigation_ack_is_bound_to_one_pending_event_and_first_response() {
        let event_id = Uuid::now_v7().to_string();
        let waiter = register_app_navigation_ack(&event_id).expect("unique request id");
        assert!(!acknowledge_app_navigation("stale-or-wrong-id", true));
        assert!(acknowledge_app_navigation(&event_id, true));
        assert!(!acknowledge_app_navigation(&event_id, true));
        assert_eq!(waiter.wait(Duration::from_millis(5)).await, Some(true));
    }

    #[tokio::test]
    async fn app_navigation_ack_timeout_discards_late_responses() {
        let event_id = Uuid::now_v7().to_string();
        let waiter = register_app_navigation_ack(&event_id).expect("unique request id");
        assert_eq!(waiter.wait(Duration::from_millis(1)).await, None);
        assert!(!acknowledge_app_navigation(&event_id, true));
        assert!(register_app_navigation_ack(&event_id).is_some());
        cancel_app_navigation_ack(&event_id);
    }

    /// A news nudge must deliver the link, on the key the client reads.
    ///
    /// The URL was fetched, used for dedup, and then dropped at emit — so
    /// Henry could say "there's a fresh piece worth reading" with nowhere to
    /// go. The client has read `url` since the feature shipped
    /// (`notifications.ts` → `p.url ?? p.link ?? p.source_url` →
    /// `openInBrowser`), so this asserts the DOCUMENTED WIRE KEY, not merely
    /// that some field exists — the serde-field-never-bound rule.
    #[test]
    fn proactive_nudge_carries_the_link_on_the_key_the_client_reads() {
        let event = proactive_nudge(
            "news",
            "AI and software jobs",
            "There's a fresh piece worth a read.",
            1,
            "2026-08-08T08:35:00Z",
            Some("https://example.com/article"),
            Some(("proj-1", "Job search")),
        );
        let v = serde_json::to_value(&event).unwrap();
        assert_eq!(
            v["payload"]["url"], "https://example.com/article",
            "the client reads payload.url; anything else is a dead-end nudge"
        );
        assert_eq!(v["payload"]["project_id"], "proj-1");
        assert_eq!(v["payload"]["project_name"], "Job search");
    }

    /// A nudge with nothing to open must send `url: null`, not omit it — an
    /// absent key and a null one must not be distinguishable to the client,
    /// which treats both as "no link".
    #[test]
    fn proactive_nudge_without_a_link_is_explicitly_null() {
        let event = proactive_nudge(
            "brain",
            "a dormant thread",
            "Worth revisiting.",
            3,
            "t",
            None,
            None,
        );
        let v = serde_json::to_value(&event).unwrap();
        assert!(v["payload"].get("url").is_some());
        assert!(v["payload"]["url"].is_null());
        assert!(v["payload"]["project_id"].is_null());
    }

    #[test]
    fn test_event_serialization() {
        let event = daemon_started("0.1.0", "/tmp/config.yaml", "/tmp/spectral.db");
        let json = serde_json::to_string(&event).unwrap();
        assert!(json.contains("\"type\":\"daemon_started\""));
        assert!(json.contains("\"version\":\"0.1.0\""));
    }

    #[test]
    fn session_spend_legacy_wire_shape_omits_unavailable_projection() {
        let event = session_spend_changed(SessionSpend {
            session_id: "session-1",
            turn_usd: 0.0,
            session_usd: 0.0,
            today_usd: 0.0,
            total_tokens: 0,
            provider: None,
            model: None,
            working_dir: None,
            estimated: false,
            final_turn: false,
            budget: None,
        });
        let payload = serde_json::to_value(event).unwrap()["payload"].clone();
        assert!(payload.get("budget").is_none());
        assert_eq!(payload["session_id"], "session-1");
        assert_eq!(payload["session_usd"], 0.0);
    }

    #[test]
    fn session_spend_projection_is_serialized_alongside_legacy_fields() {
        let projection = serde_json::json!({
            "provenance": {"version": "budget-projection.v1"},
            "session": {"settledUsd": 0.0, "unknownUsd": 1.0, "band": "unknown"}
        });
        let event = session_spend_changed(SessionSpend {
            session_id: "session-1",
            turn_usd: 0.0,
            session_usd: 0.0,
            today_usd: 0.0,
            total_tokens: 0,
            provider: None,
            model: None,
            working_dir: None,
            estimated: false,
            final_turn: true,
            budget: Some(&projection),
        });
        let payload = serde_json::to_value(event).unwrap()["payload"].clone();
        assert_eq!(payload["session_usd"], 0.0);
        assert_eq!(
            payload["budget"]["provenance"]["version"],
            "budget-projection.v1"
        );
        assert_eq!(payload["budget"]["session"]["band"], "unknown");
        assert_eq!(payload["final_turn"], true);
    }

    #[test]
    fn app_clipboard_wire_type_is_snake_case_and_carries_text() {
        let event = app_clipboard("paste me", "You asked for the caption.");
        let v = serde_json::to_value(&event).unwrap();
        assert_eq!(v["type"], "app_clipboard");
        assert_eq!(v["payload"]["text"], "paste me");
        assert_eq!(v["payload"]["reason"], "You asked for the caption.");
    }

    /// The replay-marker wire contract (#770 follow-up): a plain (emitted /
    /// live) event serializes with NO `replayed` key at all — byte-compatible
    /// with the pre-marker wire — while a delivery stamped via
    /// `into_replayed` carries `"replayed":true`. Deserializing legacy JSON
    /// without the field yields `None` (older daemons / stored frames).
    #[test]
    fn replay_marker_wire_contract() {
        let event = daemon_started("0.1.0", "/tmp/config.yaml", "/tmp/spectral.db");
        assert_eq!(event.replayed, None, "constructors must never pre-mark");
        let live_json = serde_json::to_string(&event).unwrap();
        assert!(
            !live_json.contains("replayed"),
            "live frame must omit the marker entirely: {live_json}"
        );

        let marked = event.clone().into_replayed();
        let replay_json = serde_json::to_string(&marked).unwrap();
        assert!(
            replay_json.contains("\"replayed\":true"),
            "replayed delivery must carry the marker: {replay_json}"
        );

        // Legacy frames (no field) still deserialize; the marker reads None.
        let legacy: PermagentEvent = serde_json::from_str(&live_json).unwrap();
        assert_eq!(legacy.replayed, None);
        let roundtrip: PermagentEvent = serde_json::from_str(&replay_json).unwrap();
        assert_eq!(roundtrip.replayed, Some(true));
    }

    /// The buffer stores what `emit` produced — never a pre-marked frame — so
    /// every subscriber's replay decision is its own (marking is per delivery,
    /// in the route, not global state).
    #[test]
    fn buffer_never_stores_marked_frames() {
        let event = daemon_started("0.1.0", "/test-replay-buf", "/test-replay-buf");
        let id = event.id.clone();
        emit(event);
        let stored = buffered_events()
            .into_iter()
            .find(|e| e.id == id)
            .expect("emitted event present in buffer");
        assert_eq!(stored.replayed, None);
    }

    #[test]
    fn test_emit_and_subscribe() {
        let _rx = subscribe();
        let event = daemon_started("0.1.0", "/test", "/test");
        emit(event.clone());

        // Try to receive (non-blocking would need tokio runtime)
        // Just verify buffer works. The buffer is process-global and sibling
        // tests emit concurrently, so assert OUR event is present by id —
        // `.last()` races with whatever another test emitted after us.
        let buffered = buffered_events();
        assert!(!buffered.is_empty());
        assert!(
            buffered.iter().any(|e| e.id == event.id),
            "emitted event not found in buffer"
        );
    }

    #[test]
    fn test_buffered_events_after() {
        // Emit a few events
        let e1 = daemon_started("0.1.0", "/test", "/test");
        let e1_id = e1.id.clone();
        emit(e1);
        let e2 = daemon_stopped("test");
        emit(e2);

        let after = buffered_events_after(&e1_id);
        assert!(after.is_some());
        let events = after.unwrap();
        // Should have at least 1 event after e1
        assert!(events
            .iter()
            .any(|e| e.event_type == PermagentEventType::DaemonStopped));
    }

    #[test]
    fn test_agent_runtime_state_lifecycle() {
        // Distinct id per test — the registry is a process-global.
        let id = "test_agent_lifecycle";
        assert_eq!(agent_runtime_state(id), None, "unknown agent → None");

        record_agent_working(id);
        assert_eq!(agent_runtime_state(id), Some(AgentRuntimeState::Working));
        assert!(!agent_errored(id));

        record_agent_done(id);
        assert_eq!(
            agent_runtime_state(id),
            Some(AgentRuntimeState::Available),
            "clean finish → available"
        );

        record_agent_working(id);
        record_agent_error(id);
        assert_eq!(agent_runtime_state(id), Some(AgentRuntimeState::Error));
        assert!(agent_errored(id), "real failure latches error");

        // A new turn starting clears the stale error latch (recovery).
        record_agent_working(id);
        assert_eq!(agent_runtime_state(id), Some(AgentRuntimeState::Working));
        assert!(!agent_errored(id));
        record_agent_done(id);
    }

    #[test]
    fn test_agent_runtime_state_refcount() {
        // Concurrent reply turns compose: working until the last one finishes.
        let id = "test_agent_refcount";
        record_agent_working(id);
        record_agent_working(id);
        assert_eq!(agent_runtime_state(id), Some(AgentRuntimeState::Working));
        record_agent_done(id);
        assert_eq!(
            agent_runtime_state(id),
            Some(AgentRuntimeState::Working),
            "still one turn in flight"
        );
        record_agent_done(id);
        assert_eq!(agent_runtime_state(id), Some(AgentRuntimeState::Available));
        // Saturating: extra done never drives the count negative.
        record_agent_done(id);
        assert_eq!(agent_runtime_state(id), Some(AgentRuntimeState::Available));
    }

    #[test]
    fn test_agent_runtime_state_str() {
        assert_eq!(AgentRuntimeState::Working.as_str(), "working");
        assert_eq!(AgentRuntimeState::Available.as_str(), "available");
        assert_eq!(AgentRuntimeState::Error.as_str(), "error");
    }

    // The registry is process-global, so each test owns a unique agent id.

    #[test]
    fn agent_that_never_ran_a_turn_has_no_runtime_state() {
        // A blank session creates no reply turn, so nothing is recorded.
        assert_eq!(agent_runtime_state("test-never-ran"), None);
    }

    #[test]
    fn in_flight_turn_is_working_and_finishing_returns_to_available() {
        record_agent_working("test-lifecycle");
        assert_eq!(
            agent_runtime_state("test-lifecycle"),
            Some(AgentRuntimeState::Working)
        );
        record_agent_done("test-lifecycle");
        assert_eq!(
            agent_runtime_state("test-lifecycle"),
            Some(AgentRuntimeState::Available)
        );
    }

    #[test]
    fn in_flight_count_never_goes_negative() {
        record_agent_done("test-negative");
        record_agent_done("test-negative");
        record_agent_error("test-negative");
        record_agent_done("test-negative");
        record_agent_working("test-negative");
        assert_eq!(
            agent_runtime_state("test-negative"),
            Some(AgentRuntimeState::Working)
        );
        record_agent_done("test-negative");
        assert_eq!(
            agent_runtime_state("test-negative"),
            Some(AgentRuntimeState::Available)
        );
    }

    #[test]
    fn mac_app_and_browser_panel_counts_track_guard_lifetimes() {
        assert!(!mac_app_attached());
        assert_eq!(browser_panels(BrowserPanel::Act), 0);
        assert_eq!(browser_panels(BrowserPanel::Content), 0);

        let app = MacAppGuard::register(None);
        assert!(mac_app_attached());
        assert_eq!(browser_panels(BrowserPanel::Act), 0);
        assert_eq!(browser_panels(BrowserPanel::Content), 0);

        let act = MacAppGuard::register(Some(BrowserPanel::Act));
        let content = MacAppGuard::register(Some(BrowserPanel::Content));
        assert!(mac_app_attached());
        assert_eq!(browser_panels(BrowserPanel::Act), 1);
        assert_eq!(browser_panels(BrowserPanel::Content), 1);

        drop(act);
        assert!(mac_app_attached());
        assert_eq!(browser_panels(BrowserPanel::Act), 0);
        assert_eq!(browser_panels(BrowserPanel::Content), 1);

        drop(content);
        assert!(mac_app_attached());
        assert_eq!(browser_panels(BrowserPanel::Content), 0);

        drop(app);
        assert!(!mac_app_attached());
    }
}
