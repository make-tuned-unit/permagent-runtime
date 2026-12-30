//! One rule for every streaming reader: an answer is finished only when the
//! format's own end mark came. Each test runs the same case over all formats.

use super::{anthropic, google, openai, openai_responses, snowflake};
use crate::conversation::message::{Message, MessageContent};
use crate::cost_router::fallback::is_dropped_stream;
use crate::providers::base::{is_output_limit, ProviderUsage};
use crate::providers::errors::ProviderError;
use futures::stream::LocalBoxStream;
use futures::StreamExt;
use rmcp::model::{CallToolRequestParams, ErrorCode, ErrorData};
use serde_json::{json, Value};

#[derive(Debug, Clone, Copy, PartialEq)]
enum Format {
    Responses,
    Anthropic,
    Google,
    Chat,
}
use Format::*;

const ALL: [Format; 4] = [Responses, Anthropic, Google, Chat];

/// What the agent gets from a reader.
#[derive(Default)]
struct Answer {
    frames: usize,
    text: String,
    calls: Vec<Result<CallToolRequestParams, ErrorData>>,
    usage: Vec<ProviderUsage>,
    error: Option<ProviderError>,
}

impl Answer {
    fn assert_dropped(&self, case: &str) {
        let error = self.error.as_ref();
        assert!(error.is_some_and(is_dropped_stream), "{case}: {error:?}");
    }

    /// The arguments of the only call, which must be one that runs.
    fn arguments(&self, case: &str) -> Value {
        assert!(self.error.is_none(), "{case}: {:?}", self.error);
        assert_eq!(self.calls.len(), 1, "{case}");
        let call = self.calls[0].as_ref().expect(case);
        assert_eq!(call.name, "check", "{case}");
        json!(call.arguments)
    }

    fn assert_only_call_is_refused(&self, case: &str) {
        assert!(self.error.is_none(), "{case}: {:?}", self.error);
        assert_eq!(self.calls.len(), 1, "{case}");
        assert_refused(&self.calls[0], case);
    }
}

fn assert_refused(call: &Result<CallToolRequestParams, ErrorData>, case: &str) {
    let error = call.as_ref().expect_err(case);
    assert_eq!(error.code, ErrorCode::INVALID_PARAMS, "{case}");
}

async fn read_lines(format: Format, lines: Vec<anyhow::Result<String>>) -> Answer {
    let lines = futures::stream::iter(lines);
    let mut stream: LocalBoxStream<
        'static,
        anyhow::Result<(Option<Message>, Option<ProviderUsage>)>,
    > = match format {
        Responses => Box::pin(openai_responses::responses_api_to_streaming_message(lines)),
        Anthropic => Box::pin(anthropic::response_to_streaming_message(lines)),
        Google => Box::pin(google::response_to_streaming_message(lines)),
        Chat => Box::pin(openai::response_to_streaming_message(lines)),
    };
    let mut answer = Answer::default();
    while let Some(item) = stream.next().await {
        let (message, usage) = match item {
            Ok(frame) => frame,
            Err(error) => {
                answer.error = Some(ProviderError::from_stream_failure(error));
                break;
            }
        };
        answer.frames += 1;
        answer.usage.extend(usage);
        for content in message.into_iter().flat_map(|message| message.content) {
            match content {
                MessageContent::Text(text) => answer.text.push_str(&text.text),
                MessageContent::ToolRequest(request) => answer.calls.push(request.tool_call),
                _ => {}
            }
        }
    }
    answer
}

fn lines(events: &[Vec<Value>]) -> Vec<anyhow::Result<String>> {
    events
        .iter()
        .flatten()
        .map(|event| Ok(format!("data: {event}")))
        .collect()
}

async fn read(format: Format, events: &[Vec<Value>]) -> Answer {
    read_lines(format, lines(events)).await
}

