//! What the running model step has done so far, kept outside the reply stream.
//!
//! The reply loop is a stream, and Stop ends it by dropping it: no line after
//! the `yield` or `await` it stands at runs again. So the loop writes here
//! BEFORE each of them, and whoever holds the step can still store a true
//! record: what was said, which tools ran, and what they answered.
//!
//! The daemon makes a step for its turn ([`OpenStep::new`]), drops the stream
//! on Stop and then calls [`OpenStep::close`]. Every other caller gets a
//! private one that dies with its stream, and with it the calls that run.

use super::agent::{
    coalesce_turn_messages, tool_call_history, ToolCallHistory, ToolStream, ToolStreamItem,
};
use crate::conversation::message::{Message, ToolRequest};
use crate::conversation::Conversation;
use crate::mcp_utils::ToolResult;
use crate::session::SessionManager;
use anyhow::Result;
use futures::stream::{BoxStream, SelectAll};
use futures::StreamExt;
use rmcp::model::{CallToolResult, Content};
use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// How long after Stop a started call may go on, to see the cancel, tell its
/// server and return what it has.
const STOP_GRACE: Duration = Duration::from_secs(1);

fn stopped(started: bool, by_owner: bool) -> CallToolResult {
    CallToolResult::error(vec![Content::text(match (started, by_owner) {
        (false, true) => "Stopped by the owner before it ran.",
        (true, true) => "Stopped by the owner while it ran. It may have done part of its work.",
        // A private step can also be cancelled by a time limit or a program.
        (false, false) => "Stopped before it ran.",
        (true, false) => "Stopped while it ran. It may have done part of its work.",
    })])
}

enum CallState {
    NotStarted,
    Started,
    Answered(ToolResult<CallToolResult>),
}

/// One occurrence of a call in the model's answer. A provider can repeat an
/// id, so the place in the answer tells the calls apart, not the id.
struct Call {
    request: ToolRequest,
    state: CallState,
    /// The message that will carry the answer, made when the call was asked.
    answer: Message,
    /// Whether [`OpenStep::call`] has given this occurrence away.
    taken: bool,
}

/// The tool-calling answer whose calls are not all answered yet.
struct OpenCalls {
    response: Message,
    calls: Vec<Call>,
}

#[derive(Default)]
struct Record {
    /// What the loop will store, in order, without the calls in `open`.
    messages: Conversation,
    /// `messages` has its stored shape; what is added now stays on its own.
    folded: bool,
    open: Option<OpenCalls>,
}

type RunningCall = BoxStream<'static, (String, ToolStreamItem<ToolResult<CallToolResult>>)>;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// See the module's own description. A clone is the same step.
#[derive(Clone)]
pub struct OpenStep {
    record: Arc<Mutex<Record>>,
    /// The dispatched calls. They live here and not in the reply stream, so
    /// that dropping the stream does not drop them.
    running: Arc<Mutex<SelectAll<RunningCall>>>,
    /// Held while the step is stored.
    storing: Arc<tokio::sync::Mutex<()>>,
    /// The owner's chat holds the step and closes it after a Stop.
    outlives_stream: bool,
}

impl Default for OpenStep {
    fn default() -> Self {
        Self::new()
    }
}

impl OpenStep {
    /// A step for a turn that only its owner stops. The caller drops the reply
    /// stream when they do, and then calls [`Self::close`].
    pub fn new() -> Self {
        Self {
            record: Arc::default(),
            running: Arc::new(Mutex::new(SelectAll::new())),
            storing: Arc::default(),
            outlives_stream: true,
        }
    }

    /// A step that nobody holds but the reply stream.
    pub(crate) fn private() -> Self {
        Self {
            outlives_stream: false,
            ..Self::new()
        }
    }

    pub(crate) fn outlives_stream(&self) -> bool {
        self.outlives_stream
    }

    /// Forget the last step: the loop starts the next one.
    pub(crate) fn begin(&self) {
        *lock(&self.record) = Record::default();
    }

    pub(crate) fn push(&self, message: Message) {
        lock(&self.record).messages.push(message);
    }

    pub(crate) fn messages(&self) -> Vec<Message> {
        lock(&self.record).messages.messages().clone()
    }

    pub(crate) fn set_messages(&self, messages: Vec<Message>) {
        lock(&self.record).messages = Conversation::new_unvalidated(messages);
    }

    /// Give the messages the shape they are stored in, once. Returns how many
    /// were merged.
    pub(crate) fn fold(&self) -> usize {
        let mut record = lock(&self.record);
        if record.folded {
            return 0;
        }
        let (folded, merges) = coalesce_turn_messages(record.messages.messages().clone());
        record.messages = Conversation::new_unvalidated(folded);
        record.folded = true;
        merges
    }

