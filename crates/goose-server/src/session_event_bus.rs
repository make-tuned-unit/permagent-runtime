use crate::routes::reply::MessageEvent;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;
use tokio::sync::{broadcast, Mutex, Notify};
use tokio_util::sync::CancellationToken;

const BROADCAST_CAPACITY: usize = 256;
const REPLAY_BUFFER_CAPACITY: usize = 512;

/// Why a reply cannot register while its session is being deleted.
pub const SESSION_CLOSING: &str = "This session is being deleted";

/// Why a reply cannot register while another turn has the session.
const SESSION_BUSY: &str = "Session already has an active request";

/// How long a new message waits for a stopped turn to store what it did.
const RECORD_WAIT: Duration = Duration::from_secs(4);

/// Error returned by [`SessionEventBus::subscribe`].
#[derive(Debug)]
pub enum SubscribeError {
    /// The client's `Last-Event-ID` has been evicted from the replay buffer,
    /// so events have been irrecoverably lost.
    ClientTooFarBehind,
}

#[derive(Clone, Debug)]
pub struct SessionEvent {
    /// Monotonic sequence number, written as SSE `id:` frame (not in JSON payload).
    pub seq: u64,
    /// None for Ping events, Some for events associated with a specific request.
    pub request_id: Option<String>,
    /// The event payload.
    pub event: MessageEvent,
}

/// The turns whose reply tasks have not ended, and what a delete did to them.
/// Under one lock, so that a turn is never missed while it moves from one set
/// to the other and a delete's mark never outlives its turn.
#[derive(Default)]
struct Requests {
    /// By request id: the registration number and cancel token.
    active: HashMap<String, (u64, CancellationToken)>,
    /// Registrations that were cancelled and then replaced by a new turn,
    /// kept until their own cleanup.
    winding_down: HashSet<u64>,
    /// The registrations in either of the above when a delete of the session
    /// came, kept until their own cleanup. By number, not by request id: a
    /// later turn may use the same id.
    cancelled_for_delete: HashSet<u64>,
    /// The registrations whose turn may still store something in the chat:
    /// from the registration to `record_stored` or the cleanup. A cancelled
    /// turn keeps the slot as long as it is in here, so that the next message
    /// comes after its record.
    unstored: HashSet<u64>,
}

pub struct SessionEventBus {
    tx: broadcast::Sender<SessionEvent>,
    buffer: Mutex<VecDeque<SessionEvent>>,
    next_seq: AtomicU64,
    active_requests: Mutex<Requests>,
    /// Signalled when a registration leaves `unstored` and when a delete comes.
    /// Subscribe before looking at `active_requests`, then wait.
    requests_changed: Notify,
    /// Numbers each registration: a request id can be sent again, so the id
    /// alone does not say which reply task is cleaning up.
    next_registration: AtomicU64,
    /// Name of the tool currently in flight for this session's active request,
    /// and the registration that set it, or `None` when no tool is executing
    /// (model still generating, or idle).
    /// Read by `/api/henry/status` (#84) so the HUD can show "working: <tool>".
    current_tool: Mutex<Option<(u64, String)>>,
    /// Deletes that have started stopping this session's turns and have not
    /// failed: while there is one, no new request may register. A count,
    /// because one that fails must not reopen the bus under another. Raised
    /// and read under the lock of `active_requests`; an atomic, because the
    /// drop of `ClosedForDelete` lowers it and cannot wait for that lock.
    closing: AtomicUsize,
    /// `None` for a bus that is in no [`SessionBuses`].
    home: Option<BusHome>,
}

type BusMap = StdMutex<HashMap<String, BusEntry>>;

struct BusEntry {
    bus: Weak<SessionEventBus>,
    /// Set by the bus's first event.
    kept: Option<Arc<SessionEventBus>>,
}

/// The buses of the daemon's chats, by session id.
///
/// A bus stays as long as somebody holds it, and once it has published an
/// event until its chat is deleted: a client that comes back replays them. A
/// bus without events is as good as a new one, so its entry goes with its last
/// holder, whichever way that one ends (a refused reply, a client that hangs
/// up during the look-up of its chat, a failed query).
///
/// A chat never has two buses in use: an entry is found, made and removed
/// under one lock, and one whose bus has no holder left counts as none. The
/// drop of a bus takes that lock, so never drop one while holding it.
#[derive(Clone, Default)]
pub struct SessionBuses(Arc<BusMap>);

fn entries(buses: &BusMap) -> MutexGuard<'_, HashMap<String, BusEntry>> {
    buses.lock().unwrap_or_else(PoisonError::into_inner)
}

impl SessionBuses {
    pub fn get_or_create(&self, session_id: &str) -> Arc<SessionEventBus> {
        let mut buses = entries(&self.0);
        if let Some(bus) = buses.get(session_id).and_then(|entry| entry.bus.upgrade()) {
            return bus;
        }
        let bus = Arc::new_cyclic(|me| SessionEventBus {
            home: Some(BusHome {
                session_id: session_id.to_string(),
                me: me.clone(),
                buses: Arc::downgrade(&self.0),
            }),
            ..SessionEventBus::new()
        });
        let entry = BusEntry {
            bus: Arc::downgrade(&bus),
            kept: None,
        };
        buses.insert(session_id.to_string(), entry);
        bus
    }

    pub fn get(&self, session_id: &str) -> Option<Arc<SessionEventBus>> {
        entries(&self.0).get(session_id)?.bus.upgrade()
    }

    pub fn remove(&self, session_id: &str) {
        // Its own statement: the lock is released before the entry drops.
        let removed = entries(&self.0).remove(session_id);
        drop(removed);
    }
}

/// The entry of a bus in [`SessionBuses`]. Part of the bus, so it drops when
/// the last holder does, and then takes the entry out.
struct BusHome {
    session_id: String,
    me: Weak<SessionEventBus>,
    buses: Weak<BusMap>,
}