/// The start of an answer: the word "Hello", and the usage known so far.
fn text(format: Format) -> Vec<Value> {
    match format {
        Responses => vec![
            json!({"type": "response.created", "sequence_number": 1, "response": {
                "id": "resp_1", "object": "response", "created_at": 1,
                "status": "in_progress", "model": "test-model", "output": []}}),
            json!({"type": "response.output_text.delta", "sequence_number": 2,
                "item_id": "msg_1", "output_index": 0, "content_index": 0, "delta": "Hello"}),
        ],
        Anthropic => vec![
            json!({"type": "message_start", "message": {"id": "msg_1", "model": "test-model",
                "usage": {"input_tokens": 10, "output_tokens": 1}}}),
            json!({"type": "content_block_start", "index": 0,
                "content_block": {"type": "text", "text": ""}}),
            json!({"type": "content_block_delta", "index": 0,
                "delta": {"type": "text_delta", "text": "Hello"}}),
        ],
        Google => vec![json!({"modelVersion": "test-model",
            "candidates": [{"content": {"role": "model", "parts": [{"text": "Hello"}]}}],
            "usageMetadata": {"promptTokenCount": 10, "candidatesTokenCount": 1}})],
        Chat => vec![
            chat(json!({"role": "assistant", "content": "Hello"}), None),
            json!({"model": "test-model", "choices": [],
                "usage": {"prompt_tokens": 10, "completion_tokens": 1, "total_tokens": 11}}),
        ],
    }
}

fn chat(delta: Value, finish_reason: Option<&str>) -> Value {
    json!({"model": "test-model",
        "choices": [{"index": 0, "delta": delta, "finish_reason": finish_reason}]})
}

/// A tool call that has begun. Google sends its calls whole, so it has none.
fn call_begins(format: Format) -> Vec<Value> {
    match format {
        Responses => vec![
            json!({"type": "response.output_item.added", "sequence_number": 3, "output_index": 1,
                "item": function_call("in_progress", "")}),
            json!({"type": "response.function_call_arguments.delta", "sequence_number": 4,
                "item_id": "fc_1", "output_index": 1, "delta": "{\"pa"}),
        ],
        Anthropic => vec![
            json!({"type": "content_block_stop", "index": 0}),
            json!({"type": "content_block_start", "index": 1,
                "content_block": {"type": "tool_use", "id": "toolu_1", "name": "check",
                    "input": {}}}),
        ],
        Google => vec![],
        Chat => vec![chat(
            json!({"tool_calls": [{"index": 0, "id": "call_1", "type": "function",
                "function": {"name": "check", "arguments": ""}}]}),
            None,
        )],
    }
}

/// The rest of the call, with these arguments.
fn call_ends(format: Format, arguments: &str) -> Vec<Value> {
    match format {
        Responses => vec![
            json!({"type": "response.output_item.done", "sequence_number": 5, "output_index": 1,
                "item": function_call("completed", arguments)}),
        ],
        Anthropic => vec![
            json!({"type": "content_block_delta", "index": 1,
                "delta": {"type": "input_json_delta", "partial_json": arguments}}),
            json!({"type": "content_block_stop", "index": 1}),
        ],
        Google => {
            let args: Value = serde_json::from_str(arguments).unwrap_or(json!({}));
            vec![json!({"candidates": [{"content": {"role": "model",
                "parts": [{"functionCall": {"name": "check", "args": args}}]}}]})]
        }
        Chat => vec![chat(
            json!({"tool_calls": [{"index": 0, "function": {"arguments": arguments}}]}),
            None,
        )],
    }
}

fn function_call(status: &str, arguments: &str) -> Value {
    json!({"type": "function_call", "id": "fc_1", "call_id": "call_1", "status": status,
        "name": "check", "arguments": arguments})
}

/// The format's end mark, for an answer that is whole.
fn finished(format: Format) -> Vec<Value> {
    match format {
        Responses => vec![response_end("completed", json!(null))],
        Anthropic => vec![
            json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"},
                "usage": {"output_tokens": 5}}),
            json!({"type": "message_stop"}),
        ],
        Google => vec![json!({"candidates": [{"finishReason": "STOP"}],
            "usageMetadata": {"candidatesTokenCount": 5}})],
        Chat => vec![chat(json!({}), Some("stop"))],
    }
}

/// The format's end mark, for an answer the output limit cut, and its name.
fn limit(format: Format) -> (Vec<Value>, &'static str) {
    match format {
        Responses => (
            vec![response_end(
                "incomplete",
                json!({"reason": "max_output_tokens"}),
            )],
            "max_output_tokens",
        ),
        Anthropic => (
            vec![
                json!({"type": "message_delta", "delta": {"stop_reason": "max_tokens"}}),
                json!({"type": "message_stop"}),
            ],
            "max_tokens",
        ),
        Google => (
            vec![json!({"candidates": [{"finishReason": "MAX_TOKENS"}]})],
            "MAX_TOKENS",
        ),
        Chat => (vec![chat(json!({}), Some("length"))], "length"),
    }
}