    /// The model asked for tools: `requests` are the calls of `response`, in
    /// the order in which they are stored.
    pub(crate) fn begin_calls<'a>(
        &self,
        response: Message,
        requests: impl Iterator<Item = &'a ToolRequest>,
    ) {
        let calls = requests
            .map(|request| Call {
                request: request.clone(),
                state: CallState::NotStarted,
                answer: Message::user().with_generated_id(),
                taken: false,
            })
            .collect();
        lock(&self.record).open = Some(OpenCalls { response, calls });
    }

    /// The occurrence of `request` that whoever handles it writes to. Each is
    /// given away once, so ask once per request.
    pub(crate) fn call(&self, request: &ToolRequest, stop: &Option<CancellationToken>) -> CallSlot {
        let mut record = lock(&self.record);
        let mut calls = record.open.iter_mut().flat_map(|open| &mut open.calls);
        let index = calls.position(|call| {
            let found = !call.taken && call.request == *request;
            call.taken |= found;
            found
        });
        CallSlot {
            at: index.map(|index| (Arc::clone(&self.record), index)),
            stop: stop.clone(),
            by_owner: self.outlives_stream,
        }
    }

    /// Take over a dispatched call. It is not polled yet, so a call that waits
    /// for its first poll has not started.
    pub(crate) fn run(&self, slot: CallSlot, (request_id, stream): (String, ToolStream)) {
        let stream = stream.map(move |item| {
            if let ToolStreamItem::Result(result) = &item {
                slot.answer(result);
            }
            (request_id.clone(), item)
        });
        lock(&self.running).push(stream.boxed());
    }

    /// The next notification or result of the calls that run, by request id;
    /// `None` when all have ended.
    pub(crate) async fn next_item(
        &self,
    ) -> Option<(String, ToolStreamItem<ToolResult<CallToolResult>>)> {
        futures::future::poll_fn(|cx| lock(&self.running).poll_next_unpin(cx)).await
    }

    /// End the calls of the answer in hand. Each comes back with the message
    /// that asks for it and the one that answers it, or with `None` if it did
    /// not parse; the caller adds them to the step in this order. Text and
    /// reasoning that no call carries are added here.
    ///
    /// A call without an answer gets one that says so, and is dropped if it
    /// still runs.
    pub(crate) fn take_calls(
        &self,
        was_stopped: bool,
    ) -> Vec<(ToolRequest, Option<(Message, Message)>)> {
        // In two statements: the drop of a call may take a while.
        let ended = std::mem::take(&mut *lock(&self.running));
        drop(ended);
        let mut record = lock(&self.record);
        let Some(OpenCalls { response, calls }) = record.open.take() else {
            return Vec::new();
        };
        let mut pending: Vec<Message> = std::mem::take(&mut record.messages).into_iter().collect();
        let requests: Vec<&ToolRequest> = calls.iter().map(|call| &call.request).collect();
        let ToolCallHistory { lead, calls: asked } =
            tool_call_history(&mut pending, &response, &requests);
        record.messages = Conversation::new_unvalidated(pending);
        if let Some(lead) = lead {
            record.messages.push(lead);
        }
        drop(record);

        let mut closed = Vec::with_capacity(calls.len());
        for (call, asked) in calls.into_iter().zip(asked) {
            let result = match call.state {
                CallState::Answered(result) => with_owner_notice(&call.request.id, result),
                CallState::NotStarted | CallState::Started if was_stopped => {
                    let started = matches!(call.state, CallState::Started);
                    Ok(stopped(started, self.outlives_stream))
                }
                CallState::NotStarted => Ok(CallToolResult::error(vec![Content::text(
                    "This call did not run.",
                )])),
                CallState::Started => Ok(CallToolResult::error(vec![Content::text(
                    "This call ended without a result.",
                )])),
            };
            let mut answer = call.answer;
            answer.add_tool_response_with_metadata(
                call.request.id.clone(),
                result,
                call.request.metadata.as_ref(),
            );
            closed.push((call.request, asked.map(|asked| (asked, answer))));
        }
        closed
    }

    /// After a Stop: answer the calls in the step's messages that have no
    /// answer there. An outside agent (`ToolRequest::is_externally_dispatched`)
    /// runs its calls itself and sends request and result as messages, so the
    /// result of one that still ran does not come any more.
    pub(crate) fn answer_outside_calls(&self) {
        let mut record = lock(&self.record);
        let messages: Vec<Message> = std::mem::take(&mut record.messages).into_iter().collect();
        let answered: HashSet<String> = messages
            .iter()
            .flat_map(Message::get_tool_response_ids)
            .map(str::to_string)
            .collect();
        for message in messages {
            let mut answer = Message::user().with_generated_id();
            for request in message.content.iter().filter_map(|c| c.as_tool_request()) {
                if !answered.contains(&request.id) {
                    answer.add_tool_response_with_metadata(
                        request.id.clone(),
                        Ok(stopped(true, self.outlives_stream)),
                        request.metadata.as_ref(),
                    );
                }
            }
            record.messages.push(message);
            if !answer.content.is_empty() {
                record.messages.push(answer);
            }
        }
    }

    /// Store the step, all of it or nothing, and forget it.
    ///
    /// In a task of its own: a stream that is dropped at this `await` cuts
    /// nothing off. The lock and the emptied record make sure that the store
    /// after a Stop does not write a second time what this one wrote.
    pub(crate) async fn store(
        &self,
        session_manager: &Arc<SessionManager>,
        session_id: &str,
    ) -> Result<()> {
        // Not `running`: this task may outlive a private step's stream, and
        // that drop has to end the step's calls.
        let record = Arc::clone(&self.record);
        let storing = Arc::clone(&self.storing);
        let session_manager = Arc::clone(session_manager);
        let session_id = session_id.to_string();
        let stored = tokio::spawn(async move {
            let _one_at_a_time = storing.lock().await;
            let messages = lock(&record).messages.messages().clone();
            if !messages.is_empty() {
                session_manager.add_messages(&session_id, &messages).await?;
                lock(&record).messages = Conversation::default();
            }
            anyhow::Ok(())
        });
        stored.await?
    }

    /// The reply ended with an error. Store the step if it is complete: an
    /// error in the bookkeeping after it must not cost the transcript.
    pub(crate) async fn store_if_complete(
        &self,
        session_manager: &Arc<SessionManager>,
        session_id: &str,
    ) {
        if lock(&self.record).open.is_some() {
            return;
        }
        self.fold();
        if let Err(e) = self.store(session_manager, session_id).await {
            tracing::warn!("Failed to store the step of a reply that failed: {e}");
        }
    }

    /// Close the step after a Stop, once the reply stream is dropped: from
    /// then on nothing of the turn can start. Calls that had started get a
    /// moment to end; then the step is stored with an answer for every call.
    /// Does nothing if the loop had stored it.
    ///
    /// The calls are polled in the caller's task, so call this where the turn
    /// itself ran: its limits (`owner_gate::scope`) hold for them too.
    pub async fn close(
        &self,
        session_manager: &Arc<SessionManager>,
        session_id: &str,
    ) -> Result<()> {
        // A store that the loop had begun ends first.
        drop(self.storing.lock().await);
        let ends = async { while self.next_item().await.is_some() {} };
        let _ = tokio::time::timeout(STOP_GRACE, ends).await;
        for (asked, answer) in self.take_calls(true).into_iter().filter_map(|call| call.1) {
            self.push(asked);
            self.push(answer);
        }
        self.answer_outside_calls();
        self.fold();
        self.store(session_manager, session_id).await
    }
}