impl BusHome {
    /// Let the map hold the bus too, unless its entry has gone (the chat was
    /// deleted) or belongs to a later bus.
    fn keep(&self) {
        let (Some(me), Some(buses)) = (self.me.upgrade(), self.buses.upgrade()) else {
            return;
        };
        let mut buses = entries(&buses);
        if let Some(entry) = buses.get_mut(&self.session_id) {
            if entry.bus.ptr_eq(&self.me) {
                entry.kept = Some(me);
            }
        }
    }
}

impl Drop for BusHome {
    fn drop(&mut self) {
        let Some(buses) = self.buses.upgrade() else {
            return;
        };
        let mut buses = entries(&buses);
        if buses
            .get(&self.session_id)
            .is_some_and(|entry| entry.bus.ptr_eq(&self.me))
        {
            buses.remove(&self.session_id);
        }
    }
}

impl SessionEventBus {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(BROADCAST_CAPACITY);
        Self {
            tx,
            buffer: Mutex::new(VecDeque::with_capacity(REPLAY_BUFFER_CAPACITY)),
            next_seq: AtomicU64::new(1),
            active_requests: Mutex::new(Requests::default()),
            requests_changed: Notify::new(),
            next_registration: AtomicU64::new(1),
            current_tool: Mutex::new(None),
            closing: AtomicUsize::new(0),
            home: None,
        }
    }

    /// Publish an event to the bus. Assigns a monotonic sequence number.
    ///
    /// The sequence ID is assigned under the buffer lock so that concurrent
    /// callers cannot reorder events (i.e. seq=2 published before seq=1).
    pub async fn publish(&self, request_id: Option<String>, event: MessageEvent) -> u64 {
        let session_event = {
            let mut buf = self.buffer.lock().await;
            let seq = self.next_seq.fetch_add(1, Ordering::Relaxed);
            let session_event = SessionEvent {
                seq,
                request_id,
                event,
            };
            buf.push_back(session_event.clone());
            while buf.len() > REPLAY_BUFFER_CAPACITY {
                buf.pop_front();
            }
            session_event
        };
        if session_event.seq == 1 {
            if let Some(home) = &self.home {
                home.keep();
            }
        }

        // Send on broadcast channel (ignore error if no subscribers)
        let _ = self.tx.send(session_event.clone());

        session_event.seq
    }

    /// Subscribe to live events. If `last_event_id` is provided, replay buffered
    /// events with seq > last_event_id. Returns (replay_events, replay_max_seq, live_receiver).
    ///
    /// Returns `Err(SubscribeError::ClientTooFarBehind)` when `last_event_id`
    /// refers to an event that has already been evicted from the replay buffer,
    /// meaning the client has irrecoverably missed events.
    ///
    /// The live receiver is created *before* snapshotting the buffer so that
    /// no event can fall into the gap between the two steps. The caller must
    /// skip live events with `seq <= replay_max_seq` to deduplicate.
    pub async fn subscribe(
        &self,
        last_event_id: Option<u64>,
    ) -> Result<(Vec<SessionEvent>, u64, broadcast::Receiver<SessionEvent>), SubscribeError> {
        // Subscribe first so that any event published while we hold the
        // buffer lock is guaranteed to appear in `rx` (possibly duplicating
        // a replay entry). The caller deduplicates via replay_max_seq.
        let rx = self.tx.subscribe();

        let (replay, replay_max_seq) = {
            let buf = self.buffer.lock().await;
            let buf_max = buf.back().map(|e| e.seq).unwrap_or(0);
            let buf_min = buf.front().map(|e| e.seq).unwrap_or(0);
            let last_id = last_event_id.unwrap_or(0);

            // If the client sent a Last-Event-ID that has been evicted from
            // the buffer, they have irrecoverably missed events.
            if last_id > 0 && buf_min > 0 && last_id < buf_min {
                return Err(SubscribeError::ClientTooFarBehind);
            }

            // Clamp to the actual buffer max so a stale Last-Event-ID
            // (e.g. from before a server restart) doesn't suppress live events.
            let events: Vec<_> = buf.iter().filter(|e| e.seq > last_id).cloned().collect();
            let max_seq = events.last().map(|e| e.seq).unwrap_or(last_id.min(buf_max));
            (events, max_seq)
        };

        Ok((replay, replay_max_seq, rx))
    }

    /// Return the IDs of all currently active (in-flight) requests. A
    /// cancelled request is not listed: a reconnecting client or the HUD must
    /// not show a stopped turn as live while its task finishes its tail. Its
    /// Finish frame can come seconds later, once its last step is stored
    /// (`FINISH_WAIT` in `routes/session_events.rs`): a client that reads the
    /// chat before that sees it without this step, and reads it again on the
    /// frame.
    pub async fn active_request_ids(&self) -> Vec<String> {
        let requests = self.active_requests.lock().await;
        requests
            .active
            .iter()
            .filter(|(_, (_, token))| !token.is_cancelled())
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// Whether any request's reply task, cancelled or not, has not ended yet.
    pub async fn has_unfinished_requests(&self) -> bool {
        let requests = self.active_requests.lock().await;
        !requests.active.is_empty() || !requests.winding_down.is_empty()
    }

    /// Record the name of the tool now executing for this session (#84). Set
    /// when a `ToolRequest` is observed in the reply stream; cleared on the
    /// matching `ToolResponse`, on request cleanup/cancel and when the turn is
    /// replaced. A replaced turn can still be reading its stream, so it can
    /// neither set the name nor clear one that another turn set.
    pub async fn set_current_tool(&self, registration: u64, name: Option<String>) {
        let Some(name) = name else {
            self.clear_tool_of(registration).await;
            return;
        };
        let requests = self.active_requests.lock().await;
        if requests.active.values().any(|(n, _)| *n == registration) {
            *self.current_tool.lock().await = Some((registration, name));
        }
    }

    async fn clear_tool_of(&self, registration: u64) {
        let mut tool = self.current_tool.lock().await;
        if tool
            .as_ref()
            .is_some_and(|(owner, _)| *owner == registration)
        {
            *tool = None;
        }
    }

    /// Return the name of the tool currently in flight, if any.
    pub async fn current_tool(&self) -> Option<String> {
        let tool = self.current_tool.lock().await;
        tool.as_ref().map(|(_, name)| name.clone())
    }

    #[cfg(test)]
    pub async fn register_request(&self, request_id: String) -> (CancellationToken, u64) {
        let token = CancellationToken::new();
        let registration = self.next_registration.fetch_add(1, Ordering::Relaxed);
        let mut requests = self.active_requests.lock().await;
        requests
            .active
            .insert(request_id, (registration, token.clone()));
        (token, registration)
    }

    /// Atomically check no requests are active and register one. Returns Err if
    /// busy: at once for a live turn, and for a stopped one that has not stored
    /// what it did within [`RECORD_WAIT`].
    /// The number returned with the token is what `cleanup_request` takes.
    pub async fn try_register_request(
        &self,
        request_id: String,
    ) -> Result<(CancellationToken, u64), String> {
        let deadline = tokio::time::Instant::now() + RECORD_WAIT;
        loop {
            let changed = self.requests_changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if let Some(registered) = self.register_now(&request_id).await? {
                return Ok(registered);
            }
            if tokio::time::timeout_at(deadline, changed).await.is_err() {
                return Err(SESSION_BUSY.into());
            }
        }
    }

    /// One attempt of [`Self::try_register_request`]. `None`: a stopped turn
    /// still has its record to store.
    async fn register_now(
        &self,
        request_id: &str,
    ) -> Result<Option<(CancellationToken, u64)>, String> {
        let mut requests = self.active_requests.lock().await;
        if self.closing.load(Ordering::SeqCst) > 0 {
            return Err(SESSION_CLOSING.into());
        }
        let Requests {
            active,
            winding_down,
            unstored,
            ..
        } = &mut *requests;
        let mut storing = false;
        for (registration, token) in active.values() {
            if !token.is_cancelled() {
                return Err(SESSION_BUSY.into());
            }
            storing |= unstored.contains(registration);
        }
        if storing {
            return Ok(None);
        }
        // Every one of them is cancelled, and a cancel is never taken back.
        winding_down.extend(active.drain().map(|(_, (registration, _))| registration));
        {
            // A replaced turn's tool must not show for the next turn. Cleared
            // before the insert, never after it: a caller dropped at an await
            // there would leave a registration that no guard frees.
            let mut tool = self.current_tool.lock().await;
            if tool
                .as_ref()
                .is_some_and(|(owner, _)| winding_down.contains(owner))
            {
                *tool = None;
            }
        }
        let token = CancellationToken::new();
        let registration = self.next_registration.fetch_add(1, Ordering::Relaxed);
        active.insert(request_id.to_string(), (registration, token.clone()));
        unstored.insert(registration);
        Ok(Some((token, registration)))
    }

    /// The registration's turn has stored all it will ever store in the chat:
    /// from now on a message may follow it, even if its task goes on.
    pub async fn record_stored(&self, registration: u64) {
        let mut requests = self.active_requests.lock().await;
        requests.unstored.remove(&registration);
        drop(requests);
        self.requests_changed.notify_waiters();
    }

    /// Cancel a specific request by request_id.
    pub async fn cancel_request(&self, request_id: &str) -> bool {
        let requests = self.active_requests.lock().await;
        if let Some((_, token)) = requests.active.get(request_id) {
            token.cancel();
            true
        } else {
            false
        }
    }

    /// Cancel all active requests (e.g. when deleting a session).
    pub async fn cancel_all_requests(&self) {
        let requests = self.active_requests.lock().await;
        for (_, token) in requests.active.values() {
            token.cancel();
        }
        drop(requests);
        *self.current_tool.lock().await = None;
    }

    /// Cancel every active request because the session is being deleted. Every
    /// turn that has not ended, replaced ones included, is marked, so that its
    /// reply task skips what only makes sense for a session that stays (the
    /// Brain capture of the turn). Also closes the bus until the guard drops:
    /// under the same lock, so a reply either registered before (and is
    /// cancelled here) or is refused.
    pub async fn cancel_all_requests_for_delete(&self) -> ClosedForDelete<'_> {
        let closed = {
            let mut requests = self.active_requests.lock().await;
            self.closing.fetch_add(1, Ordering::SeqCst);
            let closed = ClosedForDelete {
                bus: self,
                disarmed: false,
            };
            let Requests {
                active,
                winding_down,
                cancelled_for_delete,
                ..
            } = &mut *requests;
            cancelled_for_delete.extend(active.values().map(|(registration, _)| *registration));
            cancelled_for_delete.extend(winding_down.iter().copied());
            closed
        };
        // Before the await below: a caller dropped there has marked them all.
        self.requests_changed.notify_waiters();
        self.cancel_all_requests().await;
        closed
    }

    /// Close the bus of a chat that is to go with its parent, unless a turn of
    /// its own has not ended: that chat is kept. One step under the lock, so a
    /// reply either registered before (`None`) or is refused.
    pub async fn close_if_idle(&self) -> Option<ClosedForDelete<'_>> {
        let requests = self.active_requests.lock().await;
        if !requests.active.is_empty() || !requests.winding_down.is_empty() {
            return None;
        }
        self.closing.fetch_add(1, Ordering::SeqCst);
        Some(ClosedForDelete {
            bus: self,
            disarmed: false,
        })
    }

    /// How many deletes have the bus closed.
    #[cfg(test)]
    pub fn closing_deletes(&self) -> usize {
        self.closing.load(Ordering::SeqCst)
    }

    /// Whether a delete of the session found this registration's turn
    /// unfinished. Its cleanup removes the mark, so a reply task asks first.
    pub async fn is_cancelled_for_delete(&self, registration: u64) -> bool {
        let requests = self.active_requests.lock().await;
        requests.cancelled_for_delete.contains(&registration)
    }

    /// Ends when a delete of the session finds this registration's turn
    /// unfinished.
    pub async fn cancelled_for_delete(&self, registration: u64) {
        loop {
            let changed = self.requests_changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if self.is_cancelled_for_delete(registration).await {
                return;
            }
            changed.await;
        }
    }

    /// Remove what a completed request's registration still holds, a delete's
    /// mark included. A turn that was replaced leaves the newer turn's token
    /// and tool name alone.
    pub async fn cleanup_request(&self, request_id: &str, registration: u64) {
        let mut requests = self.active_requests.lock().await;
        if requests
            .active
            .get(request_id)
            .is_some_and(|(n, _)| *n == registration)
        {
            requests.active.remove(request_id);
        } else {
            requests.winding_down.remove(&registration);
        }
        requests.cancelled_for_delete.remove(&registration);
        requests.unstored.remove(&registration);
        drop(requests);
        self.requests_changed.notify_waiters();
        // The request is done — never leave a stale in-flight tool name behind.
        self.clear_tool_of(registration).await;
    }
}

