//! Stop, through the real `routes::configure` and a stand-in model: the chat
//! keeps what was done, says so of every call, and starts nothing new.

use std::collections::VecDeque;
use std::convert::Infallible;
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::{to_bytes, Body, BodyDataStream, Bytes};
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{Request, StatusCode};
use axum::response::Response;
use axum::Router;
use futures::{stream, StreamExt};
use permagent::agents::{AgentEvent, ExtensionConfig, OpenStep, SessionConfig};
use permagent::config::{remove_extension, set_extension, ExtensionEntry, GooseMode};
use permagent::conversation::message::Message;
use permagent::session::SessionType;
use permagent_daemon as daemon;
use serde_json::{json, Value};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

const NOT_STARTED: &str = "Stopped by the owner before it ran.";
const WHILE_IT_RAN: &str = "Stopped by the owner while it ran. It may have done part of its work.";

/// Every wait here ends with a signal. This only ends a test that hangs.
async fn soon<T>(what: &str, wait: impl Future<Output = T>) -> T {
    let limit = Duration::from_secs(30);
    let ended = tokio::time::timeout(limit, wait).await;
    ended.unwrap_or_else(|_| panic!("waited in vain for {what}"))
}

/// For what gives no signal: a file, a row.
async fn until<T>(what: &str, mut found: impl AsyncFnMut() -> Option<T>) -> T {
    soon(what, async {
        loop {
            if let Some(found) = found().await {
                return found;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
}

/// What the newest instruction in a request asks the model to do:
/// - `CALL <id> <tool> <json>`, one per line: these calls in one answer;
/// - `HALF`: half an answer, and then silence;
/// - `PLAIN`, and after the results of its calls: `done`.
///
/// A request for a summary is never answered.
#[derive(Clone, Default)]
struct Model {
    /// The requests of the turns, oldest first.
    asked: Arc<Mutex<Vec<Value>>>,
    summary_asked: Arc<Notify>,
    /// The daemon has hung up on that request.
    summary_dropped: Arc<Notify>,
}

struct SignalOnDrop(Arc<Notify>);

impl Drop for SignalOnDrop {
    fn drop(&mut self) {
        self.0.notify_one();
    }
}

fn instruction(body: &Value) -> String {
    for message in body["messages"].as_array().into_iter().flatten().rev() {
        for block in message["content"].as_array().into_iter().flatten().rev() {
            if block["type"] == "tool_result" {
                return "PLAIN".to_string();
            }
            let said = block["text"].as_str().unwrap_or_default();
            if ["CALL ", "HALF", "PLAIN"].iter().any(|m| said.contains(m)) {
                return said.to_string();
            }
        }
    }
    String::new()
}

async fn answer(State(model): State<Model>, body: Bytes) -> Response {
    let text = String::from_utf8_lossy(&body).into_owned();
    let body: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    if text.contains("Please summarize the conversation history") {
        let _dropped = SignalOnDrop(Arc::clone(&model.summary_dropped));
        model.summary_asked.notify_one();
        std::future::pending::<()>().await;
    }
    // A chat's title is asked for without tools.
    let is_turn = body["tools"].as_array().is_some_and(|t| !t.is_empty());
    let wanted = match is_turn {
        true => instruction(&body),
        false => String::new(),
    };
    if is_turn {
        model.asked.lock().unwrap().push(body);
    }

    let calls: Vec<_> = wanted
        .lines()
        .filter_map(|line| line.strip_prefix("CALL "))
        .map(|call| {
            let mut parts = call.splitn(3, ' ').map(str::to_string);
            let mut part = || parts.next().expect("CALL <id> <tool> <json>");
            (part(), part(), part())
        })
        .collect();
    let half = calls.is_empty() && wanted.contains("HALF");
    let mut events = vec![
        json!({"type": "message_start", "message": {"id": "msg_fixture", "type": "message",
            "role": "assistant", "model": "claude-sonnet-4-5", "content": [],
            "usage": {"input_tokens": 1, "output_tokens": 1}}}),
    ];
    let mut block = |index: usize, block: Value, delta: Value| {
        events.push(json!({"type": "content_block_start", "index": index,
            "content_block": block}));
        events.push(json!({"type": "content_block_delta", "index": index, "delta": delta}));
        if !half {
            events.push(json!({"type": "content_block_stop", "index": index}));
        }
    };
    for (index, (id, tool, args)) in calls.iter().enumerate() {
        block(
            index,
            json!({"type": "tool_use", "id": id, "name": tool, "input": {}}),
            json!({"type": "input_json_delta", "partial_json": args}),
        );
    }
    if calls.is_empty() {
        let text = if half { "half an answer" } else { "done" };
        block(
            0,
            json!({"type": "text", "text": ""}),
            json!({"type": "text_delta", "text": text}),
        );
    }
    if !half {
        let stop = match calls.is_empty() {
            true => "end_turn",
            false => "tool_use",
        };
        events.push(
            json!({"type": "message_delta", "delta": {"stop_reason": stop},
            "usage": {"output_tokens": 2}}),
        );
        events.push(json!({"type": "message_stop"}));
    }
    let frames: Vec<Result<String, Infallible>> = events
        .iter()
        .map(|e| {
            Ok(format!(
                "event: {}\ndata: {e}\n\n",
                e["type"].as_str().unwrap()
            ))
        })
        .collect();
    let silence = stream::pending().take(if half { 1 } else { 0 });
    Response::builder()
        .header("content-type", "text/event-stream")
        .body(Body::from_stream(stream::iter(frames).chain(silence)))
        .unwrap()
}

/// The events of one chat, as a client reads them.
struct Events {
    body: BodyDataStream,
    text: String,
    ready: VecDeque<Value>,
    /// The request of every Finish read so far.
    finished: Vec<String>,
}

impl Events {
    async fn next(&mut self, what: &str, wanted: impl Fn(&Value) -> bool) -> Value {
        soon(what, async {
            loop {
                while let Some(event) = self.ready.pop_front() {
                    assert_ne!(event["type"], "Error", "{event}");
                    if event["type"] == "Finish" {
                        let request = event["chat_request_id"].as_str().unwrap();
                        self.finished.push(request.to_string());
                    }
                    if wanted(&event) {
                        return event;
                    }
                }
                let chunk = self.body.next().await.expect("the events end").unwrap();
                self.text.push_str(&String::from_utf8_lossy(&chunk));
                while let Some((frame, rest)) = self.text.split_once("\n\n") {
                    let data = frame.lines().find_map(|line| line.strip_prefix("data: "));
                    self.ready
                        .extend(data.map(|data| serde_json::from_str::<Value>(data).unwrap()));
                    self.text = rest.to_string();
                }
            }
        })
        .await
    }

    async fn finish(&mut self, request: &str) {
        self.next("Finish", |event| {
            event["type"] == "Finish" && event["chat_request_id"] == request
        })
        .await;
    }
}

struct Rig {
    app: Router,
    token: String,
    state: Arc<daemon::state::AppState>,
    model: Model,
    work: tempfile::TempDir,
}

impl Rig {
    fn file(&self, name: &str) -> PathBuf {
        self.work.path().join(name)
    }

    /// A call that leaves the file `id` and then does not end.
    fn endless(&self, id: &str) -> String {
        let command = format!("touch {}; sleep 600", self.file(id).display());
        shell(id, &command)
    }

    async fn is_running(&self, id: &str) {
        let file = self.file(id);
        until("the call to run", async || file.exists().then_some(())).await;
    }

    async fn request(&self, method: &str, uri: &str, body: Value) -> Response {
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .header("authorization", format!("Bearer {}", self.token))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        self.app.clone().oneshot(request).await.unwrap()
    }

    async fn send(&self, method: &str, uri: &str, body: Value) -> (StatusCode, Value) {
        let response = self.request(method, uri, body).await;
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 8 << 20).await.unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    /// A chat with the shell in it, and its events.
    async fn chat(&self, mode: GooseMode) -> (String, Events) {
        let sessions = self.state.session_manager();
        let dir = self.work.path().to_path_buf();
        let id = sessions
            .create_session(dir, "stopped".into(), SessionType::User, mode)
            .await
            .unwrap()
            .id;
        sessions
            .update(&id)
            .provider_name("anthropic")
            .model_config(permagent::model::ModelConfig::new("claude-sonnet-4-5").unwrap())
            .apply()
            .await
            .unwrap();
        let agent = self.state.get_agent(id.clone()).await.unwrap();
        let shell = ExtensionConfig::Builtin {
            name: "developer".into(),
            description: String::new(),
            display_name: None,
            timeout: None,
            bundled: None,
            available_tools: Vec::new(),
        };
        agent.add_extension(shell, &id).await.unwrap();
        let uri = format!("/sessions/{id}/events");
        let response = self.request("GET", &uri, Value::Null).await;
        assert_eq!(response.status(), StatusCode::OK);
        let events = Events {
            body: response.into_body().into_data_stream(),
            text: String::new(),
            ready: VecDeque::new(),
            finished: Vec::new(),
        };
        (id, events)
    }

    async fn try_reply(&self, chat: &str, text: &str) -> (StatusCode, String) {
        let request = uuid::Uuid::new_v4().to_string();
        let message = json!({"role": "user", "created": 0,
            "content": [{"type": "text", "text": text}],
            "metadata": {"userVisible": true, "agentVisible": true}});
        let body = json!({"request_id": request, "user_message": message});
        let uri = format!("/sessions/{chat}/reply");
        (self.send("POST", &uri, body).await.0, request)
    }

    async fn reply(&self, chat: &str, text: &str) -> String {
        let (status, request) = self.try_reply(chat, text).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        request
    }

    async fn stop(&self, chat: &str, request: &str) {
        let uri = format!("/sessions/{chat}/cancel");
        let body = json!({ "request_id": request });
        let (_, answer) = self.send("POST", &uri, body).await;
        assert_eq!(answer["cancelled"], true);
    }

    /// The chat as a client reads it now, one line per part of a message.
    async fn lines(&self, chat: &str) -> Vec<String> {
        let uri = format!("/api/sessions/{chat}");
        let (status, body) = self.send("GET", &uri, Value::Null).await;
        assert_eq!(status, StatusCode::OK);
        let mut lines = Vec::new();
        for message in body["conversation"].as_array().unwrap() {
            for part in message["content"].as_array().unwrap() {
                let id = part["id"].as_str().unwrap_or_default();
                lines.push(match part["type"].as_str().unwrap() {
                    "toolRequest" => format!("call {id}"),
                    "toolResponse" => {
                        let said = &part["toolResult"]["value"]["content"][0]["text"];
                        format!("{id} = {}", said.as_str().unwrap_or_default().trim())
                    }
                    _ => format!(
                        "{}: {}",
                        message["role"].as_str().unwrap(),
                        part["text"].as_str().unwrap_or_default()
                    ),
                });
            }
        }
        lines
    }

    async fn pool(&self) -> permagent::sqlx::Pool<permagent::sqlx::Sqlite> {
        self.state.session_manager().pool_clone().await.unwrap()
    }

    /// Two calls of one answer, the first with its result.
    async fn what_a_stopped_tool_did_stays_in_the_chat(&self) {
        let (chat, mut events) = self.chat(GooseMode::Auto).await;
        // The first result has no event before the second call ends. But a
        // process is only gone once the daemon has seen its end, and the second
        // call waits for that before it says that it runs.
        let pid = self.file("pid");
        let first = format!("echo $$ > {}; echo it ended", pid.display());
        let second = format!(
            "until test -s {0}; do sleep 0.05; done; \
             while kill -0 $(cat {0}) 2> /dev/null; do sleep 0.05; done; \
             touch {1}; sleep 600",
            pid.display(),
            self.file("runs").display(),
        );
        let ask = format!("{}\n{}", shell("ended", &first), shell("runs", &second));
        let request = self.reply(&chat, &ask).await;
        self.is_running("runs").await;
        self.stop(&chat, &request).await;
        events.finish(&request).await;

        // The record is there when a client reads the chat on Finish.
        let lines = self.lines(&chat).await;
        assert_eq!(lines.len(), 5, "{lines:#?}");
        assert_eq!(lines[1], "call ended");
        assert!(lines[2].starts_with("ended = it ended"), "{lines:#?}");
        assert_eq!(lines[3], "call runs");
        assert_eq!(lines[4], format!("runs = {WHILE_IT_RAN}"));

        // And the model of the next turn knows of it.
        let request = self.reply(&chat, "PLAIN and now?").await;
        events.finish(&request).await;
        let asked = self.model.asked.lock().unwrap().last().unwrap().clone();
        let blocks: Vec<&Value> = asked["messages"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|message| message["content"].as_array().unwrap())
            .collect();
        for id in ["ended", "runs"] {
            let count = |key: &str| blocks.iter().filter(|b| b[key] == id).count();
            assert_eq!((count("id"), count("tool_use_id")), (1, 1), "{asked:#}");
        }
        let told = blocks.iter().find(|b| b["tool_use_id"] == "runs").unwrap();
        assert!(told.to_string().contains(WHILE_IT_RAN), "{told:#}");
    }

    /// Stop between the model's request and the first poll of its call. The
    /// gate is the stream itself: here nobody else polls it.
    async fn a_call_that_was_only_asked_for_never_runs(&self) {
        let (chat, _events) = self.chat(GooseMode::Auto).await;
        let agent = self.state.get_agent(chat.clone()).await.unwrap();
        let file = self.file("never");
        let ask = shell("never", &format!("touch {}", file.display()));
        let config = SessionConfig {
            id: chat.clone(),
            schedule_id: None,
            max_turns: None,
            retry_config: None,
        };
        let (stop, step) = (CancellationToken::new(), OpenStep::new());
        let mut stream = agent
            .reply_in_step(
                Message::user().with_text(ask),
                config,
                Some(stop.clone()),
                None,
                true,
                step.clone(),
            )
            .await
            .unwrap();
        loop {
            let event = soon("the call", stream.next()).await.expect("a call");
            if matches!(event.unwrap(), AgentEvent::Message(m) if m.is_tool_call()) {
                break;
            }
        }
        stop.cancel();
        drop(stream);
        step.close(&agent.config.session_manager, &chat)
            .await
            .unwrap();

        let lines = self.lines(&chat).await;
        let said = format!("never = {NOT_STARTED}");
        assert_eq!(lines[1..], ["call never".to_string(), said]);
        assert!(!file.exists(), "a tool started after the Stop");
    }

    async fn text_of_a_silent_model_stays(&self) {
        let (chat, mut events) = self.chat(GooseMode::Auto).await;
        let request = self.reply(&chat, "HALF").await;
        events
            .next("the half", |event| {
                event["message"]["content"][0]["text"] == "half an answer"
            })
            .await;
        self.stop(&chat, &request).await;
        events.finish(&request).await;
        let lines = self.lines(&chat).await;
        assert_eq!(lines, ["user: HALF", "assistant: half an answer"]);
    }

    async fn an_approval_ends_with_its_turn(&self) {
        let (chat, mut events) = self.chat(GooseMode::Approve).await;
        let file = self.file("unapproved");
        let ask = shell("unapproved", &format!("touch {}", file.display()));
        let request = self.reply(&chat, &ask).await;
        let pool = self.pool().await;
        let card = async |status: &str| {
            permagent::sqlx::query_scalar::<_, String>(
                "SELECT id FROM decisions WHERE kind = 'tool_approval' AND status = ? \
                 AND json_extract(payload_json, '$.session_id') = ?",
            )
            .bind(status)
            .bind(&chat)
            .fetch_optional(&pool)
            .await
            .unwrap()
        };
        let open = until("the card", async || card("open").await).await;
        self.stop(&chat, &request).await;
        events.finish(&request).await;

        let lines = self.lines(&chat).await;
        let said = format!("unapproved = {NOT_STARTED}");
        assert_eq!(lines[1..], ["call unapproved".to_string(), said]);
        assert!(!file.exists());
        let closed = until("the card to close", async || card("superseded").await).await;
        assert_eq!(closed, open);
    }

    async fn a_stopped_summary_takes_nothing_away(&self) {
        let (chat, mut events) = self.chat(GooseMode::Auto).await;
        let request = self.reply(&chat, "PLAIN one").await;
        events.finish(&request).await;
        let summary = self.reply(&chat, "/compact").await;
        soon("the summary", self.model.summary_asked.notified()).await;
        self.stop(&chat, &summary).await;
        events.finish(&summary).await;

        let request = self.reply(&chat, "PLAIN two").await;
        events.finish(&request).await;
        // From here on no late summary can come.
        soon("the hang-up", self.model.summary_dropped.notified()).await;
        let expected = [
            "user: PLAIN one",
            "assistant: done",
            "user: PLAIN two",
            "assistant: done",
        ];
        assert_eq!(self.lines(&chat).await, expected);
    }

    /// The turn is still being prepared: an extension was just switched on, and
    /// its program does not come up.
    async fn a_stop_during_a_slow_preparation_leaves_only_the_message(&self) {
        let (chat, mut events) = self.chat(GooseMode::Auto).await;
        let mut requests = vec![self.reply(&chat, "PLAIN one").await];
        events.finish(&requests[0]).await;
        let mut expected = vec!["user: PLAIN one".to_string(), "assistant: done".to_string()];
        for (name, text) in [("slow", "PLAIN stopped"), ("slower", "/clear")] {
            let go = self.file(&format!("{name}-go"));
            // It also ends when a failed test has taken the folder away.
            let program = format!(
                "touch {0}; until test -e {1} || ! test -e {0}; do sleep 0.05; done",
                self.file(name).display(),
                go.display(),
            );
            set_extension(ExtensionEntry {
                enabled: true,
                config: ExtensionConfig::stdio(name, "sh", "does not come up", 60u64)
                    .with_args(["-c", program.as_str()]),
            });
            let stopped = self.reply(&chat, text).await;
            self.is_running(name).await;
            self.stop(&chat, &stopped).await;
            let after = format!("PLAIN after {name}");
            let next = self.reply(&chat, &after).await;
            events.finish(&next).await;

            // Only now may the preparation end, and with it the stopped task.
            std::fs::write(go, "").unwrap();
            let bus = self.state.get_event_bus(&chat).await.unwrap();
            until("the stopped task to end", async || {
                (!bus.has_unfinished_requests().await).then_some(())
            })
            .await;
            remove_extension(name);
            if text != "/clear" {
                expected.push(format!("user: {text}"));
            }
            expected.push(format!("user: {after}"));
            expected.push("assistant: done".to_string());
            requests.extend([stopped, next]);
        }
        assert_eq!(self.lines(&chat).await, expected);

        // Every frame of the turns before is out when this one ends.
        requests.push(self.reply(&chat, "PLAIN last").await);
        events.finish(requests.last().unwrap()).await;
        requests.sort();
        events.finished.sort();
        assert_eq!(events.finished, requests, "one Finish for each");
    }

    async fn the_next_message_comes_after_the_record(&self) {
        let (chat, mut events) = self.chat(GooseMode::Auto).await;
        let request = self.reply(&chat, &self.endless("before")).await;
        self.is_running("before").await;
        self.stop(&chat, &request).await;
        let next = self.reply(&chat, "PLAIN next").await;
        events.finish(&next).await;
        let expected = [
            "call before".to_string(),
            format!("before = {WHILE_IT_RAN}"),
            "user: PLAIN next".to_string(),
            "assistant: done".to_string(),
        ];
        assert_eq!(self.lines(&chat).await[1..], expected);
    }

    /// Another writer holds the database, so the record cannot be stored. The
    /// answers to the two requests wait for it as well, because each is entered
    /// in the audit log first. So the writer goes by itself: long after the
    /// message was refused, and before anybody gives up on the database.
    async fn a_message_that_waits_in_vain_is_refused(&self) {
        let (chat, mut events) = self.chat(GooseMode::Auto).await;
        let request = self.reply(&chat, &self.endless("late")).await;
        self.is_running("late").await;
        let pool = self.pool().await;
        let writer = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        let bus = self.state.get_event_bus(&chat).await.unwrap();
        let refused = async {
            until("the stop", async || {
                bus.active_request_ids().await.is_empty().then_some(())
            })
            .await;
            self.try_reply(&chat, "PLAIN refused").await.0
        };
        let release = async {
            tokio::time::sleep(Duration::from_secs(10)).await;
            writer.rollback().await.unwrap();
        };
        let ((), status, ()) = tokio::join!(self.stop(&chat, &request), refused, release);
        assert_eq!(status, StatusCode::BAD_REQUEST);
        events.finish(&request).await;

        let next = self.reply(&chat, "PLAIN again").await;
        events.finish(&next).await;
        let expected = [
            "call late".to_string(),
            format!("late = {WHILE_IT_RAN}"),
            "user: PLAIN again".to_string(),
            "assistant: done".to_string(),
        ];
        assert_eq!(self.lines(&chat).await[1..], expected);
    }

    async fn a_delete_does_not_wait_for_the_record(&self) {
        let (chat, _events) = self.chat(GooseMode::Auto).await;
        let request = self.reply(&chat, &self.endless("deleted")).await;
        self.is_running("deleted").await;
        self.stop(&chat, &request).await;
        let uri = format!("/api/sessions/{chat}");
        let (status, _) = self.send("DELETE", &uri, Value::Null).await;
        assert_eq!(status, StatusCode::OK);
        let rows: i64 = permagent::sqlx::query_scalar(
            "SELECT (SELECT COUNT(*) FROM messages WHERE session_id = ?1) \
                  + (SELECT COUNT(*) FROM sessions WHERE id = ?1)",
        )
        .bind(&chat)
        .fetch_one(&self.pool().await)
        .await
        .unwrap();
        assert_eq!(rows, 0);
    }
}

fn shell(id: &str, command: &str) -> String {
    format!("CALL {id} shell {}", json!({ "command": command }))
}

/// One test function: the config and session stores are per-process singletons.
#[tokio::test(flavor = "multi_thread")]
async fn a_stopped_chat_keeps_a_true_record() {
    let model = Model::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = format!("http://{}", listener.local_addr().unwrap());
    let stand_in = Router::new()
        .fallback(answer)
        .layer(DefaultBodyLimit::disable())
        .with_state(model.clone());
    tokio::spawn(async move { axum::serve(listener, stand_in).await.unwrap() });

    let root = tempfile::tempdir().unwrap();
    std::env::set_var("PERMAGENT_PATH_ROOT", root.path());
    std::env::set_var("ANTHROPIC_API_KEY", "fixture-not-a-key");
    std::env::set_var("ANTHROPIC_HOST", host);
    std::env::set_var("GOOSE_PROVIDER", "anthropic");
    std::env::set_var("GOOSE_MODEL", "claude-sonnet-4-5");
    std::env::set_var("GOOSE_MODE", "auto");
    std::env::set_var("GOOSE_CONTEXT_LIMIT", "200000");
    std::env::remove_var(daemon::middleware::peer_identity::PEER_VERIFICATION_ENV);

    let state = daemon::state::AppState::new(true).await.unwrap();
    let rig = Rig {
        app: daemon::routes::configure(state.clone()),
        token: state.daemon_token.clone().unwrap(),
        state,
        model,
        work: tempfile::tempdir().unwrap(),
    };
    rig.what_a_stopped_tool_did_stays_in_the_chat().await;
    rig.a_call_that_was_only_asked_for_never_runs().await;
    rig.text_of_a_silent_model_stays().await;
    rig.an_approval_ends_with_its_turn().await;
    rig.a_stopped_summary_takes_nothing_away().await;
    rig.a_stop_during_a_slow_preparation_leaves_only_the_message()
        .await;
    rig.the_next_message_comes_after_the_record().await;
    rig.a_message_that_waits_in_vain_is_refused().await;
    rig.a_delete_does_not_wait_for_the_record().await;
}