/// A call that passed on the owner's own instruction (no prompt) says so
/// afterwards, in its result: one quiet line the owner sees.
fn with_owner_notice(
    request_id: &str,
    mut result: ToolResult<CallToolResult>,
) -> ToolResult<CallToolResult> {
    if let Some(notice) = crate::security::owner_quote::take_notice(request_id) {
        if let Ok(result) = result.as_mut() {
            if result.is_error != Some(true) {
                let line = format!("[Permagent] {notice}");
                result.content.push(Content::text(line));
            }
        }
    }
    result
}

/// One call of the step, for the code that runs it. It sits inside the call's
/// own future, so it holds the record only: with `running`, which owns that
/// future, neither would ever be dropped.
#[derive(Clone)]
pub(crate) struct CallSlot {
    at: Option<(Arc<Mutex<Record>>, usize)>,
    stop: Option<CancellationToken>,
    by_owner: bool,
}

impl CallSlot {
    /// For a call that belongs to no step.
    pub(crate) fn none() -> Self {
        Self {
            at: None,
            stop: None,
            by_owner: false,
        }
    }

    fn is_stopped(&self) -> bool {
        self.stop.as_ref().is_some_and(|stop| stop.is_cancelled())
    }

    fn update(&self, change: impl FnOnce(&mut CallState)) {
        let Some((record, index)) = &self.at else {
            return;
        };
        let mut record = lock(record);
        if let Some(call) = record.open.as_mut().and_then(|o| o.calls.get_mut(*index)) {
            change(&mut call.state);
        }
    }