impl Default for SessionEventBus {
    fn default() -> Self {
        Self::new()
    }
}

/// Keeps a session's bus closed while a delete of the session runs. Dropping
/// it takes back this delete's own share of `closing`, so a delete that fails,
/// returns early or panics lets the chat take replies again, unless another
/// delete still has it closed.
///
/// The marks stay, those of replaced turns too: a turn that a delete found
/// unfinished skips its Brain capture also when that delete failed; only its
/// transcript stays. The person will retry the delete, and a capture written
/// in between would be left behind. A mark goes when its turn ends, so a turn
/// that registers from then on has none.
#[must_use = "dropping it opens the bus again"]
pub struct ClosedForDelete<'a> {
    bus: &'a SessionEventBus,
    disarmed: bool,
}

impl ClosedForDelete<'_> {
    /// The session is deleted: its bus stays closed for whoever still holds it.
    pub fn disarm(mut self) {
        self.disarmed = true;
    }
}

impl Drop for ClosedForDelete<'_> {
    fn drop(&mut self) {
        if !self.disarmed {
            self.bus.closing.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// Frees the session's single request slot if the reply task dies without
/// reaching its normal terminal path, and — because subscribers otherwise have
/// no way to learn the turn is dead — publishes a terminal `Error` frame so the
/// chat UI settles instead of showing "Agent is responding…" forever (C1).
///
/// Contract: every reply-task exit that publishes its own terminal frame
/// (`Finish`, or an explicit `Error` on an early return) must call `disarm()`
/// (plus `cleanup_request`) before returning; an ARMED drop therefore always
/// means "died un-finished" (panic or a missed exit path), and the drop frame
/// is never a duplicate of a real terminal.
pub struct RequestGuard {
    bus: std::sync::Arc<SessionEventBus>,
    request_id: String,
    registration: u64,
    disarmed: bool,
    announce: bool,
}

impl RequestGuard {
    pub fn new(
        bus: std::sync::Arc<SessionEventBus>,
        request_id: String,
        registration: u64,
    ) -> Self {
        Self {
            bus,
            request_id,
            registration,
            disarmed: false,
            announce: true,
        }
    }

    /// Holds the slot while the request is still being checked. A client that
    /// hangs up drops this, which frees the slot without a frame: no reply has
    /// started, and a refusal is told by the HTTP answer.
    pub fn while_checking(
        bus: std::sync::Arc<SessionEventBus>,
        request_id: String,
        registration: u64,
    ) -> Self {
        let mut guard = Self::new(bus, request_id, registration);
        guard.announce = false;
        guard
    }

    /// The registration this guard frees.
    pub fn registration(&self) -> u64 {
        self.registration
    }

    /// The reply starts: from here on a drop announces its death.
    pub fn reply_started(mut self) -> Self {
        self.announce = true;
        self
    }

    /// Free the slot now, for a request that is refused.
    pub async fn release(mut self) {
        // In this order: a hang-up during the cleanup still frees the slot.
        self.bus
            .cleanup_request(&self.request_id, self.registration)
            .await;
        self.disarmed = true;
    }

    pub fn disarm(&mut self) {
        self.disarmed = true;
    }
}

impl Drop for RequestGuard {
    fn drop(&mut self) {
        if !self.disarmed {
            let bus = self.bus.clone();
            let request_id = self.request_id.clone();
            let announce = self.announce;
            let registration = self.registration;
            // `try_current` (not a bare `tokio::spawn`) keeps this Drop
            // panic-free even when it runs off-runtime (e.g. runtime teardown)
            // — a panicking Drop during an unwind would abort the process.
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    // Free the slot BEFORE announcing the death, so a client
                    // that reacts to the Error by re-sending never races a
                    // stale slot into a 400 "already has an active request".
                    bus.cleanup_request(&request_id, registration).await;
                    if !announce {
                        return;
                    }
                    bus.publish(
                        Some(request_id),
                        MessageEvent::Error {
                            error: "The agent stopped unexpectedly before finishing this reply."
                                .to_string(),
                        },
                    )
                    .await;
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use permagent::conversation::message::TokenState;

    /// Stop a turn and let it store its record: the next turn may replace it.
    async fn stop_and_store(bus: &SessionEventBus, request_id: &str, registration: u64) {
        assert!(bus.cancel_request(request_id).await);
        bus.record_stored(registration).await;
    }

    /// Paused time jumps to the deadline as soon as nothing else can run, so a
    /// missed signal fails this instead of passing late.
    #[tokio::test(start_paused = true)]
    async fn a_new_turn_waits_until_the_stopped_one_has_stored_its_record() {
        let bus = SessionEventBus::new();
        let (_, a) = bus.try_register_request("a".to_string()).await.unwrap();
        bus.cancel_request("a").await;

        let mut next = std::pin::pin!(bus.try_register_request("b".to_string()));
        assert!(futures::poll!(next.as_mut()).is_pending(), "a is storing");
        assert!(bus.active_request_ids().await.is_empty());
        bus.record_stored(a).await;
        let (_, b) = next.await.expect("a has stored its record");

        assert_ne!(a, b);
        assert_eq!(bus.active_request_ids().await, vec!["b".to_string()]);
        assert!(bus.has_unfinished_requests().await, "a's task goes on");
    }

    #[tokio::test(start_paused = true)]
    async fn a_new_turn_is_refused_when_the_stopped_one_never_stores_its_record() {
        let bus = SessionEventBus::new();
        let (_, a) = bus.try_register_request("a".to_string()).await.unwrap();
        bus.cancel_request("a").await;
        let began = tokio::time::Instant::now();
        let refused = bus.try_register_request("b".to_string()).await;
        assert_eq!(refused.unwrap_err(), SESSION_BUSY);
        assert!(began.elapsed() >= RECORD_WAIT, "it had its time");

        // The mark also ends with the turn's own cleanup.
        bus.cleanup_request("a", a).await;
        assert!(bus.try_register_request("b".to_string()).await.is_ok());
    }

    #[tokio::test(start_paused = true)]
    async fn a_live_turn_refuses_the_next_one_at_once() {
        let bus = SessionEventBus::new();
        bus.try_register_request("a".to_string()).await.unwrap();
        let began = tokio::time::Instant::now();
        let refused = bus.try_register_request("b".to_string()).await;
        assert_eq!(refused.unwrap_err(), SESSION_BUSY);
        assert!(began.elapsed().is_zero(), "nobody stopped it");
    }

    /// A delete waits for nobody's grace: it ends the wait of a new message and
    /// tells the turn that is closing.
    #[tokio::test(start_paused = true)]
    async fn a_delete_wakes_the_closing_turn_and_the_waiting_message() {
        let bus = SessionEventBus::new();
        let (_, a) = bus.try_register_request("a".to_string()).await.unwrap();
        bus.cancel_request("a").await;
        let mut next = std::pin::pin!(bus.try_register_request("b".to_string()));
        let mut deleted = std::pin::pin!(bus.cancelled_for_delete(a));
        assert!(futures::poll!(next.as_mut()).is_pending());
        assert!(futures::poll!(deleted.as_mut()).is_pending());

        let _closed = bus.cancel_all_requests_for_delete().await;

        deleted.await;
        assert_eq!(next.await.unwrap_err(), SESSION_CLOSING);
    }

    #[tokio::test]
    async fn a_delete_cancel_is_remembered_per_request() {
        let bus = SessionEventBus::new();
        let (token, registration) = bus.register_request("r1".to_string()).await;
        let _closed = bus.cancel_all_requests_for_delete().await;
        assert!(token.is_cancelled());
        assert!(bus.is_cancelled_for_delete(registration).await);
        // A number that no turn has.
        assert!(!bus.is_cancelled_for_delete(registration + 1).await);
    }

    /// A cancelled request stops being listed as active at once, but stays
    /// unfinished until its reply task cleans up.
    #[tokio::test]
    async fn a_cancelled_request_is_not_active_but_unfinished_until_cleanup() {
        let bus = SessionEventBus::new();
        let (token, registration) = bus.register_request("r1".to_string()).await;
        assert_eq!(bus.active_request_ids().await, vec!["r1".to_string()]);
        token.cancel();
        assert!(bus.active_request_ids().await.is_empty());
        assert!(bus.has_unfinished_requests().await);
        bus.cleanup_request("r1", registration).await;
        assert!(!bus.has_unfinished_requests().await);
    }

    /// A delete closes the bus: no reply can register against a session
    /// being deleted, until a failed delete reopens it.
    #[tokio::test]
    async fn a_delete_closes_the_bus_until_reopened() {
        let bus = SessionEventBus::new();
        let closed = bus.cancel_all_requests_for_delete().await;
        let refused = bus.try_register_request("r1".to_string()).await;
        assert_eq!(refused.unwrap_err(), SESSION_CLOSING);
        drop(closed);
        assert!(bus.try_register_request("r1".to_string()).await.is_ok());
    }

    #[tokio::test]
    async fn test_publish_and_subscribe() {
        let bus = SessionEventBus::new();

        // Publish some events
        bus.publish(Some("req-1".to_string()), MessageEvent::Ping)
            .await;
        bus.publish(
            Some("req-1".to_string()),
            MessageEvent::Finish {
                reason: "stop".to_string(),
                token_state: TokenState::default(),
            },
        )
        .await;

        // Subscribe with replay
        let (replay, replay_max_seq, _rx) = bus.subscribe(Some(0)).await.unwrap();
        assert_eq!(replay.len(), 2);
        assert_eq!(replay[0].seq, 1);
        assert_eq!(replay[1].seq, 2);
        assert_eq!(replay_max_seq, 2);
    }

    #[tokio::test]
    async fn test_subscribe_with_last_event_id() {
        let bus = SessionEventBus::new();

        bus.publish(None, MessageEvent::Ping).await;
        bus.publish(None, MessageEvent::Ping).await;
        bus.publish(None, MessageEvent::Ping).await;

        // Only get events after seq 2
        let (replay, replay_max_seq, _rx) = bus.subscribe(Some(2)).await.unwrap();
        assert_eq!(replay.len(), 1);
        assert_eq!(replay[0].seq, 3);
        assert_eq!(replay_max_seq, 3);
    }

    #[tokio::test]
    async fn test_subscribe_without_last_event_id_replays_all() {
        let bus = SessionEventBus::new();

        bus.publish(None, MessageEvent::Ping).await;
        bus.publish(None, MessageEvent::Ping).await;

        // First connect (no Last-Event-ID) should replay all buffered events
        let (replay, replay_max_seq, _rx) = bus.subscribe(None).await.unwrap();
        assert_eq!(replay.len(), 2);
        assert_eq!(replay_max_seq, 2);
    }

    #[tokio::test]
    async fn test_subscribe_with_stale_last_event_id() {
        let bus = SessionEventBus::new();

        // Buffer has seq 1..3, but client sends Last-Event-ID: 9999
        bus.publish(None, MessageEvent::Ping).await;
        bus.publish(None, MessageEvent::Ping).await;
        bus.publish(None, MessageEvent::Ping).await;

        let (replay, replay_max_seq, _rx) = bus.subscribe(Some(9999)).await.unwrap();
        // No replay events (all are below 9999)
        assert_eq!(replay.len(), 0);
        // replay_max_seq should be clamped to buf_max (3), not 9999
        assert_eq!(replay_max_seq, 3);
    }

    #[tokio::test]
    async fn test_cancel_request() {
        let bus = SessionEventBus::new();

        let (token, _) = bus.register_request("req-1".to_string()).await;
        assert!(!token.is_cancelled());

        let cancelled = bus.cancel_request("req-1").await;
        assert!(cancelled);
        assert!(token.is_cancelled());

        // Non-existent request
        let cancelled = bus.cancel_request("req-999").await;
        assert!(!cancelled);
    }

    #[tokio::test]
    async fn test_cleanup_request() {
        let bus = SessionEventBus::new();

        let (_, registration) = bus.register_request("req-1".to_string()).await;
        bus.cleanup_request("req-1", registration).await;

        // Should return false since it was cleaned up
        let cancelled = bus.cancel_request("req-1").await;
        assert!(!cancelled);
    }

    #[tokio::test]
    async fn test_request_guard_armed_drop_publishes_terminal_error_and_frees_slot() {
        let bus = std::sync::Arc::new(SessionEventBus::new());
        let (_, registration) = bus.register_request("req-dead".to_string()).await;

        // Dropped WITHOUT disarm — simulates a reply task that died (panic or
        // missed exit path) before publishing its terminal frame.
        drop(RequestGuard::new(
            bus.clone(),
            "req-dead".to_string(),
            registration,
        ));

        // The drop handler runs on a spawned task; poll until it lands.
        let mut slot_freed = false;
        let mut error_published = false;
        for _ in 0..100 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            slot_freed = bus.active_request_ids().await.is_empty();
            let (replay, _, _rx) = bus.subscribe(None).await.unwrap();
            error_published = replay.iter().any(|e| {
                e.request_id.as_deref() == Some("req-dead")
                    && matches!(&e.event, MessageEvent::Error { .. })
            });
            if slot_freed && error_published {
                break;
            }
        }
        assert!(slot_freed, "armed drop must free the request slot");
        assert!(
            error_published,
            "armed drop must publish a terminal Error frame so the UI settles"
        );
    }

    #[tokio::test]
    async fn a_request_that_never_started_frees_its_slot_quietly() {
        let bus = std::sync::Arc::new(SessionEventBus::new());
        let id = || "req-checked".to_string();
        let (_, first) = bus.try_register_request(id()).await.unwrap();
        let guard = RequestGuard::while_checking(bus.clone(), id(), first);
        assert!(bus.has_unfinished_requests().await);
        drop(guard);
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while bus.has_unfinished_requests().await {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("a hang-up frees the slot");

        let (_, second) = bus.try_register_request(id()).await.unwrap();
        RequestGuard::while_checking(bus.clone(), id(), second)
            .release()
            .await;
        assert!(!bus.has_unfinished_requests().await, "freed at once");
        // A released guard must not free the slot of the same request sent again.
        bus.try_register_request(id()).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(bus.has_unfinished_requests().await);
        let (replay, _, _rx) = bus.subscribe(None).await.unwrap();
        assert!(replay.is_empty(), "nothing had started");
    }

    #[tokio::test]
    async fn a_dropped_unstarted_guard_does_not_leave_a_replaced_turn_behind() {
        let bus = std::sync::Arc::new(SessionEventBus::new());
        let (_, a) = bus.try_register_request("a".to_string()).await.unwrap();
        let guard = RequestGuard::while_checking(bus.clone(), "a".to_string(), a);
        stop_and_store(&bus, "a", a).await;
        let (_, b) = bus.try_register_request("b".to_string()).await.unwrap();

        drop(guard);
        bus.cleanup_request("b", b).await;

        // The drop handler runs on a spawned task.
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while bus.has_unfinished_requests().await {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("a hang-up forgets a turn that was replaced");
        let (replay, _, _rx) = bus.subscribe(None).await.unwrap();
        assert!(replay.is_empty(), "nothing had started");
    }

    #[tokio::test]
    async fn test_request_guard_disarmed_drop_publishes_nothing() {
        let bus = std::sync::Arc::new(SessionEventBus::new());
        let mut guard = RequestGuard::new(bus.clone(), "req-ok".to_string(), 1);
        guard.disarm();
        drop(guard);

        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let (replay, _, _rx) = bus.subscribe(None).await.unwrap();
        assert!(
            replay.is_empty(),
            "disarmed drop must not publish a spurious Error after a real terminal"
        );
    }

    #[tokio::test]
    async fn test_current_tool_set_clear_and_cleanup() {
        let bus = SessionEventBus::new();

        // Starts with no tool in flight.
        assert_eq!(bus.current_tool().await, None);

        // Set on tool start, cleared on tool complete (#84).
        let (_, registration) = bus.register_request("req-1".to_string()).await;
        bus.set_current_tool(registration, Some("read_file".to_string()))
            .await;
        assert_eq!(bus.current_tool().await, Some("read_file".to_string()));
        bus.set_current_tool(registration, None).await;
        assert_eq!(bus.current_tool().await, None);

        // cleanup_request must never leave a stale tool name behind.
        bus.set_current_tool(registration, Some("search_memory".to_string()))
            .await;
        bus.cleanup_request("req-1", registration).await;
        assert_eq!(bus.current_tool().await, None);
    }

    #[tokio::test]
    async fn a_cancelled_turns_cleanup_leaves_the_next_turn_alone() {
        let bus = SessionEventBus::new();
        let (_, a) = bus.try_register_request("a".to_string()).await.unwrap();
        stop_and_store(&bus, "a", a).await;
        let (_, b) = bus.try_register_request("b".to_string()).await.unwrap();
        bus.set_current_tool(b, Some("shell".to_string())).await;

        bus.cleanup_request("a", a).await;

        assert_eq!(bus.current_tool().await, Some("shell".to_string()));
    }

    #[tokio::test]
    async fn a_resent_request_id_keeps_its_slot_when_the_old_task_ends() {
        let bus = SessionEventBus::new();
        let (_, old) = bus.try_register_request("x".to_string()).await.unwrap();
        stop_and_store(&bus, "x", old).await;
        let (token, _) = bus.try_register_request("x".to_string()).await.unwrap();

        bus.cleanup_request("x", old).await;

        // Before the cancel below, which would let "y" in.
        assert!(bus.try_register_request("y".to_string()).await.is_err());
        assert!(bus.cancel_request("x").await);
        assert!(token.is_cancelled());
    }

    #[tokio::test]
    async fn a_replaced_cancelled_turn_still_counts_as_unfinished() {
        let bus = SessionEventBus::new();
        let (_, a) = bus.try_register_request("a".to_string()).await.unwrap();
        stop_and_store(&bus, "a", a).await;
        let (_, b) = bus.try_register_request("b".to_string()).await.unwrap();
        assert_eq!(bus.active_request_ids().await, vec!["b".to_string()]);

        bus.cleanup_request("b", b).await;
        assert!(bus.has_unfinished_requests().await);
        assert!(bus.active_request_ids().await.is_empty());

        bus.cleanup_request("a", a).await;
        assert!(!bus.has_unfinished_requests().await);
    }

    #[tokio::test]
    async fn a_single_turn_leaves_nothing_behind() {
        let bus = SessionEventBus::new();
        let (_, a) = bus.try_register_request("a".to_string()).await.unwrap();
        bus.set_current_tool(a, Some("shell".to_string())).await;

        bus.cleanup_request("a", a).await;

        assert_eq!(bus.current_tool().await, None);
        assert!(!bus.has_unfinished_requests().await);
        assert!(bus.try_register_request("b".to_string()).await.is_ok());
    }

    #[tokio::test]
    async fn a_second_cleanup_of_one_registration_is_harmless() {
        let bus = SessionEventBus::new();
        let (_, first) = bus.try_register_request("x".to_string()).await.unwrap();
        bus.cleanup_request("x", first).await;
        bus.cleanup_request("x", first).await;
        assert!(!bus.has_unfinished_requests().await);

        // Nor does a late one touch the next turn, even with the same id.
        let (_, second) = bus.try_register_request("x".to_string()).await.unwrap();
        bus.set_current_tool(second, Some("shell".to_string()))
            .await;

        bus.cleanup_request("x", first).await;

        assert_eq!(bus.current_tool().await, Some("shell".to_string()));
        assert!(bus.cancel_request("x").await);
        assert!(bus.has_unfinished_requests().await);
    }

    #[tokio::test]
    async fn a_replaced_turn_cannot_change_the_next_turns_tool() {
        let bus = SessionEventBus::new();
        let (_, a) = bus.try_register_request("a".to_string()).await.unwrap();
        stop_and_store(&bus, "a", a).await;
        let (_, b) = bus.try_register_request("b".to_string()).await.unwrap();
        bus.set_current_tool(b, Some("shell".to_string())).await;

        bus.set_current_tool(a, Some("read_file".to_string())).await;
        bus.set_current_tool(a, None).await;

        assert_eq!(bus.current_tool().await, Some("shell".to_string()));
    }

    #[tokio::test]
    async fn a_replaced_turns_tool_name_is_cleared_when_it_is_replaced() {
        let bus = SessionEventBus::new();
        let (_, a) = bus.try_register_request("a".to_string()).await.unwrap();
        bus.set_current_tool(a, Some("shell".to_string())).await;
        stop_and_store(&bus, "a", a).await;

        let (_, b) = bus.try_register_request("b".to_string()).await.unwrap();
        assert_eq!(bus.current_tool().await, None);

        bus.set_current_tool(a, Some("read_file".to_string())).await;
        assert_eq!(bus.current_tool().await, None);

        bus.set_current_tool(b, Some("edit".to_string())).await;
        assert_eq!(bus.current_tool().await, Some("edit".to_string()));
        bus.cleanup_request("a", a).await;
        assert_eq!(bus.current_tool().await, Some("edit".to_string()));
    }

    #[tokio::test]
    async fn a_tool_name_does_not_outlive_its_turn_when_the_next_turn_ends_first() {
        let bus = SessionEventBus::new();
        let (_, a) = bus.try_register_request("a".to_string()).await.unwrap();
        bus.set_current_tool(a, Some("shell".to_string())).await;
        stop_and_store(&bus, "a", a).await;
        let (_, b) = bus.try_register_request("b".to_string()).await.unwrap();

        bus.cleanup_request("b", b).await;

        assert_eq!(bus.current_tool().await, None);
        assert!(bus.has_unfinished_requests().await, "a has not ended");
    }

    #[tokio::test]
    async fn a_delete_marks_a_replaced_turn() {
        let bus = SessionEventBus::new();
        let (_, a) = bus.try_register_request("a".to_string()).await.unwrap();
        stop_and_store(&bus, "a", a).await;
        let (_, b) = bus.try_register_request("b".to_string()).await.unwrap();
        assert!(!bus.is_cancelled_for_delete(a).await, "only replaced");

        let _closed = bus.cancel_all_requests_for_delete().await;
        assert!(bus.is_cancelled_for_delete(a).await);
        assert!(bus.is_cancelled_for_delete(b).await);

        bus.cleanup_request("b", b).await;
        assert!(bus.has_unfinished_requests().await);
        assert!(bus.is_cancelled_for_delete(a).await);
        bus.cleanup_request("a", a).await;
        assert!(!bus.has_unfinished_requests().await);
    }

    #[tokio::test]
    async fn a_delete_marks_a_replaced_turn_that_shares_its_id() {
        let bus = SessionEventBus::new();
        let (_, a) = bus.try_register_request("x".to_string()).await.unwrap();
        stop_and_store(&bus, "x", a).await;
        let (_, b) = bus.try_register_request("x".to_string()).await.unwrap();

        let _closed = bus.cancel_all_requests_for_delete().await;
        assert!(bus.is_cancelled_for_delete(a).await);
        assert!(bus.is_cancelled_for_delete(b).await);

        bus.cleanup_request("x", b).await;
        assert!(bus.has_unfinished_requests().await);
        assert!(bus.is_cancelled_for_delete(a).await);
        bus.cleanup_request("x", a).await;
        assert!(!bus.has_unfinished_requests().await);
    }

    /// The delete failed, so the session stays: a later turn that reuses the
    /// replaced turn's id must keep its Brain capture.
    #[tokio::test]
    async fn a_failed_delete_leaves_no_mark_on_a_replaced_turns_id() {
        let bus = SessionEventBus::new();
        let (_, a) = bus.try_register_request("a".to_string()).await.unwrap();
        stop_and_store(&bus, "a", a).await;
        let (_, b) = bus.try_register_request("b".to_string()).await.unwrap();
        let closed = bus.cancel_all_requests_for_delete().await;
        assert!(bus.is_cancelled_for_delete(a).await);

        drop(closed);
        bus.record_stored(b).await;

        let (_, later) = bus.try_register_request("a".to_string()).await.unwrap();
        assert!(!bus.is_cancelled_for_delete(later).await);
    }

    /// The delete met two turns that shared an id, and failed. A later turn
    /// with that id must keep its Brain capture.
    #[tokio::test]
    async fn a_failed_delete_does_not_mark_a_later_turn_that_shares_the_id() {
        let bus = SessionEventBus::new();
        let (_, first) = bus.try_register_request("x".to_string()).await.unwrap();
        stop_and_store(&bus, "x", first).await;
        let (_, second) = bus.try_register_request("x".to_string()).await.unwrap();

        let closed = bus.cancel_all_requests_for_delete().await;
        assert!(bus.is_cancelled_for_delete(first).await);
        assert!(bus.is_cancelled_for_delete(second).await);

        drop(closed);
        bus.cleanup_request("x", first).await;
        bus.cleanup_request("x", second).await;

        let (_, later) = bus.try_register_request("x".to_string()).await.unwrap();
        assert!(!bus.is_cancelled_for_delete(later).await);
    }

    #[tokio::test]
    async fn a_delete_mark_ends_with_its_turn() {
        let bus = SessionEventBus::new();
        let (_, replaced) = bus.try_register_request("a".to_string()).await.unwrap();
        stop_and_store(&bus, "a", replaced).await;
        let (_, active) = bus.try_register_request("b".to_string()).await.unwrap();
        let _closed = bus.cancel_all_requests_for_delete().await;

        bus.cleanup_request("b", active).await;
        assert!(!bus.is_cancelled_for_delete(active).await);
        assert!(bus.is_cancelled_for_delete(replaced).await, "still ending");

        bus.cleanup_request("a", replaced).await;
        assert!(!bus.is_cancelled_for_delete(replaced).await);
    }

    /// The person will retry the delete, so the turns that it cancelled stay
    /// marked until they end.
    #[tokio::test]
    async fn a_failed_delete_leaves_the_turns_it_cancelled_marked() {
        let bus = SessionEventBus::new();
        let (_, a) = bus.try_register_request("a".to_string()).await.unwrap();
        stop_and_store(&bus, "a", a).await;
        let (_, b) = bus.try_register_request("b".to_string()).await.unwrap();
        let closed = bus.cancel_all_requests_for_delete().await;

        drop(closed);
        assert!(bus.is_cancelled_for_delete(a).await, "was replaced");
        assert!(bus.is_cancelled_for_delete(b).await, "was active");

        bus.record_stored(b).await;
        let (_, later) = bus.try_register_request("c".to_string()).await.unwrap();
        assert!(!bus.is_cancelled_for_delete(later).await);
        assert!(bus.is_cancelled_for_delete(b).await, "now replaced too");
    }

    #[tokio::test]
    async fn a_failed_delete_does_not_reopen_the_bus_under_another() {
        let bus = SessionEventBus::new();
        let first = bus.cancel_all_requests_for_delete().await;
        let second = bus.cancel_all_requests_for_delete().await;

        drop(first);
        let refused = bus.try_register_request("a".to_string()).await;
        assert_eq!(refused.unwrap_err(), SESSION_CLOSING);

        drop(second);
        assert!(bus.try_register_request("a".to_string()).await.is_ok());
    }

    #[tokio::test]
    async fn a_refused_registration_keeps_the_live_turns_tool_name() {
        let bus = SessionEventBus::new();
        let (_, a) = bus.try_register_request("a".to_string()).await.unwrap();
        stop_and_store(&bus, "a", a).await;
        let (_, b) = bus.try_register_request("b".to_string()).await.unwrap();
        bus.set_current_tool(b, Some("shell".to_string())).await;

        // Refused with a replaced turn still ending, then without one.
        assert!(bus.try_register_request("c".to_string()).await.is_err());
        assert_eq!(bus.current_tool().await, Some("shell".to_string()));
        bus.cleanup_request("a", a).await;
        assert!(bus.try_register_request("c".to_string()).await.is_err());
        assert_eq!(bus.current_tool().await, Some("shell".to_string()));
    }
}