fn response_end(status: &str, details: Value) -> Value {
    json!({"type": format!("response.{status}"), "sequence_number": 9, "response": {
        "id": "resp_1", "object": "response", "created_at": 1, "status": status,
        "model": "test-model", "output": [], "incomplete_details": details,
        "usage": {"input_tokens": 10, "output_tokens": 5, "total_tokens": 15}}})
}

/// Responses reports usage with its end mark only. The others had some.
fn assert_usage_before_the_cut(format: Format, answer: &Answer) {
    let expected = usize::from(format != Responses);
    assert_eq!(answer.usage.len(), expected, "{format:?}");
    for usage in &answer.usage {
        assert_eq!(usage.usage.input_tokens, Some(10), "{format:?}");
    }
}

#[tokio::test]
async fn a_cut_in_the_middle_of_the_text_is_a_dropped_stream() {
    for format in ALL {
        let answer = read(format, &[text(format)]).await;
        assert_eq!(answer.text, "Hello", "{format:?}");
        answer.assert_dropped(&format!("{format:?}"));
        assert_usage_before_the_cut(format, &answer);
    }
}

#[tokio::test]
async fn a_stream_that_ends_before_anything_came_is_dropped() {
    for format in ALL {
        let answer = read(format, &[]).await;
        assert_eq!(answer.frames, 0, "{format:?}");
        answer.assert_dropped(&format!("{format:?}"));
    }
}