    /// Ask this once, where the call begins to do something, and do it only on
    /// `true`: after a Stop nothing starts.
    pub(crate) fn start(&self) -> bool {
        if self.is_stopped() {
            return false;
        }
        self.update(|state| *state = CallState::Started);
        true
    }

    /// The result of a call that [`Self::start`] kept from starting.
    pub(crate) fn not_started(&self) -> CallToolResult {
        stopped(false, self.by_owner)
    }

    /// The call has its result. The first one counts, but not an error after a
    /// Stop: a call that sees the cancel ends with one, and it does not say
    /// whether the tool had begun its work.
    pub(crate) fn answer(&self, result: &ToolResult<CallToolResult>) {
        if result.is_err() && self.is_stopped() {
            return;
        }
        self.update(|state| {
            if !matches!(state, CallState::Answered(_)) {
                *state = CallState::Answered(result.clone());
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::super::agent::tool_stream;
    use super::*;
    use crate::config::GooseMode;
    use crate::conversation::message::MessageContent;
    use crate::session::SessionType;
    use rmcp::model::{CallToolRequestParams, ErrorCode, ErrorData, RawContent};
    use std::future::Future;

    struct Chat {
        _root: tempfile::TempDir,
        sessions: Arc<SessionManager>,
        id: String,
    }

    impl Chat {
        async fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            let sessions = Arc::new(SessionManager::new(root.path().to_path_buf()));
            let session = sessions
                .create_session(
                    root.path().to_path_buf(),
                    "a step".to_string(),
                    SessionType::User,
                    GooseMode::Auto,
                )
                .await
                .unwrap();
            Self {
                _root: root,
                sessions,
                id: session.id,
            }
        }

        /// One line per stored message: `role: what it says`.
        async fn stored(&self) -> Vec<String> {
            let (_, chat) = self.sessions.read_history(&self.id).await.unwrap();
            let line = |message: &Message| {
                let parts = message.content.iter().map(|content| match content {
                    MessageContent::Text(text) => text.text.clone(),
                    MessageContent::ToolRequest(call) => format!("call {}", call.id),
                    MessageContent::ToolResponse(answer) => {
                        let result = answer.tool_result.as_ref().expect("a result");
                        match &result.content[0].raw {
                            RawContent::Text(text) => format!("{} = {}", answer.id, text.text),
                            other => panic!("unexpected answer {other:?}"),
                        }
                    }
                    other => panic!("unexpected content {other:?}"),
                });
                parts.collect::<Vec<_>>().join(" + ")
            };
            chat.messages().iter().map(line).collect()
        }
    }

    fn request(id: &str) -> ToolRequest {
        let asked = Message::assistant()
            .with_tool_request(id, Ok(CallToolRequestParams::new("developer__shell")));
        match asked.content.into_iter().next() {
            Some(MessageContent::ToolRequest(request)) => request,
            _ => unreachable!(),
        }
    }

    fn asking(text: &str, requests: &[ToolRequest]) -> Message {
        requests
            .iter()
            .fold(Message::assistant().with_text(text), |message, request| {
                message.with_content(MessageContent::ToolRequest(request.clone()))
            })
    }

    fn says(text: &str) -> ToolResult<CallToolResult> {
        Ok(CallToolResult::success(vec![Content::text(text)]))
    }

    /// Dispatch a call the way the loop does: `work` begins at the first poll.
    fn dispatch(
        step: &OpenStep,
        request: &ToolRequest,
        stop: &CancellationToken,
        work: impl Future<Output = ToolResult<CallToolResult>> + Send + 'static,
    ) {
        let slot = step.call(request, &Some(stop.clone()));
        let starting = slot.clone();
        let result = async move {
            match starting.start() {
                true => work.await,
                false => Ok(starting.not_started()),
            }
        };
        let stream = tool_stream(Box::new(futures::stream::empty()), result);
        step.run(slot, (request.id.clone(), stream));
    }

    /// One call has ended, one runs, one was never polled, one was still to be
    /// dispatched. Two share an id: a provider can repeat one.
    #[tokio::test]
    async fn every_call_of_a_stopped_step_has_its_own_answer() {
        let chat = Chat::new().await;
        let step = OpenStep::new();
        let stop = CancellationToken::new();
        let requests = ["a", "same", "same", "c"].map(request);
        step.begin();
        step.push(Message::assistant().with_text("Let me "));
        step.begin_calls(asking("look.", &requests), requests.iter());

        dispatch(&step, &requests[0], &stop, async { says("done") });
        assert!(step.next_item().await.is_some());
        let cancel = stop.clone();
        dispatch(&step, &requests[1], &stop, async move {
            cancel.cancelled().await;
            let text = "operation cancelled".to_string();
            Err(ErrorData::new(ErrorCode::INTERNAL_ERROR, text, None))
        });
        let running = step.next_item();
        assert!(futures::poll!(std::pin::pin!(running)).is_pending());
        dispatch(&step, &requests[2], &stop, async { says("it ran") });
        stop.cancel();
        step.close(&chat.sessions, &chat.id).await.unwrap();

        let stored = chat.stored().await;
        assert_eq!(stored.len(), 8, "{stored:?}");
        assert!(stored[0].contains("Let me"), "{stored:?}");
        let calls: String = stored.join("\n");
        assert_eq!(calls.matches("call same").count(), 2, "{stored:?}");
        let while_it_ran =
            "same = Stopped by the owner while it ran. It may have done part of its work.";
        assert_eq!(stored[1], "a = done");
        assert_eq!(stored[3], while_it_ran);
        assert_eq!(stored[5], "same = Stopped by the owner before it ran.");
        assert_eq!(stored[7], "c = Stopped by the owner before it ran.");

        // Nothing is left to store.
        step.close(&chat.sessions, &chat.id).await.unwrap();
        assert_eq!(chat.stored().await, stored);
    }

    #[tokio::test]
    async fn a_result_that_is_ready_wins_over_the_stop() {
        let chat = Chat::new().await;
        let step = OpenStep::new();
        let stop = CancellationToken::new();
        let requests = [request("a")];
        step.begin_calls(asking("", &requests), requests.iter());
        let (ready, work) = tokio::sync::oneshot::channel();
        dispatch(
            &step,
            &requests[0],
            &stop,
            async move { work.await.unwrap() },
        );
        let running = step.next_item();
        assert!(futures::poll!(std::pin::pin!(running)).is_pending());

        stop.cancel();
        ready.send(says("the mail was sent")).unwrap();
        step.close(&chat.sessions, &chat.id).await.unwrap();

        let stored = chat.stored().await;
        assert_eq!(stored.last().unwrap(), "a = the mail was sent");
    }

    /// An outside agent sends a call as one message and its result as a later
    /// one. The result of the second call had not come yet.
    #[tokio::test]
    async fn an_outside_call_without_its_result_gets_an_answer() {
        let chat = Chat::new().await;
        let step = OpenStep::new();
        step.begin();
        step.push(asking("First.", &[request("a")]));
        step.push(Message::user().with_tool_response("a", says("done")));
        step.push(asking("Then.", &[request("b")]));
        step.push(Message::assistant().with_text("Meanwhile"));

        step.close(&chat.sessions, &chat.id).await.unwrap();

        let stored = [
            "First. + call a",
            "a = done",
            "Then. + call b",
            "b = Stopped by the owner while it ran. It may have done part of its work.",
            "Meanwhile",
        ];
        assert_eq!(chat.stored().await, stored);
    }

    /// Stop drops the stream while the loop stores the step. The lock of the
    /// database holds that store in the middle.
    #[tokio::test]
    async fn a_step_is_stored_once_when_its_stream_is_dropped_during_the_store() {
        let chat = Chat::new().await;
        let pool = chat.sessions.pool_clone().await.unwrap();
        let step = OpenStep::new();
        step.push(Message::assistant().with_text("said once"));

        let writer = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        {
            let mut storing = std::pin::pin!(step.store(&chat.sessions, &chat.id));
            assert!(futures::poll!(storing.as_mut()).is_pending());
            while step.storing.try_lock().is_ok() {
                tokio::task::yield_now().await;
            }
        }
        let mut closing = std::pin::pin!(step.close(&chat.sessions, &chat.id));
        assert!(futures::poll!(closing.as_mut()).is_pending());
        writer.rollback().await.unwrap();
        closing.await.unwrap();

        assert_eq!(chat.stored().await, ["said once"]);
    }

    /// The other half of the design: a caller that only drops its stream ends
    /// what its tools had started, so nothing may hold a private step's calls.
    #[tokio::test]
    async fn a_running_call_ends_with_a_dropped_private_step() {
        let step = OpenStep::private();
        let stop = CancellationToken::new();
        let requests = [request("a")];
        step.begin_calls(asking("", &requests), requests.iter());
        let (process, process_is_dead) = tokio::sync::oneshot::channel::<()>();
        dispatch(&step, &requests[0], &stop, async move {
            let _process = process;
            std::future::pending().await
        });
        let running = step.next_item();
        assert!(futures::poll!(std::pin::pin!(running)).is_pending());

        drop(step);

        assert!(process_is_dead.await.is_err());
    }
}