#[tokio::test]
async fn a_call_in_an_answer_that_was_cut_never_runs() {
    for format in ALL {
        let begun = vec![text(format), call_begins(format)];
        let mut whole = begun.clone();
        whole.push(call_ends(format, r#"{"path":"a"}"#));
        // Google sends its calls whole, so a clean end after one is no cut.
        for (cut, events, close_is_a_cut) in [
            ("inside the call", begun, true),
            ("after the call", whole, format != Google),
        ] {
            let mut reset = lines(&events);
            reset.push(Err(anyhow::anyhow!("connection reset")));
            let mut cuts = vec![reset];
            if close_is_a_cut {
                cuts.push(lines(&events));
            }
            for cut_lines in cuts {
                let case = format!("{format:?}, cut {cut}");
                let answer = read_lines(format, cut_lines).await;
                assert!(answer.calls.is_empty(), "{case}");
                answer.assert_dropped(&case);
                assert_usage_before_the_cut(format, &answer);
            }
        }
    }
}

/// The first of two calls is whole, the second is not: neither runs.
#[tokio::test]
async fn a_whole_call_beside_a_cut_one_never_runs() {
    for format in ALL {
        let second = match format {
            Responses => json!({"type": "response.output_item.added", "sequence_number": 6,
                "output_index": 2, "item": function_call("in_progress", "")})
            .to_string(),
            Anthropic => json!({"type": "content_block_start", "index": 2,
                "content_block": {"type": "tool_use", "id": "toolu_2", "name": "check",
                    "input": {}}})
            .to_string(),
            // The frame itself broke off.
            Google => r#"{"candidates": [{"content": {"parts": [{"functionCall": {"na"#.to_string(),
            Chat => chat(
                json!({"tool_calls": [{"index": 1, "id": "call_2", "type": "function",
                    "function": {"name": "check", "arguments": "{\"pa"}}]}),
                None,
            )
            .to_string(),
        };
        let mut cut = lines(&[
            text(format),
            call_begins(format),
            call_ends(format, r#"{"path":"a"}"#),
        ]);
        cut.push(Ok(format!("data: {second}")));
        let answer = read_lines(format, cut).await;
        assert!(answer.calls.is_empty(), "{format:?}");
        answer.assert_dropped(&format!("{format:?}"));
    }
}

/// Google's own client accepts such an answer.
#[tokio::test]
async fn a_google_answer_that_closes_after_a_whole_call_is_finished() {
    let call = call_ends(Google, r#"{"path":"a"}"#);
    let answer = read(Google, &[text(Google), call]).await;
    assert_eq!(answer.text, "Hello");
    assert_eq!(answer.arguments("Google"), json!({"path": "a"}));
    assert_eq!(answer.usage.len(), 1);
}

#[tokio::test]
async fn an_empty_reason_is_no_end_mark() {
    let google = json!({"candidates": [{"finishReason": ""}]});
    let anthropic = json!({"type": "message_delta", "delta": {"stop_reason": ""}});
    for (format, end) in [
        (Google, google),
        (Anthropic, anthropic),
        (Chat, chat(json!({}), Some(""))),
    ] {
        let answer = read(format, &[text(format), vec![end]]).await;
        answer.assert_dropped(&format!("{format:?}"));
    }
}

/// Server-sent events may leave out the space after `data:`.
#[tokio::test]
async fn data_without_a_space_is_read_in_every_format() {
    for format in ALL {
        let case = format!("{format:?}");
        let events = [
            text(format),
            call_begins(format),
            call_ends(format, r#"{"path":"a"}"#),
            finished(format),
        ];
        let lines = events.iter().flatten();
        let lines = lines.map(|event| Ok(format!("data:{event}"))).collect();
        let answer = read_lines(format, lines).await;
        assert_eq!(answer.text, "Hello", "{case}");
        assert_eq!(answer.arguments(&case), json!({"path": "a"}), "{case}");
    }
}

#[tokio::test]
async fn an_answer_with_its_end_mark_is_finished() {
    for format in ALL {
        let case = format!("{format:?}");
        for (arguments, expected) in [
            (r#"{"path":"a"}"#, json!({"path": "a"})),
            ("", json!({})),
            ("{}", json!({})),
        ] {
            let events = [
                text(format),
                call_begins(format),
                call_ends(format, arguments),
                finished(format),
            ];
            let answer = read(format, &events).await;
            assert_eq!(answer.arguments(&case), expected, "{case}");
            assert_eq!(answer.text, "Hello", "{case}");
            assert_eq!(answer.usage.len(), 1, "{case}");
            assert_eq!(answer.usage[0].incomplete_reason, None, "{case}");
        }
    }
}

/// Some gateways end every format this way.
#[tokio::test]
async fn done_is_an_end_mark_in_every_format() {
    for format in ALL {
        let case = format!("{format:?}");
        let mut answer_lines = lines(&[
            text(format),
            call_begins(format),
            call_ends(format, r#"{"path":"a"}"#),
        ]);
        answer_lines.push(Ok("data: [DONE]".to_string()));
        let answer = read_lines(format, answer_lines).await;
        assert_eq!(answer.text, "Hello", "{case}");
        assert_eq!(answer.arguments(&case), json!({"path": "a"}), "{case}");
    }
}

#[tokio::test]
async fn an_answer_cut_by_the_limit_says_so_under_the_formats_own_name() {
    for format in ALL {
        let (end, name) = limit(format);
        let answer = read(format, &[text(format), end]).await;
        assert!(answer.error.is_none(), "{format:?}: {:?}", answer.error);
        assert_eq!(answer.text, "Hello", "{format:?}");
        assert_eq!(answer.usage.len(), 1, "{format:?}");
        let reason = answer.usage[0].incomplete_reason.as_deref();
        assert_eq!(reason, Some(name), "{format:?}");
        assert!(is_output_limit(reason), "{format:?}");
    }
}

#[tokio::test]
async fn a_call_cut_by_the_limit_is_an_error_and_not_an_empty_call() {
    // Google sends the arguments of a call whole, as an object.
    for format in [Responses, Anthropic, Chat] {
        for arguments in ["{\"path\":\"a", ""] {
            let case = format!("{format:?} {arguments:?}");
            let call = match format {
                Responses => vec![json!({"type": "response.output_item.done",
                    "sequence_number": 5, "output_index": 1,
                    "item": function_call("incomplete", arguments)})],
                _ => call_ends(format, arguments),
            };
            let events = [text(format), call_begins(format), call, limit(format).0];
            read(format, &events)
                .await
                .assert_only_call_is_refused(&case);
        }
    }
}

/// The answer is finished, but the arguments are no JSON.
#[tokio::test]
async fn arguments_that_do_not_parse_are_an_error_and_not_an_empty_call() {
    for format in [Responses, Anthropic, Chat] {
        let events = [
            text(format),
            call_begins(format),
            call_ends(format, "{\"path\":\"a"),
            finished(format),
        ];
        read(format, &events)
            .await
            .assert_only_call_is_refused(&format!("{format:?}"));
    }
}

#[test]
fn a_cut_call_in_an_unstreamed_response_is_an_error() {
    for (status, arguments) in [("completed", "{\"path\":\"a"), ("incomplete", "")] {
        let response: openai_responses::ResponsesApiResponse = serde_json::from_value(json!({
            "id": "resp_1", "object": "response", "created_at": 1, "status": status,
            "model": "test-model", "output": [function_call(status, arguments)]}))
        .unwrap();
        let message = openai_responses::responses_api_to_message(&response).unwrap();
        assert_refused(only_call(&message), "Responses");
    }

    let chat = json!({"choices": [{"finish_reason": "length", "message": {"tool_calls": [
        {"id": "call_1", "function": {"name": "check", "arguments": ""}}]}}]});
    let message = openai::response_to_message(&chat).unwrap();
    assert_refused(only_call(&message), "Chat");

    let snowflake = json!({"content_list": [{"type": "tool_use", "tool_use_id": "call_1",
        "name": "check", "input": "{\"path\":\"a"}]});
    let message = snowflake::response_to_message(&snowflake).unwrap();
    assert_refused(only_call(&message), "Snowflake");
}

/// A Responses message item that holds a call.
fn responses_message(status: &str, input: Value) -> Message {
    let response = serde_json::from_value(json!({
        "id": "resp_1", "object": "response", "created_at": 1, "status": status,
        "model": "test-model", "output": [{"type": "message", "id": "msg_1", "status": status,
            "role": "assistant", "content": [
                {"type": "tool_call", "id": "call_1", "name": "check", "input": input}]}]}))
    .unwrap();
    openai_responses::responses_api_to_message(&response).unwrap()
}

#[test]
fn a_call_in_an_incomplete_message_item_is_an_error() {
    let whole = responses_message("completed", json!({"path": "a"}));
    let call = only_call(&whole).as_ref().unwrap();
    assert_eq!(json!(call.arguments), json!({"path": "a"}));

    let cut = responses_message("incomplete", json!({"path": "a"}));
    assert_refused(only_call(&cut), "incomplete");
}

#[test]
fn only_an_object_or_nothing_makes_arguments() {
    for (arguments, usable) in [
        (json!({}), true),
        (json!(null), true),
        (json!([]), true),
        (json!([1]), false),
        (json!(42), false),
        (json!("text"), false),
    ] {
        let chat = json!({"choices": [{"message": {"tool_calls": [{"id": "call_1",
            "function": {"name": "check", "arguments": arguments.to_string()}}]}}]});
        let snowflake = json!({"content_list": [{"type": "tool_use", "tool_use_id": "call_1",
            "name": "check", "input": arguments}]});
        for (format, message) in [
            ("Chat", openai::response_to_message(&chat).unwrap()),
            (
                "Snowflake",
                snowflake::response_to_message(&snowflake).unwrap(),
            ),
            (
                "Responses",
                responses_message("completed", arguments.clone()),
            ),
        ] {
            let case = format!("{format} {arguments}");
            let call = only_call(&message);
            if usable {
                let call = call.as_ref().expect(&case);
                assert_eq!(json!(call.arguments), json!({}), "{case}");
            } else {
                assert_refused(call, &case);
            }
        }
    }
}

fn only_call(message: &Message) -> &Result<CallToolRequestParams, ErrorData> {
    match message.content.as_slice() {
        [MessageContent::ToolRequest(request)] => &request.tool_call,
        other => panic!("expected one call, got {other:?}"),
    }
}

#[tokio::test]
async fn an_anthropic_error_event_keeps_its_type() {
    let overloaded = json!({"type": "error",
        "error": {"type": "overloaded_error", "message": "Overloaded"}});
    let rate_limited = json!({"type": "error",
        "error": {"type": "rate_limit_error", "message": "Slow down"}});

    for before in [vec![], text(Anthropic)] {
        let had_text = !before.is_empty();

        let answer = read(Anthropic, &[before.clone(), vec![overloaded.clone()]]).await;
        assert_eq!(answer.text, if had_text { "Hello" } else { "" });
        // Nothing may come before a refusal: the cost hold is released only
        // when the error is the first frame.
        assert_eq!(answer.frames == 0, !had_text);
        assert_eq!(answer.usage.len(), usize::from(had_text));
        let error = answer.error.expect("the event ends the answer");
        assert!(matches!(error, ProviderError::ServerError(_)), "{error:?}");
        assert!(error.is_in_band_stream_event(), "{error:?}");

        let answer = read(Anthropic, &[before, vec![rate_limited.clone()]]).await;
        let error = answer.error.expect("the event ends the answer");
        assert!(
            matches!(error, ProviderError::RateLimitExceeded { .. }),
            "{error:?}"
        );
    }
}

/// The agent gives the paid hold back when an error is the first frame. So a
/// frame goes out before it once the model has begun, and none when it has not.
#[tokio::test]
async fn an_error_is_the_first_frame_only_when_nothing_was_written() {
    for (format, kind, envelope) in [
        (Responses, "rate_limit_exceeded", text(Responses).remove(0)),
        (
            Anthropic,
            "rate_limit_error",
            json!({"type": "message_start", "message": {"id": "msg_1", "model": "test-model"}}),
        ),
    ] {
        let error = json!({"type": "error", "error": {"type": kind, "message": "Slow down"}});
        for (begun, frames) in [(vec![], 0), (call_begins(format), 1)] {
            let events = [vec![envelope.clone()], begun, vec![error.clone()]];
            let answer = read(format, &events).await;
            assert_eq!(answer.frames, frames, "{format:?}");
            let error = answer.error.expect("the event ends the answer");
            assert!(
                matches!(error, ProviderError::RateLimitExceeded { .. }),
                "{format:?}: {error:?}"
            );
        }
    }
}

#[tokio::test]
async fn a_blocked_google_prompt_is_a_finished_answer() {
    let blocked = json!({"promptFeedback": {"blockReason": "SAFETY"},
        "usageMetadata": {"promptTokenCount": 10}});
    let answer = read(Google, &[vec![blocked]]).await;
    assert!(answer.error.is_none(), "{:?}", answer.error);
    assert_eq!(answer.usage.len(), 1);
}

/// Usage may come in the middle of a call, and some servers send an empty
/// `finish_reason` with every chunk. Neither ends the call.
#[tokio::test]
async fn only_a_real_finish_reason_ends_a_chat_call() {
    let usage = json!({"model": "test-model", "choices": [],
        "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}});
    let empty_reason = chat(json!({}), Some(""));
    let begun = vec![call_begins(Chat), vec![usage, empty_reason]];

    let answer = read(Chat, &begun).await;
    assert!(answer.calls.is_empty());
    answer.assert_dropped("cut");

    let mut whole = begun;
    whole.push(call_ends(Chat, r#"{"path":"a"}"#));
    whole.push(finished(Chat));
    let answer = read(Chat, &whole).await;
    assert_eq!(answer.arguments("whole"), json!({"path": "a"}));
}

/// Only the first choice is read, so the end of another one ends nothing.
#[tokio::test]
async fn another_choice_does_not_end_a_chat_answer() {
    for reason in ["stop", "length"] {
        let other = json!({"model": "test-model", "choices": [
            {"index": 0, "delta": {}, "finish_reason": null},
            {"index": 1, "delta": {}, "finish_reason": reason}]});

        let answer = read(Chat, &[text(Chat), vec![other.clone()]]).await;
        answer.assert_dropped(reason);

        let events = [
            text(Chat),
            call_begins(Chat),
            vec![other],
            call_ends(Chat, r#"{"path":"a"}"#),
            finished(Chat),
        ];
        let answer = read(Chat, &events).await;
        assert_eq!(answer.arguments(reason), json!({"path": "a"}), "{reason}");
        assert_eq!(answer.usage[0].incomplete_reason, None, "{reason}");
    }
}

#[tokio::test]
async fn text_between_the_pieces_of_a_chat_call_is_kept() {
    let begins = json!({"content": " and", "tool_calls": [{"index": 0, "id": "call_1",
        "type": "function", "function": {"name": "check", "arguments": ""}}]});
    let events = [
        text(Chat),
        vec![chat(begins, None), chat(json!({"content": " more"}), None)],
        call_ends(Chat, r#"{"path":"a"}"#),
        finished(Chat),
    ];
    let answer = read(Chat, &events).await;
    assert_eq!(answer.text, "Hello and more");
    assert_eq!(answer.arguments("Chat"), json!({"path": "a"}));
}
