use crate::conversation::message::{Message, MessageContent, ProviderMetadata};
use crate::cost_router::cache::{is_turn_context_only_text, SystemPromptParts};
use crate::mcp_utils::extract_text_from_resource;
use crate::model::ModelConfig;
use crate::providers::base::{ProviderUsage, Usage};
use crate::providers::errors::ProviderError;
use crate::providers::model_family::ModelFamily;
use crate::providers::utils::{
    convert_image, detect_image_path, extract_reasoning_effort, is_valid_function_name,
    load_image_file, safely_parse_json, sanitize_function_name, ImageFormat,
};
use anyhow::{anyhow, Error};
use async_stream::try_stream;
use chrono;
use futures::Stream;
use rmcp::model::{
    AnnotateAble, CallToolRequestParams, Content, ErrorCode, ErrorData, RawContent, Role, Tool,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::borrow::Cow;
use std::collections::HashMap;
use std::ops::Deref;

type ToolCallData = HashMap<
    i32,
    (
        String,
        String,
        String,
        Option<serde_json::Map<String, Value>>,
    ),
>;

fn deserialize_null_default_string<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Option::<String>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Serialize, Deserialize, Debug, Default)]
struct DeltaToolCallFunction {
    name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default_string")]
    arguments: String,
}

#[derive(Serialize, Deserialize, Debug)]
struct DeltaToolCall {
    id: Option<String>,
    function: DeltaToolCallFunction,
    index: Option<i32>,
    r#type: Option<String>,
    #[serde(flatten)]
    extra: Option<serde_json::Map<String, Value>>,
}

#[derive(Serialize, Deserialize, Debug)]
#[serde(untagged)]
enum DeltaContent {
    String(String),
    Array(Vec<ContentPart>),
}

#[derive(Serialize, Deserialize, Debug)]
struct ContentPart {
    r#type: String,
    #[serde(default)]
    text: Option<String>,
    #[serde(rename = "thoughtSignature")]
    thought_signature: Option<String>,
}

#[derive(Serialize, Deserialize, Debug, Default)]
struct Delta {
    #[serde(default)]
    content: Option<DeltaContent>,
    role: Option<String>,
    tool_calls: Option<Vec<DeltaToolCall>>,
    reasoning_details: Option<Vec<Value>>,
    reasoning: Option<String>,
    reasoning_content: Option<String>,
}

impl Delta {
    /// Prefer `reasoning_content` (DeepSeek/OpenRouter) over `reasoning`
    /// (vLLM); some servers (gpt-oss via vLLM) emit both. Skip empty values.
    fn reasoning_text(&self) -> Option<&str> {
        self.reasoning_content
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| self.reasoning.as_deref().filter(|s| !s.is_empty()))
    }
}

#[derive(Serialize, Deserialize, Debug)]
struct StreamingChoice {
    #[serde(default)]
    delta: Delta,
    index: Option<i32>,
    finish_reason: Option<String>,
}

#[derive(Serialize, Deserialize, Debug)]
struct StreamingChunk {
    choices: Vec<StreamingChoice>,
    created: Option<i64>,
    id: Option<String>,
    usage: Option<Value>,
    model: Option<String>,
}

fn extract_content_and_signature(
    delta_content: Option<&DeltaContent>,
) -> (Option<String>, Option<String>) {
    match delta_content {
        Some(DeltaContent::String(s)) => (Some(s.clone()), None),
        Some(DeltaContent::Array(parts)) => {
            let text_parts: Vec<_> = parts.iter().filter(|p| p.r#type == "text").collect();

            let text = text_parts
                .iter()
                .filter_map(|p| p.text.as_deref())
                .collect::<String>();

            let signature = text_parts
                .iter()
                .find_map(|p| p.thought_signature.as_ref())
                .cloned();

            let text = if text.is_empty() { None } else { Some(text) };

            (text, signature)
        }
        None => (None, None),
    }
}

/// How much of the model's own reasoning is echoed back to the provider on the
/// next request.
///
/// This matters more than it sounds. Reasoning is the largest single item in a
/// long coding conversation: a live GLM-5.3 session measured here carried
/// 581,819 characters of `reasoning_content` from *already-finished* turns
/// inside a 1 MB request payload — over half the request, resent on every turn,
/// and the direct cause of the Z.AI 429s that prompted this change.
///
/// The policy is per-family because the vendors genuinely disagree, and two of
/// them document the echo as **required**:
///
/// - **Z.AI / GLM** defaults `clear_thinking` to true, which means the service
///   "ignores/removes reasoning_content from prior turns" on its own. Sending it
///   buys nothing and is billed and rate-limited all the same.
///   <https://docs.z.ai/api-reference/llm/chat-completion>
/// - **DeepSeek** requires the opposite when tools are in play: the intermediate
///   assistant's `reasoning_content` "must participate in the context
///   concatenation and must be passed back to the API in all subsequent user
///   interaction turns". Stripping it there is a 400.
///   <https://api-docs.deepseek.com/guides/thinking_mode/>
/// - **Moonshot / Kimi** requires the full history for the Preserved Thinking
///   models, and requires at minimum that reasoning produced "during one
///   tool-call loop" be sent back with the request.
///   <https://platform.kimi.ai/docs/guide/use-kimi-k2-thinking-model>
///
/// So the default for a family we have not verified is [`ReasoningEcho::Always`]
/// — today's behaviour, unchanged. Only families whose docs say the prior-turn
/// reasoning is discarded anyway get trimmed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReasoningEcho {
    /// Send every `reasoning_content` we have. Required by DeepSeek's tool-call
    /// mode and by Moonshot's Preserved Thinking models; the safe default for
    /// anything unverified.
    Always,
    /// Keep `reasoning_content` only on messages after the last real user
    /// message — the tool loop currently in flight — and strip everything older.
    ///
    /// Never strips the in-flight loop, because a thinking model mid-tool-loop
    /// is entitled to see what it was thinking when it asked for the tool, and
    /// that is the one part every vendor above agrees on.
    CurrentTurnOnly,
}

impl ReasoningEcho {
    /// The echo policy for a model family.
    ///
    /// Unrecognised families — which is where Moonshot/Kimi lands, since
    /// [`ModelFamily`] does not name it — keep today's behaviour on purpose.
    pub fn for_family(family: ModelFamily) -> Self {
        match family {
            // Documented as discarding prior-turn reasoning server-side.
            ModelFamily::Glm => ReasoningEcho::CurrentTurnOnly,
            // No reasoning echo is documented as required, and these families
            // carry their reasoning in fields this module does not populate.
            ModelFamily::OpenAi | ModelFamily::Xai | ModelFamily::Anthropic => {
                ReasoningEcho::CurrentTurnOnly
            }
            // DeepSeek requires it; QwenLocal is served from this machine, where
            // the payload costs nothing and some chat templates want the block;
            // Other is unverified by definition.
            ModelFamily::DeepSeek | ModelFamily::QwenLocal | ModelFamily::Other => {
                ReasoningEcho::Always
            }
        }
    }
}

/// Strip `reasoning_content` the provider has told us it will discard anyway.
///
/// Runs after [`merge_split_tool_call_messages`], which needs the field intact
/// to recognise messages the agent split out of one assistant turn.
///
/// The boundary is the last user message that is the user speaking. Two kinds
/// of `user` message are not: the image carriers this formatter adds after a
/// tool result, and per-turn host context (MOIM) that rides as its own message
/// after the tool results at the tail of every tool-loop request. Counting the
/// MOIM message as a user turn put the boundary AFTER every assistant message
/// of the loop still in flight, so a GLM model lost the reasoning behind the
/// tool call it was waiting on.
fn strip_stale_reasoning(messages: &mut [Value], echo: ReasoningEcho) {
    let strip_before = match echo {
        ReasoningEcho::Always => return,
        ReasoningEcho::CurrentTurnOnly => messages
            .iter()
            .rposition(|m| {
                m.get("role") == Some(&json!("user"))
                    && !is_image_only_user_message(m)
                    && !is_host_context_only_user_message(m)
            })
            .map(|i| i + 1)
            .unwrap_or(0),
    };

    for message in messages.iter_mut().take(strip_before) {
        if let Some(object) = message.as_object_mut() {
            object.remove("reasoning_content");
        }
    }
}

pub fn format_messages(messages: &[Message], image_format: &ImageFormat) -> Vec<Value> {
    format_messages_with_echo(messages, image_format, ReasoningEcho::CurrentTurnOnly)
}

pub fn format_messages_with_echo(
    messages: &[Message],
    image_format: &ImageFormat,
    echo: ReasoningEcho,
) -> Vec<Value> {
    let mut messages_spec = Vec::new();
    for message in messages {
        let mut converted = json!({
            "role": message.role
        });

        let mut output = Vec::new();
        let mut content_array = Vec::new();
        let mut has_non_text_content = false;
        let mut reasoning_text = String::new();

        for content in &message.content {
            match content {
                MessageContent::Text(text) => {
                    if !text.text.is_empty() {
                        if message.role == Role::User {
                            if let Some(image_path) = detect_image_path(&text.text) {
                                if let Ok(image) = load_image_file(image_path) {
                                    has_non_text_content = true;
                                    content_array.push(json!({"type": "text", "text": text.text}));
                                    content_array.push(convert_image(&image, image_format));
                                } else {
                                    content_array.push(json!({"type": "text", "text": text.text}));
                                }
                            } else {
                                content_array.push(json!({"type": "text", "text": text.text}));
                            }
                        } else {
                            content_array.push(json!({"type": "text", "text": text.text}));
                        }
                    }
                }
                MessageContent::Thinking(t) => {
                    reasoning_text.push_str(&t.thinking);
                }
                MessageContent::RedactedThinking(_) => {
                    continue;
                }
                MessageContent::SystemNotification(_) => {
                    continue;
                }
                MessageContent::ToolRequest(request) => match &request.tool_call {
                    Ok(tool_call) => {
                        let sanitized_name = sanitize_function_name(&tool_call.name);
                        let arguments_str = match &tool_call.arguments {
                            Some(args) => {
                                serde_json::to_string(args).unwrap_or_else(|_| "{}".to_string())
                            }
                            None => "{}".to_string(),
                        };

                        let tool_calls = converted
                            .as_object_mut()
                            .unwrap()
                            .entry("tool_calls")
                            .or_insert(json!([]));

                        let mut tool_call_json = json!({
                            "id": request.id,
                            "type": "function",
                            "function": {
                                "name": sanitized_name,
                                "arguments": arguments_str,
                            }
                        });

                        if let Some(metadata) = &request.metadata {
                            for (key, value) in metadata {
                                tool_call_json[key] = value.clone();
                            }
                        }

                        tool_calls.as_array_mut().unwrap().push(tool_call_json);
                    }
                    Err(e) => {
                        output.push(json!({
                            "role": "tool",
                            "content": format!("Error: {}", e),
                            "tool_call_id": request.id
                        }));
                    }
                },
                MessageContent::ToolResponse(response) => {
                    match &response.tool_result {
                        Ok(result) => {
                            // Process all content, replacing images with placeholder text
                            let mut tool_content = Vec::new();
                            let mut image_messages = Vec::new();

                            for content in result.content.iter() {
                                match content.deref() {
                                    RawContent::Image(image) => {
                                        // Add placeholder text in the tool response
                                        tool_content.push(Content::text("This tool result included an image that is uploaded in the next message."));

                                        // Create a separate image message
                                        image_messages.push(json!({
                                            "role": "user",
                                            "content": [convert_image(&image.clone().no_annotation(), image_format)]
                                        }));
                                    }
                                    RawContent::Resource(resource) => {
                                        let text = extract_text_from_resource(&resource.resource);
                                        tool_content.push(Content::text(text));
                                    }
                                    _ => {
                                        tool_content.push(content.clone());
                                    }
                                }
                            }
                            let tool_response_content: Value = json!(tool_content
                                .iter()
                                .map(|content| match content.deref() {
                                    RawContent::Text(text) => text.text.clone(),
                                    _ => String::new(),
                                })
                                .collect::<Vec<String>>()
                                .join(" "));

                            // A tool that FAILED reports it via CallToolResult::error
                            // (is_error = true) and still arrives on this Ok arm.
                            // OpenAI's `role: tool` message has no is_error field, so
                            // the content IS the only channel — mark it the same way
                            // the transport-error arm below does, rather than letting
                            // an ordinary tool failure read as a success.
                            let tool_response_content = if result.is_error.unwrap_or(false) {
                                json!(format!(
                                    "The tool call returned the following error:\n{}",
                                    tool_response_content.as_str().unwrap_or_default()
                                ))
                            } else {
                                tool_response_content
                            };
                            // First add the tool response with all content
                            output.push(json!({
                                "role": "tool",
                                "content": tool_response_content,
                                "tool_call_id": response.id
                            }));
                            // Then add any image messages that need to follow
                            output.extend(image_messages);
                        }
                        Err(e) => {
                            // A tool result error is shown as output so the model can interpret the error message
                            output.push(json!({
                                "role": "tool",
                                "content": format!("The tool call returned the following error:\n{}", e),
                                "tool_call_id": response.id
                            }));
                        }
                    }
                }
                MessageContent::ToolConfirmationRequest(_) => {}
                MessageContent::ActionRequired(_) => {}
                MessageContent::Image(image) => {
                    if message.role == Role::User {
                        has_non_text_content = true;
                        content_array.push(convert_image(image, image_format));
                    } else {
                        content_array.push(json!({
                            "type": "text",
                            "text": "[Image content removed - not supported in assistant messages]"
                        }));
                    }
                }
                MessageContent::FrontendToolRequest(request) => match &request.tool_call {
                    Ok(tool_call) => {
                        let sanitized_name = sanitize_function_name(&tool_call.name);
                        let arguments_str = match &tool_call.arguments {
                            Some(args) => {
                                serde_json::to_string(args).unwrap_or_else(|_| "{}".to_string())
                            }
                            None => "{}".to_string(),
                        };

                        let tool_calls = converted
                            .as_object_mut()
                            .unwrap()
                            .entry("tool_calls")
                            .or_insert(json!([]));

                        tool_calls.as_array_mut().unwrap().push(json!({
                            "id": request.id,
                            "type": "function",
                            "function": {
                                "name": sanitized_name,
                                "arguments": arguments_str,
                            }
                        }));
                    }
                    Err(e) => {
                        output.push(json!({
                            "role": "tool",
                            "content": format!("Error: {}", e),
                            "tool_call_id": request.id
                        }));
                    }
                },
            }
        }

        if !content_array.is_empty() {
            if has_non_text_content {
                converted["content"] = json!(content_array);
            } else {
                let texts: Vec<String> = content_array
                    .iter()
                    .filter_map(|v| v["text"].as_str().map(|s| s.to_string()))
                    .collect();
                converted["content"] = json!(texts.join("\n"));
            }
        }

        // Some strict OpenAI-compatible providers require "content" to be present
        // (even as null) when tool_calls are provided. See #6717.
        if message.role == Role::Assistant
            && converted.get("tool_calls").is_some()
            && converted.get("content").is_none()
        {
            converted["content"] = json!(null);
        }

        // Include reasoning_content only when non-empty.
        // Kimi rejects empty reasoning_content (""), so we must omit it entirely
        // when there's no reasoning to send.
        if !reasoning_text.is_empty() {
            converted["reasoning_content"] = json!(reasoning_text);
        }

        let has_body = converted.get("content").is_some() || converted.get("tool_calls").is_some();
        if message.role == Role::Assistant {
            // The assistant message (with its tool_calls) first, then any
            // `role: tool` error items that answer those calls.
            if has_body {
                messages_spec.push(converted);
            }
            messages_spec.extend(output);
        } else {
            // A user-role Message can carry tool results AND its own content
            // (text such as per-turn host context, images). The wire contract is
            // that an assistant message with `tool_calls` is followed at once by
            // the `role: tool` messages answering it, so every tool item goes
            // first, in order; the image carriers the results produced follow,
            // then the message's own user content. Emitting the user content
            // first (the old `insert(0, ..)`) put a `user` message between the
            // tool call and its result, which OpenAI, DeepSeek, Azure and xAI
            // reject with a 400.
            let (tool_items, result_carriers): (Vec<Value>, Vec<Value>) = output
                .into_iter()
                .partition(|item| item.get("role") == Some(&json!("tool")));
            messages_spec.extend(tool_items);
            messages_spec.extend(result_carriers);
            if has_body {
                messages_spec.push(converted);
            }
        }
    }

    merge_split_tool_call_messages(&mut messages_spec);
    strip_stale_reasoning(&mut messages_spec, echo);
    messages_spec
}

/// The agent splits a single assistant response with N tool_calls into N
/// interleaved `asst(TC)/tool` pairs, cloning `reasoning_content` onto each.
/// This function merges them back into one assistant message with all tool_calls,
/// followed by the tool results — the standard OpenAI format.
///
/// Only merges when `reasoning_content` is present and matches, since that is
/// the only signal that messages were split from the same turn.
fn merge_split_tool_call_messages(messages: &mut Vec<Value>) {
    let mut i = 0;
    while i < messages.len() {
        let is_assistant_tool_call = messages[i].get("role") == Some(&json!("assistant"))
            && messages[i]
                .get("tool_calls")
                .and_then(|tc| tc.as_array())
                .is_some_and(|a| !a.is_empty());
        let base_reasoning = messages[i].get("reasoning_content");

        if !is_assistant_tool_call || base_reasoning.is_none() {
            i += 1;
            continue;
        }
        let base_reasoning = base_reasoning.unwrap().clone();

        let mut extra_tool_calls: Vec<Value> = Vec::new();
        let mut collected: Vec<Value> = Vec::new();
        let mut scan = i + 1;

        loop {
            if scan >= messages.len() || messages[scan].get("role") != Some(&json!("tool")) {
                break;
            }

            // Skip past tool result and any image-only user messages that
            // format_messages inserts after tool results containing images.
            let mut peek = scan + 1;
            while peek < messages.len() && is_image_only_user_message(&messages[peek]) {
                peek += 1;
            }

            if peek >= messages.len() {
                break;
            }
            let next = &messages[peek];
            let has_no_content = next.get("content").is_none_or(|c| {
                c.is_null()
                    || c.as_str().is_some_and(|s| s.is_empty())
                    || c.as_array().is_some_and(|a| a.is_empty())
            });
            let is_split = next.get("role") == Some(&json!("assistant"))
                && next
                    .get("tool_calls")
                    .and_then(|tc| tc.as_array())
                    .is_some_and(|a| !a.is_empty())
                && has_no_content
                && next.get("reasoning_content") == Some(&base_reasoning);

            if !is_split {
                break;
            }

            collected.extend(messages[scan..peek].iter().cloned());
            if let Some(tc) = messages[peek]
                .get("tool_calls")
                .and_then(|tc| tc.as_array())
            {
                extra_tool_calls.extend(tc.iter().cloned());
            }
            scan = peek + 1;
        }

        if extra_tool_calls.is_empty() {
            i += 1;
            continue;
        }

        if let Some(base_tc) = messages[i]
            .get_mut("tool_calls")
            .and_then(|tc| tc.as_array_mut())
        {
            base_tc.extend(extra_tool_calls);
        }

        let insert_at = i + 1;
        messages.drain(insert_at..scan);
        let num_collected = collected.len();
        for (j, msg) in collected.into_iter().enumerate() {
            messages.insert(insert_at + j, msg);
        }

        i = insert_at + num_collected;
    }
}

/// True if `msg` is a `user` message holding per-turn host context and nothing
/// else (see [`is_turn_context_only_text`]) — MOIM riding as its own message
/// after the tool results, not the user speaking.
fn is_host_context_only_user_message(msg: &Value) -> bool {
    if msg.get("role") != Some(&json!("user")) {
        return false;
    }
    match msg.get("content") {
        Some(Value::String(text)) => is_turn_context_only_text(text),
        Some(Value::Array(items)) => {
            !items.is_empty()
                && items.iter().all(|item| {
                    item.get("type") == Some(&json!("text"))
                        && item
                            .get("text")
                            .and_then(Value::as_str)
                            .is_some_and(is_turn_context_only_text)
                })
        }
        _ => false,
    }
}

/// True if `msg` is a synthetic image-only user message (content is exclusively image_url items).
fn is_image_only_user_message(msg: &Value) -> bool {
    msg.get("role") == Some(&json!("user"))
        && msg
            .get("content")
            .and_then(|c| c.as_array())
            .is_some_and(|arr| {
                !arr.is_empty()
                    && arr
                        .iter()
                        .all(|item| item.get("type") == Some(&json!("image_url")))
            })
}

pub fn format_tools(tools: &[Tool]) -> anyhow::Result<Vec<Value>> {
    let mut tool_names = std::collections::HashSet::new();
    let mut result = Vec::new();

    for tool in tools {
        if !tool_names.insert(&tool.name) {
            return Err(anyhow!("Duplicate tool name: {}", tool.name));
        }

        result.push(json!({
            "type": "function",
            "function": {
                "name": tool.name,
                "description": tool.description,
                "parameters": tool.input_schema,
            }
        }));
    }

    Ok(result)
}

/// What the model reads back when a call's arguments cannot be used. The tool
/// does not run.
fn tool_arguments_error(id: &str, problem: &str, arguments: &str) -> ErrorData {
    ErrorData {
        code: ErrorCode::INVALID_PARAMS,
        message: Cow::from(format!(
            "Could not interpret tool use parameters for id {id}: {problem}. Raw arguments: '{arguments}'"
        )),
        data: None,
    }
}

/// The error for a call the provider stopped in the middle.
pub(crate) fn cut_off_call_error(id: &str, arguments: &str) -> ErrorData {
    tool_arguments_error(id, "the answer was cut off inside this call", arguments)
}

/// A tool call from the argument text a provider sent. No text means `{}`: ask
/// [`cut_off_call_error`] first when the call may not be complete.
pub(crate) fn parse_tool_call(
    id: &str,
    name: String,
    arguments: &str,
) -> Result<CallToolRequestParams, ErrorData> {
    let arguments = if arguments.is_empty() {
        Value::Null
    } else {
        safely_parse_json(arguments)
            .map_err(|e| tool_arguments_error(id, &e.to_string(), arguments))?
    };
    tool_call_from_json(id, name, arguments)
}

/// A tool call from arguments that are JSON already. `null` and `[]` say "no
/// arguments"; anything else that is no object goes back to the model.
pub(crate) fn tool_call_from_json(
    id: &str,
    name: String,
    arguments: Value,
) -> Result<CallToolRequestParams, ErrorData> {
    let arguments = match arguments {
        Value::Object(arguments) => arguments,
        Value::Null => serde_json::Map::new(),
        Value::Array(items) if items.is_empty() => serde_json::Map::new(),
        other => {
            let problem = "the arguments are not a JSON object";
            return Err(tool_arguments_error(id, problem, &other.to_string()));
        }
    };
    Ok(CallToolRequestParams::new(name).with_arguments(arguments))
}

/// Convert OpenAI's API response to internal Message format
pub fn response_to_message(response: &Value) -> anyhow::Result<Message> {
    let Some(original) = response
        .get("choices")
        .and_then(|c| c.get(0))
        .and_then(|m| m.get("message"))
    else {
        if let Some(error) = response.get("error") {
            let error_message = error
                .get("message")
                .and_then(|m| m.as_str())
                .unwrap_or("Unknown error");
            return Err(anyhow::anyhow!("API error: {}", error_message));
        }
        return Err(anyhow::anyhow!(
            "No message in API response. This may indicate a quota limit or other restriction."
        ));
    };

    let mut content = Vec::new();

    // Capture reasoning content if present (DeepSeek uses "reasoning_content", vLLM uses "reasoning")
    let reasoning_value = original
        .get("reasoning_content")
        .or_else(|| original.get("reasoning"));
    if let Some(reasoning_content) = reasoning_value {
        if let Some(reasoning_str) = reasoning_content.as_str() {
            if !reasoning_str.is_empty() {
                content.push(MessageContent::thinking(reasoning_str, ""));
            }
        }
    }

    if let Some(text) = original.get("content") {
        if let Some(text_str) = text.as_str() {
            content.push(MessageContent::text(text_str));
        }
    }

    if let Some(tool_calls) = original.get("tool_calls") {
        if let Some(tool_calls_array) = tool_calls.as_array() {
            let hit_output_limit = response
                .pointer("/choices/0/finish_reason")
                .and_then(Value::as_str)
                == Some("length");
            for (position, tool_call) in tool_calls_array.iter().enumerate() {
                let id = tool_call["id"].as_str().unwrap_or_default().to_string();
                let function_name = tool_call["function"]["name"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();

                // Get the raw arguments string from the LLM.
                let arguments_str = tool_call["function"]["arguments"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();

                // The limit can only cut the last call.
                let cut_off = hit_output_limit
                    && arguments_str.is_empty()
                    && position + 1 == tool_calls_array.len();

                let standard_fields = ["id", "function", "type", "index"];
                let metadata: Option<serde_json::Map<String, Value>> = tool_call
                    .as_object()
                    .map(|obj| {
                        obj.iter()
                            .filter(|(k, _)| !standard_fields.contains(&k.as_str()))
                            .map(|(k, v)| (k.clone(), v.clone()))
                            .collect()
                    })
                    .filter(|m: &serde_json::Map<String, Value>| !m.is_empty());

                if !is_valid_function_name(&function_name) {
                    let error = ErrorData {
                        code: ErrorCode::INVALID_REQUEST,
                        message: Cow::from(format!(
                            "The provided function name '{}' had invalid characters, it must match this regex [a-zA-Z0-9_-]+",
                            function_name
                        )),
                        data: None,
                    };
                    content.push(MessageContent::tool_request_with_metadata(
                        id,
                        Err(error),
                        metadata.as_ref(),
                    ));
                } else {
                    let call = if cut_off {
                        Err(cut_off_call_error(&id, &arguments_str))
                    } else {
                        parse_tool_call(&id, function_name, &arguments_str)
                    };
                    content.push(MessageContent::tool_request_with_metadata(
                        id,
                        call,
                        metadata.as_ref(),
                    ));
                }
            }
        }
    }

    Ok(Message::new(
        Role::Assistant,
        chrono::Utc::now().timestamp(),
        content,
    ))
}

pub fn get_usage(usage: &Value) -> Usage {
    let usage = usage
        .get("usage")
        .filter(|nested| nested.is_object())
        .unwrap_or(usage);

    // Try standard OpenAI fields first, then fall back to Ollama-native fields
    // (prompt_eval_count / eval_count) for compatibility with older Ollama builds
    // that don't translate to OpenAI field names.
    // Parse the value before falling back so that present-but-null keys
    // (e.g. "completion_tokens": null) don't block the fallback.
    let input_tokens = usage
        .get("prompt_tokens")
        .and_then(|v| v.as_i64())
        .or_else(|| usage.get("prompt_eval_count").and_then(|v| v.as_i64()))
        .map(|v| v as i32);

    let output_tokens = usage
        .get("completion_tokens")
        .and_then(|v| v.as_i64())
        .or_else(|| usage.get("eval_count").and_then(|v| v.as_i64()))
        .map(|v| v as i32);

    // Three shapes in the wild, and reading only some of them is how a warm
    // cache reports as a cold one — the tokens stay folded into the plain input
    // bucket, the ledger records `cache_read_tokens = 0`, and a 70%-hit path
    // becomes indistinguishable from a 0%-hit path:
    //
    // 1. `cache_read_input_tokens` — Anthropic's flat name, sent by gateways
    //    that proxy Anthropic models over an OpenAI-shaped API (OpenRouter,
    //    LiteLLM). Tried first so those keep their existing values.
    // 2. `prompt_cache_hit_tokens` — DeepSeek's own name, alongside
    //    `prompt_cache_miss_tokens` (<https://api-docs.deepseek.com>).
    // 3. `prompt_tokens_details.cached_tokens` — the OpenAI shape, copied by
    //    Z.AI, xAI, Groq and most GLM-compatible hosts
    //    (<https://docs.z.ai/api-reference/llm/chat-completion>).
    //
    // All three are a *subset* of `prompt_tokens`, which is exactly the
    // breakdown `canonical::cost` expects. Reading them costs nothing where no
    // cache-read rate is published (those tokens stay in the input bucket) and
    // makes cache hits visible where one is.
    let cache_read_input_tokens = usage
        .get("cache_read_input_tokens")
        .and_then(|v| v.as_i64())
        .or_else(|| {
            usage
                .get("prompt_cache_hit_tokens")
                .and_then(|v| v.as_i64())
        })
        .or_else(|| {
            usage
                .get("prompt_tokens_details")
                .and_then(|d| d.get("cached_tokens"))
                .and_then(|v| v.as_i64())
        })
        .map(|v| v as i32);

    // Cache *writes* are deliberately NOT inferred from DeepSeek's
    // `prompt_cache_miss_tokens` or OpenAI's uncached remainder. Those are
    // ordinary fresh input on a provider with no write premium — calling them
    // "cache creation" would invent a billable category that does not exist and,
    // where a model's pricing does carry a `cache_write` rate, would bill fresh
    // input at it. Only a provider that explicitly reports a creation count gets
    // one.
    let cache_write_input_tokens = usage
        .get("cache_creation_input_tokens")
        .and_then(|v| v.as_i64())
        .map(|v| v as i32);

    let total_tokens = usage
        .get("total_tokens")
        .and_then(|v| v.as_i64())
        .map(|v| v as i32)
        .or_else(|| match (input_tokens, output_tokens) {
            (Some(input), Some(output)) => Some(input.saturating_add(output)),
            _ => None,
        });

    Usage::new(input_tokens, output_tokens, total_tokens)
        .with_cache_tokens(cache_read_input_tokens, cache_write_input_tokens)
}

fn observe_stream_model(
    model: Option<&str>,
    observed_model: &mut Option<String>,
    conflicted: &mut bool,
) {
    let Some(model) = model.filter(|model| !model.trim().is_empty()) else {
        return;
    };
    match observed_model.as_deref() {
        Some(previous) if previous != model => {
            *conflicted = true;
            *observed_model = None;
        }
        None if !*conflicted => *observed_model = Some(model.to_string()),
        _ => {}
    }
}

fn reconcile_stream_usage_model(
    usage: &mut ProviderUsage,
    observed_model: &Option<String>,
    conflicted: bool,
) {
    usage.served_model_observed = if conflicted {
        None
    } else {
        observed_model.clone()
    };
}

fn extract_usage_with_output_tokens(
    chunk: &StreamingChunk,
    served_model_observed: Option<&str>,
) -> Option<ProviderUsage> {
    chunk
        .usage
        .as_ref()
        .map(|u| {
            let model = chunk
                .model
                .as_deref()
                .filter(|model| !model.trim().is_empty())
                .or(served_model_observed)
                .unwrap_or("unknown");
            ProviderUsage {
                usage: get_usage(u),
                model: model.to_string(),
                served_model_observed: served_model_observed.map(str::to_string),
                invocation_id: None,
                incomplete_reason: None,
            }
        })
        .filter(|u| u.usage.output_tokens.is_some())
}

/// Validates and fixes tool schemas to ensure they have proper parameter structure.
/// If parameters exist, ensures they have properties and required fields, or removes parameters entirely.
pub fn validate_tool_schemas(tools: &mut [Value]) {
    for tool in tools.iter_mut() {
        if let Some(function) = tool.get_mut("function") {
            if let Some(parameters) = function.get_mut("parameters") {
                if parameters.is_object() {
                    ensure_valid_json_schema(parameters);
                }
            }
        }
    }
}

/// Ensures that the given JSON value follows the expected JSON Schema structure.
fn ensure_valid_json_schema(schema: &mut Value) {
    if let Some(params_obj) = schema.as_object_mut() {
        // Check if this is meant to be an object type schema
        let is_object_type = params_obj
            .get("type")
            .and_then(|t| t.as_str())
            .is_none_or(|t| t == "object"); // Default to true if no type is specified

        // Only apply full schema validation to object types
        if is_object_type {
            // Ensure required fields exist with default values
            params_obj.entry("properties").or_insert_with(|| json!({}));
            params_obj.entry("required").or_insert_with(|| json!([]));
            params_obj.entry("type").or_insert_with(|| json!("object"));

            // Recursively validate properties if it exists
            if let Some(properties) = params_obj.get_mut("properties") {
                if let Some(properties_obj) = properties.as_object_mut() {
                    for (_key, prop) in properties_obj.iter_mut() {
                        if prop.is_object()
                            && prop.get("type").and_then(|t| t.as_str()) == Some("object")
                        {
                            ensure_valid_json_schema(prop);
                        }
                    }
                }
            }
        }
    }
}

fn strip_data_prefix(line: &str) -> Option<&str> {
    // SSE spec allows both "data: value" and "data:value" (space after colon is optional)
    line.strip_prefix("data: ")
        .or_else(|| line.strip_prefix("data:"))
        .map(|s| s.trim())
}

fn parse_streaming_chunk(line: &str) -> Result<StreamingChunk, ProviderError> {
    let value: Value = serde_json::from_str(line).map_err(|e| {
        ProviderError::RequestFailed(format!("Failed to parse streaming chunk: {e}: {line:?}"))
    })?;

    if let Some(error) = value.get("error") {
        let message = error
            .get("message")
            .and_then(|m| m.as_str())
            .unwrap_or("Unknown server error");
        return Err(ProviderError::ServerError(message.to_string()));
    }

    if value.get("object").and_then(|o| o.as_str()) == Some("error") {
        let message = value
            .get("message")
            .and_then(|m| m.as_str())
            .unwrap_or("Unknown server error");
        return Err(ProviderError::ServerError(message.to_string()));
    }

    serde_json::from_value(value).map_err(|e| {
        ProviderError::RequestFailed(format!("Failed to parse streaming chunk: {e}: {line:?}"))
    })
}

/// The end mark in this chunk, if it has one. Only the first choice is read, so
/// only it can end the answer. Some servers send an empty `finish_reason` on
/// every chunk; that is no end mark.
fn finish_reason(chunk: &StreamingChunk) -> Option<&str> {
    let reason = chunk.choices.first()?.finish_reason.as_deref();
    reason.filter(|reason| !reason.is_empty())
}

pub fn response_to_streaming_message<S>(
    mut stream: S,
) -> impl Stream<Item = anyhow::Result<(Option<Message>, Option<ProviderUsage>)>> + 'static
where
    S: Stream<Item = anyhow::Result<String>> + Unpin + Send + 'static,
{
    try_stream! {
        use futures::StreamExt;

        let mut accumulated_reasoning: Vec<Value> = Vec::new();
        let mut accumulated_reasoning_content = String::new();
        let mut last_signature: Option<String> = None;
        let mut observed_model: Option<String> = None;
        let mut model_observation_conflicted = false;
        let mut final_usage: Option<ProviderUsage> = None;
        let mut incomplete_reason: Option<String> = None;
        // The end mark came: a `finish_reason` or `[DONE]`.
        let mut finished = false;

        'outer: while let Some(response) = stream.next().await {
            let response_str = match response {
                Ok(response) => response,
                Err(error) => {
                    if let Some(mut usage) = final_usage.take() {
                        reconcile_stream_usage_model(
                            &mut usage,
                            &observed_model,
                            model_observation_conflicted,
                        );
                        yield (None, Some(usage));
                    }
                    Err(error)?
                }
            };
            let line = strip_data_prefix(&response_str);

            if line.is_some_and(|l| l == "[DONE]") {
                finished = true;
                break 'outer;
            }

            if line.is_none() || line.is_some_and(|l| l.is_empty()) {
                continue
            }

            let chunk: StreamingChunk = match parse_streaming_chunk(
                line.ok_or_else(|| anyhow!("unexpected stream format"))?
            ) {
                Ok(chunk) => chunk,
                Err(error) => {
                    if let Some(mut usage) = final_usage.take() {
                        reconcile_stream_usage_model(
                            &mut usage,
                            &observed_model,
                            model_observation_conflicted,
                        );
                        yield (None, Some(usage));
                    }
                    Err(anyhow::Error::from(error))?
                }
            };
            if finish_reason(&chunk) == Some("length") {
                incomplete_reason = Some("length".to_string());
            }
            finished |= finish_reason(&chunk).is_some();
            observe_stream_model(
                chunk.model.as_deref(),
                &mut observed_model,
                &mut model_observation_conflicted,
            );
            let served_model = (!model_observation_conflicted)
                .then_some(observed_model.as_deref())
                .flatten();

            if !chunk.choices.is_empty() {
                if let Some(details) = &chunk.choices[0].delta.reasoning_details {
                    accumulated_reasoning.extend(details.iter().cloned());
                }
                if let Some(rc) = chunk.choices[0].delta.reasoning_text() {
                    accumulated_reasoning_content.push_str(rc);
                }
            }

            if let Some(usage) = extract_usage_with_output_tokens(&chunk, served_model) {
                final_usage = Some(usage);
            }

            if chunk.choices.is_empty() {
                // Usage is emitted after the full response so later conflicting
                // model frames cannot leave stale served-model attribution.
                yield (None, None)
            } else if chunk.choices[0].delta.tool_calls.as_ref().is_some_and(|tc| !tc.is_empty()) {
                let mut tool_call_data: ToolCallData = HashMap::new();

                if let Some(tool_calls) = &chunk.choices[0].delta.tool_calls {
                    for tool_call in tool_calls {
                        if let (Some(index), Some(id), Some(name)) = (tool_call.index, &tool_call.id, &tool_call.function.name) {
                            tool_call_data.insert(index, (id.clone(), name.clone(), tool_call.function.arguments.clone(), tool_call.extra.clone()));
                        }
                    }
                }

                // Text that comes with the calls goes out with them.
                let (text, _) = extract_content_and_signature(chunk.choices[0].delta.content.as_ref());
                let mut text = text.unwrap_or_default();

                let is_complete = finish_reason(&chunk).is_some();
                let mut stream_done = false;

                if !is_complete {
                    let mut done = false;
                    while !done {
                        if let Some(response_chunk) = stream.next().await {
                            let response_str = match response_chunk {
                                Ok(response) => response,
                                Err(error) => {
                                    if let Some(mut usage) = final_usage.take() {
                                        reconcile_stream_usage_model(
                                            &mut usage,
                                            &observed_model,
                                            model_observation_conflicted,
                                        );
                                        yield (None, Some(usage));
                                    }
                                    Err(error)?
                                }
                            };
                            if let Some(line) = strip_data_prefix(&response_str) {
                                if line == "[DONE]" {
                                    // Also the end mark of the calls read so far.
                                    finished = true;
                                    stream_done = true;
                                    break;
                                }

                                let tool_chunk: StreamingChunk = match parse_streaming_chunk(line) {
                                    Ok(chunk) => chunk,
                                    Err(error) => {
                                        if let Some(mut usage) = final_usage.take() {
                                            reconcile_stream_usage_model(
                                                &mut usage,
                                                &observed_model,
                                                model_observation_conflicted,
                                            );
                                            yield (None, Some(usage));
                                        }
                                        Err(anyhow::Error::from(error))?
                                    }
                                };
                                if finish_reason(&tool_chunk) == Some("length") {
                                    incomplete_reason = Some("length".to_string());
                                }
                                observe_stream_model(
                                    tool_chunk.model.as_deref(),
                                    &mut observed_model,
                                    &mut model_observation_conflicted,
                                );
                                let served_model = (!model_observation_conflicted)
                                    .then_some(observed_model.as_deref())
                                    .flatten();

                                if let Some(chunk_usage) = extract_usage_with_output_tokens(&tool_chunk, served_model) {
                                    final_usage = Some(chunk_usage);
                                }

                                if !tool_chunk.choices.is_empty() {
                                    if let Some(details) = &tool_chunk.choices[0].delta.reasoning_details {
                                        accumulated_reasoning.extend(details.iter().cloned());
                                    }
                                    if let Some(rc) = tool_chunk.choices[0].delta.reasoning_text() {
                                        accumulated_reasoning_content.push_str(rc);
                                    }
                                    if let (Some(more), _) = extract_content_and_signature(tool_chunk.choices[0].delta.content.as_ref()) {
                                        text.push_str(&more);
                                    }
                                    if let Some(delta_tool_calls) = &tool_chunk.choices[0].delta.tool_calls {
                                        for delta_call in delta_tool_calls {
                                            if let Some(index) = delta_call.index {
                                                if let Some((_, _, ref mut args, ref mut extra)) = tool_call_data.get_mut(&index) {
                                                    args.push_str(&delta_call.function.arguments);
                                                    if extra.is_none() && delta_call.extra.is_some() {
                                                        *extra = delta_call.extra.clone();
                                                    } else if let (Some(existing), Some(new_extra)) = (extra.as_mut(), &delta_call.extra) {
                                                        for (key, value) in new_extra {
                                                            existing.entry(key.clone()).or_insert(value.clone());
                                                        }
                                                    }
                                                } else if let (Some(id), Some(name)) = (&delta_call.id, &delta_call.function.name) {
                                                    tool_call_data.insert(index, (id.clone(), name.clone(), delta_call.function.arguments.clone(), delta_call.extra.clone()));
                                                }
                                            }
                                        }
                                    }
                                }
                                // A chunk without choices (usage only) does not end the calls.
                                if finish_reason(&tool_chunk).is_some() {
                                    finished = true;
                                    done = true;
                                }
                            }
                        } else {
                            // The stream ended inside the calls. They are not
                            // whole, so none of them may run.
                            finished = false;
                            break 'outer;
                        }
                    }
                }

                let _metadata: Option<ProviderMetadata> = if !accumulated_reasoning.is_empty() {
                    let mut map = ProviderMetadata::new();
                    map.insert("reasoning_details".to_string(), json!(accumulated_reasoning));
                    Some(map)
                } else {
                    None
                };

                let mut contents = Vec::new();
                if !accumulated_reasoning_content.is_empty() {
                    contents.push(MessageContent::thinking(&accumulated_reasoning_content, ""));
                    accumulated_reasoning_content.clear();
                }
                if !text.is_empty() {
                    contents.push(MessageContent::text(text));
                }
                let mut sorted_indices: Vec<_> = tool_call_data.keys().cloned().collect();
                sorted_indices.sort();
                let last_index = sorted_indices.last().copied();

                for index in sorted_indices {
                    if let Some((id, function_name, arguments, extra_fields)) = tool_call_data.get(&index) {
                        // The limit can only cut the last call.
                        let cut_off = incomplete_reason.is_some()
                            && arguments.is_empty()
                            && Some(index) == last_index;

                        let metadata = if let Some(sig) = &last_signature {
                            let mut combined = extra_fields.clone().unwrap_or_default();
                            combined.insert(
                                crate::providers::formats::google::THOUGHT_SIGNATURE_KEY.to_string(),
                                json!(sig)
                            );
                            Some(combined)
                        } else {
                            extra_fields.as_ref().filter(|m| !m.is_empty()).cloned()
                        };

                        let call = if cut_off {
                            Err(cut_off_call_error(id, arguments))
                        } else {
                            parse_tool_call(id, function_name.clone(), arguments)
                        };
                        contents.push(MessageContent::tool_request_with_metadata(
                            id.clone(),
                            call,
                            metadata.as_ref(),
                        ));
                    }
                }

                let mut msg = Message::new(
                    Role::Assistant,
                    chrono::Utc::now().timestamp(),
                    contents,
                );

                // Add ID if present
                if let Some(id) = chunk.id {
                    msg = msg.with_id(id);
                }

                yield (Some(msg), None);

                if stream_done {
                    break 'outer;
                }
            } else if chunk.choices[0].delta.content.is_some() || chunk.choices[0].delta.reasoning_text().is_some() {
                let mut content = Vec::new();

                if let Some(reasoning) = chunk.choices[0].delta.reasoning_text() {
                    let signature = last_signature.as_deref().unwrap_or("");
                    content.push(MessageContent::thinking(reasoning, signature));
                }

                let (text_content, thought_signature) = extract_content_and_signature(chunk.choices[0].delta.content.as_ref());

                if let Some(sig) = thought_signature {
                    last_signature = Some(sig);
                }

                if let Some(text) = text_content {
                    if !text.is_empty() {
                        content.push(MessageContent::text(&text));
                    }
                }

                if !content.is_empty() {
                    let mut msg = Message::new(
                        Role::Assistant,
                        chrono::Utc::now().timestamp(),
                        content,
                    );

                    if let Some(id) = chunk.id {
                        msg = msg.with_id(id);
                    }

                    yield (Some(msg), None)
                }
            }
        }

        if !finished {
            if let Some(mut usage) = final_usage.take() {
                reconcile_stream_usage_model(
                    &mut usage,
                    &observed_model,
                    model_observation_conflicted,
                );
                yield (None, Some(usage));
            }
            Err(anyhow::Error::from(ProviderError::stream_ended_early()))?;
        }

        if final_usage.is_none() && incomplete_reason.is_some() {
            final_usage = Some(ProviderUsage::new(
                observed_model.clone().unwrap_or_else(|| "unknown".to_string()),
                crate::providers::base::Usage::default(),
            ));
        }
        if let Some(mut usage) = final_usage {
            usage.incomplete_reason = incomplete_reason;
            reconcile_stream_usage_model(
                &mut usage,
                &observed_model,
                model_observation_conflicted,
            );
            yield (None, Some(usage));
        }
    }
}

/// Build a chat/completions payload from a system prompt with no volatile tail.
///
/// Byte-identical to what this function has always produced: it forwards to
/// [`create_request_split`] with an all-stable prompt, and an empty volatile
/// suffix adds no message.
pub fn create_request(
    model_config: &ModelConfig,
    system: &str,
    messages: &[Message],
    tools: &[Tool],
    image_format: &ImageFormat,
    for_streaming: bool,
) -> anyhow::Result<Value, Error> {
    create_request_split(
        model_config,
        &SystemPromptParts::all_stable(system.to_string()),
        messages,
        tools,
        image_format,
        for_streaming,
    )
}

/// Build a chat/completions payload that keeps the prompt cache's prefix intact.
///
/// The OpenAI wire shape has no `cache_control` marker: every provider that
/// caches on it — DeepSeek, Z.AI, OpenAI itself — does so **automatically, on an
/// exact byte/token prefix** of the rendered prompt. The first byte that differs
/// from the previous request ends the cacheable region, and everything after it
/// is re-tokenised and re-billed at the full input rate. Exactly where a given
/// provider splices the tool schemas into that rendering is its own business;
/// what is fixed for all of them is that the leading system message comes first
/// and the conversation follows it.
///
/// That is why the turn-volatile tail cannot ride inside the system message.
/// Concatenated there (`stable + volatile`, the old shape) it sits UPSTREAM of
/// the whole conversation — and of the tool schemas, wherever they land — so a
/// single changed live-status counter (a briefing that was unread last turn, a
/// worker that flipped to "engine pending") evicts every prior turn from the
/// cache and leaves only the stable system block cached. On the
/// Anthropic path the same prompt caches far better purely because that API
/// orders tools BEFORE system, putting them upstream of the volatile block by
/// accident of wire format.
///
/// The fix is placement, not deletion: the volatile suffix is emitted as a
/// trailing `system` message AFTER the conversation, so the cacheable prefix
/// covers the stable system prompt, the tool schemas, and the entire history.
/// The suffix is never persisted into the conversation, so next turn's history
/// is byte-identical to this turn's — the divergence point stays pinned to the
/// very end of the request, which is the best any prefix cache can do.
/// An operator-chosen `reasoning_effort` for a model the OpenAI name rules do
/// not cover: the model's `reasoning_effort` request param, else the
/// `PERMAGENT_REASONING_EFFORT` config/env value. Blank means unset.
fn explicit_reasoning_effort(model_config: &ModelConfig) -> Option<String> {
    model_config
        .get_config_param::<String>("reasoning_effort", "PERMAGENT_REASONING_EFFORT")
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

pub fn create_request_split(
    model_config: &ModelConfig,
    system: &SystemPromptParts,
    messages: &[Message],
    tools: &[Tool],
    image_format: &ImageFormat,
    for_streaming: bool,
) -> anyhow::Result<Value, Error> {
    if model_config.model_name.starts_with("o1-mini") {
        return Err(anyhow!(
            "o1-mini model is not currently supported since Permagent uses tool calling and o1-mini does not support it. Please use o1 or o3 models instead."
        ));
    }

    let (model_name, reasoning_effort) = extract_reasoning_effort(&model_config.model_name);
    let is_reasoning_model = reasoning_effort.is_some();

    let system_role = if is_reasoning_model {
        "developer"
    } else {
        "system"
    };
    let system_message = json!({
        "role": system_role,
        "content": system.stable_prefix()
    });

    // Provider id is not threaded down here; the model id is the signal that
    // actually decides the family anyway (and the only one that survives an
    // aggregator), so resolve on it alone.
    let echo = ReasoningEcho::for_family(ModelFamily::resolve("", &model_config.model_name));
    let messages_spec = format_messages_with_echo(messages, image_format, echo);
    let mut tools_spec = format_tools(tools)?;

    validate_tool_schemas(&mut tools_spec);

    let mut messages_array = vec![system_message];
    messages_array.extend(messages_spec);

    // The turn-volatile tail, last of all — see this function's doc comment.
    // Same role as the leading block because it is the same kind of content
    // (instructions from the harness, not something the user said); putting it
    // in a `user` message would misattribute it and, worse, would have to be
    // folded into the real last user message, which would then differ between
    // the turn that sent it and the turn that replays it as history.
    if !system.volatile_suffix().is_empty() {
        messages_array.push(json!({
            "role": system_role,
            "content": system.volatile_suffix(),
        }));
    }

    let mut payload = json!({
        "model": model_name,
        "messages": messages_array
    });

    if let Some(effort) = reasoning_effort {
        // The gpt-5.6 family rejects any reasoning_effort other than "none"
        // when function tools are present on chat/completions (the responses
        // API is the intended route). Downgrade instead of letting the whole
        // request 400.
        let effort = if (model_name.starts_with("gpt-5.6")
            || crate::providers::utils::gpt_generation(&model_name)
                .is_some_and(|(major, _)| major >= 6))
            && !tools_spec.is_empty()
            && effort != "none"
        {
            tracing::warn!(
                model = %model_name,
                requested_effort = %effort,
                "downgrading reasoning_effort to 'none': chat/completions rejects it alongside function tools for this model family"
            );
            "none".to_string()
        } else {
            effort
        };
        payload["reasoning_effort"] = json!(effort);
    } else if let Some(effort) = explicit_reasoning_effort(model_config) {
        // Other OpenAI-compatible reasoning APIs (DeepSeek's `low`/`high`/
        // `max`, for one) take the same field. Sent only when the operator
        // set it, since a provider that does not know the field may reject
        // the request.
        payload["reasoning_effort"] = json!(effort);
    }

    if !tools_spec.is_empty() {
        payload["tools"] = json!(tools_spec);
    }

    if !is_reasoning_model {
        if let Some(temp) = model_config.temperature {
            payload["temperature"] = json!(temp);
        }
        // Forward explicit, allowlisted sampling controls (needed by local MoE
        // servers such as llama-server running Qwen4-35B-A3B, where min_p and
        // presence_penalty prevent repetition loops). Sent only when set in
        // `model_config.request_params` so default cloud requests stay byte-identical.
        if let Some(params) = &model_config.request_params {
            for key in [
                "top_p",
                "top_k",
                "min_p",
                "presence_penalty",
                "frequency_penalty",
            ] {
                if let Some(val) = params.get(key) {
                    payload[key] = val.clone();
                }
            }
        }
    }
    if let Some(kwargs) = model_config
        .request_params
        .as_ref()
        .and_then(|params| params.get("chat_template_kwargs"))
    {
        payload["chat_template_kwargs"] = kwargs.clone();
    }

    let key = if is_reasoning_model {
        "max_completion_tokens"
    } else {
        "max_tokens"
    };
    payload
        .as_object_mut()
        .unwrap()
        .insert(key.to_string(), json!(model_config.max_output_tokens()));

    if for_streaming {
        payload["stream"] = json!(true);
        payload["stream_options"] = json!({"include_usage": true});
    }

    Ok(payload)
}

#[cfg(test)]
mod tests {
    #[test]
    fn no_arg_tool_call_is_sent_as_empty_object_string_20261126() {
        let m = Message::assistant().with_tool_request(
            "t1",
            Ok(rmcp::model::CallToolRequestParams::new("card_due_list")),
        );
        let spec = format_messages(&[m], &ImageFormat::OpenAi);
        assert_eq!(spec[0]["tool_calls"][0]["function"]["arguments"], "{}");
    }

    use super::*;
    use crate::conversation::message::Message;
    use rmcp::model::CallToolResult;
    use rmcp::object;
    use serde_json::json;
    use test_case::test_case;
    use tokio::pin;
    use tokio_stream::{self, StreamExt};

    #[test]
    fn test_validate_tool_schemas() {
        // Test case 1: Empty parameters object
        // Input JSON with an incomplete parameters object
        let mut actual = vec![json!({
            "type": "function",
            "function": {
                "name": "test_func",
                "description": "test description",
                "parameters": {
                    "type": "object"
                }
            }
        })];

        // Run the function to validate and update schemas
        validate_tool_schemas(&mut actual);

        // Expected JSON after validation
        let expected = vec![json!({
            "type": "function",
            "function": {
                "name": "test_func",
                "description": "test description",
                "parameters": {
                    "type": "object",
                    "properties": {},
                    "required": []
                }
            }
        })];

        // Compare entire JSON structures instead of individual fields
        assert_eq!(actual, expected);

        // Test case 2: Missing type field
        let mut tools = vec![json!({
            "type": "function",
            "function": {
                "name": "test_func",
                "description": "test description",
                "parameters": {
                    "properties": {}
                }
            }
        })];

        validate_tool_schemas(&mut tools);

        let params = tools[0]["function"]["parameters"].as_object().unwrap();
        assert_eq!(params["type"], "object");

        // Test case 3: Complete valid schema should remain unchanged
        let original_schema = json!({
            "type": "function",
            "function": {
                "name": "test_func",
                "description": "test description",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "location": {
                            "type": "string",
                            "description": "City and country"
                        }
                    },
                    "required": ["location"]
                }
            }
        });

        let mut tools = vec![original_schema.clone()];
        validate_tool_schemas(&mut tools);
        assert_eq!(tools[0], original_schema);
    }

    const OPENAI_TOOL_USE_RESPONSE: &str = r#"{
        "choices": [{
            "role": "assistant",
            "message": {
                "tool_calls": [{
                    "id": "1",
                    "function": {
                        "name": "example_fn",
                        "arguments": "{\"param\": \"value\"}"
                    }
                }]
            }
        }],
        "usage": {
            "input_tokens": 10,
            "output_tokens": 25,
            "total_tokens": 35
        }
    }"#;

    #[test]
    fn test_format_messages() -> anyhow::Result<()> {
        let message = Message::user().with_text("Hello");
        let spec = format_messages(&[message], &ImageFormat::OpenAi);

        assert_eq!(spec.len(), 1);
        assert_eq!(spec[0]["role"], "user");
        assert_eq!(spec[0]["content"], "Hello");
        Ok(())
    }

    #[test]
    fn test_format_tools() -> anyhow::Result<()> {
        let tool = Tool::new(
            "test_tool",
            "A test tool",
            object!({
                "type": "object",
                "properties": {
                    "input": {
                        "type": "string",
                        "description": "Test parameter"
                    }
                },
                "required": ["input"]
            }),
        );

        let spec = format_tools(&[tool])?;

        assert_eq!(spec.len(), 1);
        assert_eq!(spec[0]["type"], "function");
        assert_eq!(spec[0]["function"]["name"], "test_tool");
        Ok(())
    }

    #[test]
    fn test_format_messages_complex() -> anyhow::Result<()> {
        let mut messages = vec![
            Message::assistant().with_text("Hello!"),
            Message::user().with_text("How are you?"),
            Message::assistant().with_tool_request(
                "tool1",
                Ok(CallToolRequestParams::new("example")
                    .with_arguments(object!({"param1": "value1"}))),
            ),
        ];

        // Get the ID from the tool request to use in the response
        let tool_id = if let MessageContent::ToolRequest(request) = &messages[2].content[0] {
            request.id.clone()
        } else {
            panic!("should be tool request");
        };

        messages.push(Message::user().with_tool_response(
            tool_id,
            Ok(CallToolResult::success(vec![Content::text("Result")])),
        ));

        let spec = format_messages(&messages, &ImageFormat::OpenAi);

        assert_eq!(spec.len(), 4);
        assert_eq!(spec[0]["role"], "assistant");
        assert_eq!(spec[0]["content"], "Hello!");
        assert_eq!(spec[1]["role"], "user");
        assert_eq!(spec[1]["content"], "How are you?");
        assert_eq!(spec[2]["role"], "assistant");
        assert!(spec[2]["tool_calls"].is_array());
        assert_eq!(spec[3]["role"], "tool");
        assert_eq!(spec[3]["content"], "Result");
        assert_eq!(spec[3]["tool_call_id"], spec[2]["tool_calls"][0]["id"]);

        Ok(())
    }

    #[test]
    fn test_format_messages_multiple_content() -> anyhow::Result<()> {
        let mut messages = vec![Message::assistant().with_tool_request(
            "tool1",
            Ok(CallToolRequestParams::new("example").with_arguments(object!({"param1": "value1"}))),
        )];

        // Get the ID from the tool request to use in the response
        let tool_id = if let MessageContent::ToolRequest(request) = &messages[0].content[0] {
            request.id.clone()
        } else {
            panic!("should be tool request");
        };

        messages.push(Message::user().with_tool_response(
            tool_id,
            Ok(CallToolResult::success(vec![Content::text("Result")])),
        ));

        let spec = format_messages(&messages, &ImageFormat::OpenAi);

        assert_eq!(spec.len(), 2);
        assert_eq!(spec[0]["role"], "assistant");
        assert!(spec[0]["tool_calls"].is_array());
        assert_eq!(spec[1]["role"], "tool");
        assert_eq!(spec[1]["content"], "Result");
        assert_eq!(spec[1]["tool_call_id"], spec[0]["tool_calls"][0]["id"]);

        Ok(())
    }

    #[test]
    fn test_format_tools_duplicate() -> anyhow::Result<()> {
        let tool1 = Tool::new(
            "test_tool",
            "Test tool",
            object!({
                "type": "object",
                "properties": {
                    "input": {
                        "type": "string",
                        "description": "Test parameter"
                    }
                },
                "required": ["input"]
            }),
        );

        let tool2 = Tool::new(
            "test_tool",
            "Test tool",
            object!({
                "type": "object",
                "properties": {
                    "input": {
                        "type": "string",
                        "description": "Test parameter"
                    }
                },
                "required": ["input"]
            }),
        );

        let result = format_tools(&[tool1, tool2]);
        assert!(result.is_err());
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("Duplicate tool name"));

        Ok(())
    }

    #[test]
    fn test_format_tools_empty() -> anyhow::Result<()> {
        let spec = format_tools(&[])?;
        assert!(spec.is_empty());
        Ok(())
    }

    #[test]
    fn test_format_messages_with_image_path() -> anyhow::Result<()> {
        // Create a temporary PNG file with valid PNG magic numbers
        let temp_dir = tempfile::tempdir()?;
        let png_path = temp_dir.path().join("test.png");
        let png_data = [
            0x89, 0x50, 0x4E, 0x47, // PNG magic number
            0x0D, 0x0A, 0x1A, 0x0A, // PNG header
            0x00, 0x00, 0x00, 0x0D, // Rest of fake PNG data
        ];
        std::fs::write(&png_path, png_data)?;
        let png_path_str = png_path.to_str().unwrap();

        // Create user message with image path - should load the image
        let user_message = Message::user().with_text(format!("Here is an image: {}", png_path_str));
        let spec = format_messages(&[user_message], &ImageFormat::OpenAi);

        assert_eq!(spec.len(), 1);
        assert_eq!(spec[0]["role"], "user");

        // Content should be an array with text and image
        let content = spec[0]["content"].as_array().unwrap();
        assert_eq!(content.len(), 2);
        assert_eq!(content[0]["type"], "text");
        assert!(content[0]["text"].as_str().unwrap().contains(png_path_str));
        assert_eq!(content[1]["type"], "image_url");
        assert!(content[1]["image_url"]["url"]
            .as_str()
            .unwrap()
            .starts_with("data:image/png;base64,"));

        // Create assistant message with same text - should NOT load the image
        let assistant_message =
            Message::assistant().with_text(format!("I saved the output to {}", png_path_str));
        let spec = format_messages(&[assistant_message], &ImageFormat::OpenAi);

        assert_eq!(spec.len(), 1);
        assert_eq!(spec[0]["role"], "assistant");

        // Content should be plain text, NOT an array with image
        let content = spec[0]["content"].as_str();
        assert!(
            content.is_some(),
            "Assistant message content should be a string, not an array with image"
        );
        assert!(content.unwrap().contains(png_path_str));

        Ok(())
    }

    #[test]
    fn test_format_messages_with_text_and_image_preserves_order() {
        // Text before image: order should be [text, image]
        let msg_text_first = Message::user()
            .with_text("Describe this image")
            .with_image("aW1hZ2VkYXRh", "image/png");

        let spec = format_messages(&[msg_text_first], &ImageFormat::OpenAi);
        assert_eq!(spec.len(), 1);
        assert_eq!(spec[0]["role"], "user");

        let content = spec[0]["content"]
            .as_array()
            .expect("content should be an array");
        assert_eq!(content.len(), 2, "expected text + image entries");
        assert_eq!(content[0]["type"], "text");
        assert_eq!(content[0]["text"], "Describe this image");
        assert_eq!(content[1]["type"], "image_url");

        // Image before text: order should be [image, text]
        let msg_image_first = Message::user()
            .with_image("aW1hZ2VkYXRh", "image/png")
            .with_text("What do you see?");

        let spec2 = format_messages(&[msg_image_first], &ImageFormat::OpenAi);
        let content2 = spec2[0]["content"]
            .as_array()
            .expect("content should be an array");
        assert_eq!(content2.len(), 2, "expected image + text entries");
        assert_eq!(content2[0]["type"], "image_url");
        assert_eq!(content2[1]["type"], "text");
        assert_eq!(content2[1]["text"], "What do you see?");
    }

    #[test]
    fn test_response_to_message_text() -> anyhow::Result<()> {
        let response = json!({
            "choices": [{
                "role": "assistant",
                "message": {
                    "content": "Hello from John Cena!"
                }
            }],
            "usage": {
                "input_tokens": 10,
                "output_tokens": 25,
                "total_tokens": 35
            }
        });

        let message = response_to_message(&response)?;
        assert_eq!(message.content.len(), 1);
        if let MessageContent::Text(text) = &message.content[0] {
            assert_eq!(text.text, "Hello from John Cena!");
        } else {
            panic!("Expected Text content");
        }
        assert!(matches!(message.role, Role::Assistant));

        Ok(())
    }

    #[test]
    fn test_response_to_message_valid_toolrequest() -> anyhow::Result<()> {
        let response: Value = serde_json::from_str(OPENAI_TOOL_USE_RESPONSE)?;
        let message = response_to_message(&response)?;

        assert_eq!(message.content.len(), 1);
        if let MessageContent::ToolRequest(request) = &message.content[0] {
            let tool_call = request.tool_call.as_ref().unwrap();
            assert_eq!(tool_call.name, "example_fn");
            assert_eq!(tool_call.arguments, Some(object!({"param": "value"})));
        } else {
            panic!("Expected ToolRequest content");
        }

        Ok(())
    }

    #[test]
    fn test_response_to_message_invalid_func_name() -> anyhow::Result<()> {
        let mut response: Value = serde_json::from_str(OPENAI_TOOL_USE_RESPONSE)?;
        response["choices"][0]["message"]["tool_calls"][0]["function"]["name"] =
            json!("invalid fn");

        let message = response_to_message(&response)?;

        if let MessageContent::ToolRequest(request) = &message.content[0] {
            match &request.tool_call {
                Err(ErrorData {
                    code: ErrorCode::INVALID_REQUEST,
                    message: msg,
                    data: None,
                }) => {
                    assert!(msg.starts_with("The provided function name"));
                }
                _ => panic!("Expected ToolNotFound error"),
            }
        } else {
            panic!("Expected ToolRequest content");
        }

        Ok(())
    }

    #[test]
    fn test_response_to_message_json_decode_error() -> anyhow::Result<()> {
        let mut response: Value = serde_json::from_str(OPENAI_TOOL_USE_RESPONSE)?;
        response["choices"][0]["message"]["tool_calls"][0]["function"]["arguments"] =
            json!("invalid json {");

        let message = response_to_message(&response)?;

        if let MessageContent::ToolRequest(request) = &message.content[0] {
            match &request.tool_call {
                Err(ErrorData {
                    code: ErrorCode::INVALID_PARAMS,
                    message: msg,
                    data: None,
                }) => {
                    assert!(msg.starts_with("Could not interpret tool use parameters"));
                }
                _ => panic!("Expected InvalidParameters error"),
            }
        } else {
            panic!("Expected ToolRequest content");
        }

        Ok(())
    }

    #[test]
    fn test_response_to_message_empty_argument() -> anyhow::Result<()> {
        let mut response: Value = serde_json::from_str(OPENAI_TOOL_USE_RESPONSE)?;
        response["choices"][0]["message"]["tool_calls"][0]["function"]["arguments"] =
            serde_json::Value::String("".to_string());

        let message = response_to_message(&response)?;

        if let MessageContent::ToolRequest(request) = &message.content[0] {
            let tool_call = request.tool_call.as_ref().unwrap();
            assert_eq!(tool_call.name, "example_fn");
            assert_eq!(tool_call.arguments, Some(object!({})));
        } else {
            panic!("Expected ToolRequest content");
        }

        Ok(())
    }

    #[test]
    fn test_response_to_message_api_error() -> anyhow::Result<()> {
        // Test that API responses with an "error" field return the error message
        let response = json!({
            "error": {
                "message": "You have exceeded your quota",
                "type": "insufficient_quota",
                "code": "quota_exceeded"
            }
        });

        let result = response_to_message(&response);
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(err.to_string().contains("API error:"));
        assert!(err.to_string().contains("You have exceeded your quota"));

        Ok(())
    }

    #[test]
    fn test_response_to_message_api_error_unknown() -> anyhow::Result<()> {
        // Test that API responses with an "error" field but no message return "Unknown error"
        let response = json!({
            "error": {
                "type": "some_error"
            }
        });

        let result = response_to_message(&response);
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(err.to_string().contains("API error:"));
        assert!(err.to_string().contains("Unknown error"));

        Ok(())
    }

    #[test]
    fn test_response_to_message_no_choices() -> anyhow::Result<()> {
        // Test that responses without "choices" return an error
        let response = json!({
            "id": "chatcmpl-123",
            "object": "chat.completion",
            "created": 1234567890
        });

        let result = response_to_message(&response);
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(err.to_string().contains("No message in API response"));

        Ok(())
    }

    #[test]
    fn test_format_messages_tool_request_with_none_arguments() -> anyhow::Result<()> {
        // Test that tool calls with None arguments are formatted as "{}" string
        let message = Message::assistant()
            .with_tool_request("tool1", Ok(CallToolRequestParams::new("test_tool")));

        let spec = format_messages(&[message], &ImageFormat::OpenAi);

        assert_eq!(spec.len(), 1);
        assert_eq!(spec[0]["role"], "assistant");
        assert!(spec[0]["tool_calls"].is_array());

        let tool_call = &spec[0]["tool_calls"][0];
        assert_eq!(tool_call["id"], "tool1");
        assert_eq!(tool_call["type"], "function");
        assert_eq!(tool_call["function"]["name"], "test_tool");
        // This should be the string "{}", not null
        assert_eq!(tool_call["function"]["arguments"], "{}");

        Ok(())
    }

    #[test]
    fn test_format_messages_tool_request_with_some_arguments() -> anyhow::Result<()> {
        // Test that tool calls with Some arguments are properly JSON-serialized
        let message = Message::assistant().with_tool_request(
            "tool1",
            Ok(CallToolRequestParams::new("test_tool")
                .with_arguments(object!({"param": "value", "number": 42}))),
        );

        let spec = format_messages(&[message], &ImageFormat::OpenAi);

        assert_eq!(spec.len(), 1);
        assert_eq!(spec[0]["role"], "assistant");
        assert!(spec[0]["tool_calls"].is_array());

        let tool_call = &spec[0]["tool_calls"][0];
        assert_eq!(tool_call["id"], "tool1");
        assert_eq!(tool_call["type"], "function");
        assert_eq!(tool_call["function"]["name"], "test_tool");
        // This should be a JSON string representation
        let args_str = tool_call["function"]["arguments"].as_str().unwrap();
        let parsed_args: Value = serde_json::from_str(args_str)?;
        assert_eq!(parsed_args["param"], "value");
        assert_eq!(parsed_args["number"], 42);

        Ok(())
    }

    #[test]
    fn test_format_messages_frontend_tool_request_with_none_arguments() -> anyhow::Result<()> {
        // Test that FrontendToolRequest with None arguments are formatted as "{}" string
        let message = Message::assistant().with_frontend_tool_request(
            "frontend_tool1",
            Ok(CallToolRequestParams::new("frontend_test_tool")),
        );

        let spec = format_messages(&[message], &ImageFormat::OpenAi);

        assert_eq!(spec.len(), 1);
        assert_eq!(spec[0]["role"], "assistant");
        assert!(spec[0]["tool_calls"].is_array());

        let tool_call = &spec[0]["tool_calls"][0];
        assert_eq!(tool_call["id"], "frontend_tool1");
        assert_eq!(tool_call["type"], "function");
        assert_eq!(tool_call["function"]["name"], "frontend_test_tool");
        // This should be the string "{}", not null
        assert_eq!(tool_call["function"]["arguments"], "{}");

        Ok(())
    }

    #[test]
    fn test_format_messages_frontend_tool_request_with_some_arguments() -> anyhow::Result<()> {
        // Test that FrontendToolRequest with Some arguments are properly JSON-serialized
        let message = Message::assistant().with_frontend_tool_request(
            "frontend_tool1",
            Ok(CallToolRequestParams::new("frontend_test_tool")
                .with_arguments(object!({"action": "click", "element": "button"}))),
        );

        let spec = format_messages(&[message], &ImageFormat::OpenAi);

        assert_eq!(spec.len(), 1);
        assert_eq!(spec[0]["role"], "assistant");
        assert!(spec[0]["tool_calls"].is_array());

        let tool_call = &spec[0]["tool_calls"][0];
        assert_eq!(tool_call["id"], "frontend_tool1");
        assert_eq!(tool_call["type"], "function");
        assert_eq!(tool_call["function"]["name"], "frontend_test_tool");
        // This should be a JSON string representation
        let args_str = tool_call["function"]["arguments"].as_str().unwrap();
        let parsed_args: Value = serde_json::from_str(args_str)?;
        assert_eq!(parsed_args["action"], "click");
        assert_eq!(parsed_args["element"], "button");

        Ok(())
    }

    #[test]
    fn test_format_messages_multiple_text_blocks() -> anyhow::Result<()> {
        let message = Message::user()
            .with_text("--- Resource: file:///test.md ---\n# Test\n\n---\n")
            .with_text(" What is in the file?");

        let spec = format_messages(&[message], &ImageFormat::OpenAi);

        assert_eq!(spec.len(), 1);
        assert_eq!(spec[0]["role"], "user");
        assert_eq!(
            spec[0]["content"],
            "--- Resource: file:///test.md ---\n# Test\n\n---\n\n What is in the file?"
        );
        Ok(())
    }

    #[test]
    fn test_create_request_gpt_4o() -> anyhow::Result<()> {
        // Test default medium reasoning effort for O3 model
        let model_config = ModelConfig {
            model_name: "gpt-4o".to_string(),
            context_limit: Some(4096),
            temperature: None,
            max_tokens: Some(1024),
            toolshim: false,
            toolshim_model: None,
            fast_model_config: None,
            request_params: None,
            reasoning: None,
        };
        let request = create_request(
            &model_config,
            "system",
            &[],
            &[],
            &ImageFormat::OpenAi,
            false,
        )?;
        let obj = request.as_object().unwrap();
        let expected = json!({
            "model": "gpt-4o",
            "messages": [
                {
                    "role": "system",
                    "content": "system"
                }
            ],
            "max_tokens": 1024
        });

        for (key, value) in expected.as_object().unwrap() {
            assert_eq!(obj.get(key).unwrap(), value);
        }

        Ok(())
    }

    #[test]
    fn test_create_request_o1_default() -> anyhow::Result<()> {
        // Test default medium reasoning effort for O1 model
        let model_config = ModelConfig {
            model_name: "o1".to_string(),
            context_limit: Some(4096),
            temperature: None,
            max_tokens: Some(1024),
            toolshim: false,
            toolshim_model: None,
            fast_model_config: None,
            request_params: None,
            reasoning: None,
        };
        let request = create_request(
            &model_config,
            "system",
            &[],
            &[],
            &ImageFormat::OpenAi,
            false,
        )?;
        let obj = request.as_object().unwrap();
        let expected = json!({
            "model": "o1",
            "messages": [
                {
                    "role": "developer",
                    "content": "system"
                }
            ],
            "reasoning_effort": "medium",
            "max_completion_tokens": 1024
        });

        for (key, value) in expected.as_object().unwrap() {
            assert_eq!(obj.get(key).unwrap(), value);
        }

        Ok(())
    }

    #[test]
    fn test_create_request_o3_custom_reasoning_effort() -> anyhow::Result<()> {
        // Test custom reasoning effort for O3 model
        let model_config = ModelConfig {
            model_name: "o3-mini-high".to_string(),
            context_limit: Some(4096),
            temperature: None,
            max_tokens: Some(1024),
            toolshim: false,
            toolshim_model: None,
            fast_model_config: None,
            request_params: None,
            reasoning: None,
        };
        let request = create_request(
            &model_config,
            "system",
            &[],
            &[],
            &ImageFormat::OpenAi,
            false,
        )?;
        let obj = request.as_object().unwrap();
        let expected = json!({
            "model": "o3-mini",
            "messages": [
                {
                    "role": "developer",
                    "content": "system"
                }
            ],
            "reasoning_effort": "high",
            "max_completion_tokens": 1024
        });

        for (key, value) in expected.as_object().unwrap() {
            assert_eq!(obj.get(key).unwrap(), value);
        }

        Ok(())
    }

    #[test]
    fn non_openai_reasoning_model_sends_effort_only_when_set() -> anyhow::Result<()> {
        let mut model_config = ModelConfig {
            model_name: "deepseek-reasoner".to_string(),
            context_limit: Some(4096),
            temperature: None,
            max_tokens: Some(1024),
            toolshim: false,
            toolshim_model: None,
            fast_model_config: None,
            request_params: None,
            reasoning: None,
        };
        let unset = create_request(
            &model_config,
            "system",
            &[],
            &[],
            &ImageFormat::OpenAi,
            false,
        )?;
        if std::env::var("PERMAGENT_REASONING_EFFORT").is_err() {
            assert!(unset.get("reasoning_effort").is_none());
        }
        model_config.request_params = Some(
            [("reasoning_effort".to_string(), json!("low"))]
                .into_iter()
                .collect(),
        );
        let set = create_request(
            &model_config,
            "system",
            &[],
            &[],
            &ImageFormat::OpenAi,
            false,
        )?;
        assert_eq!(set.get("reasoning_effort").unwrap(), "low");
        assert_eq!(set.get("model").unwrap(), "deepseek-reasoner");
        Ok(())
    }

    #[test]
    fn test_create_request_forwards_explicit_sampling_params_and_chat_template_kwargs(
    ) -> anyhow::Result<()> {
        let mut model_config = ModelConfig {
            model_name: "qwen4-35b-a3b".to_string(),
            context_limit: Some(131_072),
            temperature: Some(0.7),
            max_tokens: Some(2048),
            toolshim: false,
            toolshim_model: None,
            fast_model_config: None,
            request_params: None,
            reasoning: None,
        };
        let baseline = create_request(
            &model_config,
            "system",
            &[],
            &[],
            &ImageFormat::OpenAi,
            false,
        )?;
        assert!(baseline.get("min_p").is_none());
        assert!(baseline.get("presence_penalty").is_none());
        assert!(baseline.get("chat_template_kwargs").is_none());

        model_config.request_params = Some(
            [
                ("top_p".to_string(), json!(0.8)),
                ("top_k".to_string(), json!(20)),
                ("min_p".to_string(), json!(0.01)),
                ("presence_penalty".to_string(), json!(1.5)),
                (
                    "chat_template_kwargs".to_string(),
                    json!({"enable_thinking": false}),
                ),
                // Unknown keys are not blindly forwarded.
                ("unexpected_key".to_string(), json!(true)),
            ]
            .into_iter()
            .collect(),
        );
        let configured = create_request(
            &model_config,
            "system",
            &[],
            &[],
            &ImageFormat::OpenAi,
            false,
        )?;
        assert_eq!(configured["top_p"], json!(0.8));
        assert_eq!(configured["top_k"], json!(20));
        assert_eq!(configured["min_p"], json!(0.01));
        assert_eq!(configured["presence_penalty"], json!(1.5));
        assert_eq!(
            configured["chat_template_kwargs"],
            json!({"enable_thinking": false})
        );
        assert!(configured.get("unexpected_key").is_none());
        Ok(())
    }

    #[test]
    fn test_create_request_gpt_5_6_with_tools_downgrades_reasoning_effort() -> anyhow::Result<()> {
        // gpt-5.6 family + function tools on chat/completions: any effort other
        // than "none" is rejected by the API, so create_request must downgrade.
        let model_config = ModelConfig {
            model_name: "gpt-5.6-terra".to_string(),
            context_limit: Some(4096),
            temperature: None,
            max_tokens: Some(1024),
            toolshim: false,
            toolshim_model: None,
            fast_model_config: None,
            request_params: None,
            reasoning: None,
        };
        let tool = Tool::new(
            "test_tool",
            "A test tool",
            object!({
                "type": "object",
                "properties": {},
            }),
        );
        let request = create_request(
            &model_config,
            "system",
            &[],
            &[tool],
            &ImageFormat::OpenAi,
            false,
        )?;
        let obj = request.as_object().unwrap();
        assert_eq!(obj.get("model").unwrap(), "gpt-5.6-terra");
        assert_eq!(obj.get("reasoning_effort").unwrap(), "none");
        Ok(())
    }

    #[test]
    fn test_create_request_gpt_5_6_without_tools_keeps_reasoning_effort() -> anyhow::Result<()> {
        let model_config = ModelConfig {
            model_name: "gpt-5.6-terra".to_string(),
            context_limit: Some(4096),
            temperature: None,
            max_tokens: Some(1024),
            toolshim: false,
            toolshim_model: None,
            fast_model_config: None,
            request_params: None,
            reasoning: None,
        };
        let request = create_request(
            &model_config,
            "system",
            &[],
            &[],
            &ImageFormat::OpenAi,
            false,
        )?;
        let obj = request.as_object().unwrap();
        assert_eq!(obj.get("reasoning_effort").unwrap(), "medium");
        Ok(())
    }

    #[test]
    fn test_create_request_none_suffix_parses() -> anyhow::Result<()> {
        // An explicit "-none" suffix strips into base model + effort "none".
        let model_config = ModelConfig {
            model_name: "gpt-5.6-terra-none".to_string(),
            context_limit: Some(4096),
            temperature: None,
            max_tokens: Some(1024),
            toolshim: false,
            toolshim_model: None,
            fast_model_config: None,
            request_params: None,
            reasoning: None,
        };
        let request = create_request(
            &model_config,
            "system",
            &[],
            &[],
            &ImageFormat::OpenAi,
            false,
        )?;
        let obj = request.as_object().unwrap();
        assert_eq!(obj.get("model").unwrap(), "gpt-5.6-terra");
        assert_eq!(obj.get("reasoning_effort").unwrap(), "none");
        Ok(())
    }

    struct StreamingUsageTestResult {
        usage_count: usize,
        usage: Option<ProviderUsage>,
        tool_calls: Vec<String>,
        has_text_content: bool,
    }

    async fn run_streaming_test(response_lines: &str) -> anyhow::Result<StreamingUsageTestResult> {
        let lines: Vec<String> = response_lines.lines().map(|s| s.to_string()).collect();
        let response_stream = tokio_stream::iter(lines.into_iter().map(Ok));
        let messages = response_to_streaming_message(response_stream);
        pin!(messages);

        let mut result = StreamingUsageTestResult {
            usage_count: 0,
            usage: None,
            tool_calls: Vec::new(),
            has_text_content: false,
        };

        while let Some(Ok((message, usage))) = messages.next().await {
            if let Some(u) = usage {
                result.usage_count += 1;
                result.usage = Some(u);
            }
            if let Some(msg) = message {
                for content in &msg.content {
                    match content {
                        MessageContent::ToolRequest(req) => {
                            if let Ok(tool_call) = &req.tool_call {
                                result.tool_calls.push(tool_call.name.to_string());
                            }
                        }
                        MessageContent::Text(text) if !text.text.is_empty() => {
                            result.has_text_content = true;
                        }
                        _ => {}
                    }
                }
            }
        }

        Ok(result)
    }

    fn assert_usage_yielded_once(
        result: &StreamingUsageTestResult,
        expected_input: i32,
        expected_output: i32,
        expected_total: i32,
    ) {
        assert_eq!(
            result.usage_count, 1,
            "Usage should be yielded exactly once, but was yielded {} times",
            result.usage_count
        );

        let usage = result.usage.as_ref().expect("Expected usage to be present");
        assert_eq!(usage.usage.input_tokens, Some(expected_input));
        assert_eq!(usage.usage.output_tokens, Some(expected_output));
        assert_eq!(usage.usage.total_tokens, Some(expected_total));
    }

    #[test]
    fn test_get_usage_preserves_provider_totals_with_cache_fields() {
        let usage = get_usage(&json!({
            "prompt_tokens": 120,
            "completion_tokens": 30,
            "total_tokens": 150,
            "cache_read_input_tokens": 80,
            "cache_creation_input_tokens": 20
        }));

        assert_eq!(usage.input_tokens, Some(120));
        assert_eq!(usage.output_tokens, Some(30));
        assert_eq!(usage.total_tokens, Some(150));
        assert_eq!(usage.cache_read_input_tokens, Some(80));
        assert_eq!(usage.cache_write_input_tokens, Some(20));
    }

    #[test]
    fn test_get_usage_reads_nested_usage_object() {
        let usage = get_usage(&json!({
            "id": "chatcmpl_test",
            "usage": {
                "prompt_tokens": 84,
                "completion_tokens": 21,
                "total_tokens": 105,
                "cache_read_input_tokens": 60,
                "cache_creation_input_tokens": 10
            }
        }));

        assert_eq!(usage.input_tokens, Some(84));
        assert_eq!(usage.output_tokens, Some(21));
        assert_eq!(usage.total_tokens, Some(105));
        assert_eq!(usage.cache_read_input_tokens, Some(60));
        assert_eq!(usage.cache_write_input_tokens, Some(10));
    }

    #[tokio::test]
    async fn test_streamed_multi_tool_response_to_messages() -> anyhow::Result<()> {
        let response_lines = r#"
data: {"model":"us.anthropic.claude-sonnet-4-20250514-v1:0","choices":[{"delta":{"role":"assistant","content":"I'll run both"},"index":0,"finish_reason":null}],"usage":{"prompt_tokens":4982,"completion_tokens":null,"total_tokens":null},"object":"chat.completion.chunk","id":"msg_bdrk_014pifLTHsNZz6Lmtw1ywgDJ","created":1753288340}
data: {"model":"us.anthropic.claude-sonnet-4-20250514-v1:0","choices":[{"delta":{"role":"assistant","content":" `ls` commands in a"},"index":0,"finish_reason":null}],"usage":{"prompt_tokens":4982,"completion_tokens":null,"total_tokens":null},"object":"chat.completion.chunk","id":"msg_bdrk_014pifLTHsNZz6Lmtw1ywgDJ","created":1753288340}
data: {"model":"us.anthropic.claude-sonnet-4-20250514-v1:0","choices":[{"delta":{"role":"assistant","content":" single turn for you -"},"index":0,"finish_reason":null}],"usage":{"prompt_tokens":4982,"completion_tokens":null,"total_tokens":null},"object":"chat.completion.chunk","id":"msg_bdrk_014pifLTHsNZz6Lmtw1ywgDJ","created":1753288340}
data: {"model":"us.anthropic.claude-sonnet-4-20250514-v1:0","choices":[{"delta":{"role":"assistant","content":" one on the current directory an"},"index":0,"finish_reason":null}],"usage":{"prompt_tokens":4982,"completion_tokens":null,"total_tokens":null},"object":"chat.completion.chunk","id":"msg_bdrk_014pifLTHsNZz6Lmtw1ywgDJ","created":1753288340}
data: {"model":"us.anthropic.claude-sonnet-4-20250514-v1:0","choices":[{"delta":{"role":"assistant","content":"d one on the `working_dir`."},"index":0,"finish_reason":null}],"usage":{"prompt_tokens":4982,"completion_tokens":null,"total_tokens":null},"object":"chat.completion.chunk","id":"msg_bdrk_014pifLTHsNZz6Lmtw1ywgDJ","created":1753288340}
data: {"model":"us.anthropic.claude-sonnet-4-20250514-v1:0","choices":[{"delta":{"role":"assistant","content":null,"tool_calls":[{"index":1,"id":"toolu_bdrk_01RMTd7R9DzQjEEWgDwzcBsU","type":"function","function":{"name":"developer__shell","arguments":""}}]},"index":0,"finish_reason":null}],"usage":{"prompt_tokens":4982,"completion_tokens":null,"total_tokens":null},"object":"chat.completion.chunk","id":"msg_bdrk_014pifLTHsNZz6Lmtw1ywgDJ","created":1753288341}
data: {"model":"us.anthropic.claude-sonnet-4-20250514-v1:0","choices":[{"delta":{"role":"assistant","content":null,"tool_calls":[{"index":1,"function":{"arguments":""}}]},"index":0,"finish_reason":null}],"usage":{"prompt_tokens":4982,"completion_tokens":null,"total_tokens":null},"object":"chat.completion.chunk","id":"msg_bdrk_014pifLTHsNZz6Lmtw1ywgDJ","created":1753288341}
data: {"model":"us.anthropic.claude-sonnet-4-20250514-v1:0","choices":[{"delta":{"role":"assistant","content":null,"tool_calls":[{"index":1,"function":{"arguments":"{\""}}]},"index":0,"finish_reason":null}],"usage":{"prompt_tokens":4982,"completion_tokens":null,"total_tokens":null},"object":"chat.completion.chunk","id":"msg_bdrk_014pifLTHsNZz6Lmtw1ywgDJ","created":1753288341}
data: {"model":"us.anthropic.claude-sonnet-4-20250514-v1:0","choices":[{"delta":{"role":"assistant","content":null,"tool_calls":[{"index":1,"function":{"arguments":"command\": \"l"}}]},"index":0,"finish_reason":null}],"usage":{"prompt_tokens":4982,"completion_tokens":null,"total_tokens":null},"object":"chat.completion.chunk","id":"msg_bdrk_014pifLTHsNZz6Lmtw1ywgDJ","created":1753288341}
data: {"model":"us.anthropic.claude-sonnet-4-20250514-v1:0","choices":[{"delta":{"role":"assistant","content":null,"tool_calls":[{"index":1,"function":{"arguments":"s\"}"}}]},"index":0,"finish_reason":null}],"usage":{"prompt_tokens":4982,"completion_tokens":null,"total_tokens":null},"object":"chat.completion.chunk","id":"msg_bdrk_014pifLTHsNZz6Lmtw1ywgDJ","created":1753288341}
data: {"model":"us.anthropic.claude-sonnet-4-20250514-v1:0","choices":[{"delta":{"role":"assistant","content":null,"tool_calls":[{"index":2,"id":"toolu_bdrk_016bgVTGZdpjP8ehjMWp9cWW","type":"function","function":{"name":"developer__shell","arguments":""}}]},"index":0,"finish_reason":null}],"usage":{"prompt_tokens":4982,"completion_tokens":null,"total_tokens":null},"object":"chat.completion.chunk","id":"msg_bdrk_014pifLTHsNZz6Lmtw1ywgDJ","created":1753288341}
data: {"model":"us.anthropic.claude-sonnet-4-20250514-v1:0","choices":[{"delta":{"role":"assistant","content":null,"tool_calls":[{"index":2,"function":{"arguments":""}}]},"index":0,"finish_reason":null}],"usage":{"prompt_tokens":4982,"completion_tokens":null,"total_tokens":null},"object":"chat.completion.chunk","id":"msg_bdrk_014pifLTHsNZz6Lmtw1ywgDJ","created":1753288341}
data: {"model":"us.anthropic.claude-sonnet-4-20250514-v1:0","choices":[{"delta":{"role":"assistant","content":null,"tool_calls":[{"index":2,"function":{"arguments":"{\""}}]},"index":0,"finish_reason":null}],"usage":{"prompt_tokens":4982,"completion_tokens":null,"total_tokens":null},"object":"chat.completion.chunk","id":"msg_bdrk_014pifLTHsNZz6Lmtw1ywgDJ","created":1753288342}
data: {"model":"us.anthropic.claude-sonnet-4-20250514-v1:0","choices":[{"delta":{"role":"assistant","content":null,"tool_calls":[{"index":2,"function":{"arguments":"command\""}}]},"index":0,"finish_reason":null}],"usage":{"prompt_tokens":4982,"completion_tokens":null,"total_tokens":null},"object":"chat.completion.chunk","id":"msg_bdrk_014pifLTHsNZz6Lmtw1ywgDJ","created":1753288342}
data: {"model":"us.anthropic.claude-sonnet-4-20250514-v1:0","choices":[{"delta":{"role":"assistant","content":null,"tool_calls":[{"index":2,"function":{"arguments":": \"ls wor"}}]},"index":0,"finish_reason":null}],"usage":{"prompt_tokens":4982,"completion_tokens":null,"total_tokens":null},"object":"chat.completion.chunk","id":"msg_bdrk_014pifLTHsNZz6Lmtw1ywgDJ","created":1753288342}
data: {"model":"us.anthropic.claude-sonnet-4-20250514-v1:0","choices":[{"delta":{"role":"assistant","content":null,"tool_calls":[{"index":2,"function":{"arguments":"king_dir"}}]},"index":0,"finish_reason":null}],"usage":{"prompt_tokens":4982,"completion_tokens":null,"total_tokens":null},"object":"chat.completion.chunk","id":"msg_bdrk_014pifLTHsNZz6Lmtw1ywgDJ","created":1753288342}
data: {"model":"us.anthropic.claude-sonnet-4-20250514-v1:0","choices":[{"delta":{"role":"assistant","content":null,"tool_calls":[{"index":2,"function":{"arguments":"\"}"}}]},"index":0,"finish_reason":null}],"usage":{"prompt_tokens":4982,"completion_tokens":null,"total_tokens":null},"object":"chat.completion.chunk","id":"msg_bdrk_014pifLTHsNZz6Lmtw1ywgDJ","created":1753288342}
data: {"model":"us.anthropic.claude-sonnet-4-20250514-v1:0","choices":[{"delta":{"role":"assistant","content":""},"index":0,"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":4982,"completion_tokens":122,"total_tokens":5104},"object":"chat.completion.chunk","id":"msg_bdrk_014pifLTHsNZz6Lmtw1ywgDJ","created":1753288342}
data: [DONE]
"#;

        let result = run_streaming_test(response_lines).await?;
        assert_eq!(
            result.tool_calls.len(),
            2,
            "Expected 2 tool calls, got {}",
            result.tool_calls.len()
        );
        assert!(result
            .tool_calls
            .iter()
            .all(|name| name == "developer__shell"));

        assert_usage_yielded_once(&result, 4982, 122, 5104);

        Ok(())
    }

    #[tokio::test]
    async fn test_openrouter_streaming_usage_yielded_once() -> anyhow::Result<()> {
        let response_lines = r#"
data: {"id":"gen-1768896871-9HgAQqS1Z72C6gApaidi","provider":"OpenInference","model":"openai/gpt-oss-120b:free","object":"chat.completion.chunk","created":1768896871,"choices":[{"index":0,"delta":{"role":"assistant","content":"","reasoning":null,"reasoning_details":[]},"finish_reason":null,"native_finish_reason":null,"logprobs":null}]}
data: {"id":"gen-1768896871-9HgAQqS1Z72C6gApaidi","provider":"OpenInference","model":"openai/gpt-oss-120b:free","object":"chat.completion.chunk","created":1768896871,"choices":[{"index":0,"delta":{"role":"assistant","content":"There","reasoning":"","reasoning_details":[]},"finish_reason":null,"native_finish_reason":null,"logprobs":null}]}
data: {"id":"gen-1768896871-9HgAQqS1Z72C6gApaidi","provider":"OpenInference","model":"openai/gpt-oss-120b:free","object":"chat.completion.chunk","created":1768896871,"choices":[{"index":0,"delta":{"role":"assistant","content":" are","reasoning":null,"reasoning_details":[]},"finish_reason":null,"native_finish_reason":null,"logprobs":null}]}
data: {"id":"gen-1768896871-9HgAQqS1Z72C6gApaidi","provider":"OpenInference","model":"openai/gpt-oss-120b:free","object":"chat.completion.chunk","created":1768896871,"choices":[{"index":0,"delta":{"role":"assistant","content":" **47**","reasoning":null,"reasoning_details":[]},"finish_reason":null,"native_finish_reason":null,"logprobs":null}]}
data: {"id":"gen-1768896871-9HgAQqS1Z72C6gApaidi","provider":"OpenInference","model":"openai/gpt-oss-120b:free","object":"chat.completion.chunk","created":1768896871,"choices":[{"index":0,"delta":{"role":"assistant","content":" files.","reasoning":null,"reasoning_details":[]},"finish_reason":null,"native_finish_reason":null,"logprobs":null}]}
data: {"id":"gen-1768896871-9HgAQqS1Z72C6gApaidi","provider":"OpenInference","model":"openai/gpt-oss-120b:free","object":"chat.completion.chunk","created":1768896871,"choices":[{"index":0,"delta":{"role":"assistant","content":"","reasoning":null,"reasoning_details":[]},"finish_reason":"stop","native_finish_reason":"stop","logprobs":null}]}
data: {"id":"gen-1768896871-9HgAQqS1Z72C6gApaidi","provider":"OpenInference","model":"openai/gpt-oss-120b:free","object":"chat.completion.chunk","created":1768896871,"choices":[{"index":0,"delta":{"role":"assistant","content":""},"finish_reason":null,"native_finish_reason":null,"logprobs":null}],"usage":{"prompt_tokens":7007,"completion_tokens":49,"total_tokens":7056}}
data: [DONE]
"#;

        let result = run_streaming_test(response_lines).await?;

        assert!(result.has_text_content, "Expected text content in response");
        assert_usage_yielded_once(&result, 7007, 49, 7056);

        Ok(())
    }

    #[tokio::test]
    async fn streamed_usage_inherits_only_a_consistent_model_observed_in_same_response(
    ) -> anyhow::Result<()> {
        let response_lines = r#"
data: {"id":"chatcmpl-1","object":"chat.completion.chunk","created":1,"model":"served-model-v2","choices":[{"index":0,"delta":{"role":"assistant","content":"ok"},"finish_reason":null}]}
data: {"id":"chatcmpl-1","object":"chat.completion.chunk","created":1,"choices":[],"usage":{"prompt_tokens":10,"completion_tokens":2,"total_tokens":12}}
data: [DONE]
"#;
        let result = run_streaming_test(response_lines).await?;
        assert_usage_yielded_once(&result, 10, 2, 12);
        assert_eq!(
            result
                .usage
                .as_ref()
                .unwrap()
                .served_model_observed
                .as_deref(),
            Some("served-model-v2")
        );

        let conflicting_lines = r#"
data: {"id":"chatcmpl-2","object":"chat.completion.chunk","created":1,"model":"served-model-v1","choices":[{"index":0,"delta":{"role":"assistant","content":"ok"},"finish_reason":null}]}
data: {"id":"chatcmpl-2","object":"chat.completion.chunk","created":1,"model":"served-model-v1","choices":[],"usage":{"prompt_tokens":10,"completion_tokens":2,"total_tokens":12}}
data: {"id":"chatcmpl-2","object":"chat.completion.chunk","created":1,"model":"served-model-v2","choices":[{"index":0,"delta":{"content":"later"},"finish_reason":null}]}
data: [DONE]
"#;
        let conflicting = run_streaming_test(conflicting_lines).await?;
        assert_usage_yielded_once(&conflicting, 10, 2, 12);
        assert_eq!(
            conflicting.usage.as_ref().unwrap().served_model_observed,
            None,
            "conflicting model identities must remain unattributed"
        );
        Ok(())
    }

    #[tokio::test]
    async fn chat_output_limit_survives_a_separate_usage_frame() -> anyhow::Result<()> {
        for (stop, expected) in [
            ("length", Some("length")),
            ("stop", None),
            ("tool_calls", None),
        ] {
            let events = [
                json!({"model":"test-model", "choices":[{"index":0,"delta":{"role":"assistant","content":"VERDICT: APPROVE"},"finish_reason":null}]}),
                json!({"model":"test-model", "choices":[{"index":0,"delta":{},"finish_reason":stop}]}),
                json!({"model":"test-model", "choices":[], "usage":{"prompt_tokens":10,"completion_tokens":8192,"total_tokens":8202}}),
            ];
            let lines = events
                .iter()
                .map(|event| format!("data: {event}"))
                .collect::<Vec<_>>()
                .join("\n")
                + "\ndata: [DONE]\n";
            let result = run_streaming_test(&lines).await?;
            let usage = result.usage.unwrap();
            assert_eq!(usage.incomplete_reason.as_deref(), expected);
            assert_eq!(usage.usage.output_tokens, Some(8192));
        }
        let result = run_streaming_test(
            "data: {\"model\":\"test-model\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"APPROVE\"},\"finish_reason\":\"length\"}]}\n\
             data: [DONE]\n",
        )
        .await?;
        let usage = result.usage.unwrap();
        assert_eq!(usage.incomplete_reason.as_deref(), Some("length"));
        assert_eq!(usage.usage.output_tokens, None);
        Ok(())
    }

    #[tokio::test]
    async fn chat_output_limit_inside_tool_accumulation_is_preserved() -> anyhow::Result<()> {
        let events = [
            json!({"model":"test-model", "choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call-1","type":"function","function":{"name":"check","arguments":"{"}}]},"finish_reason":null}]}),
            json!({"model":"test-model", "choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"}"}}]},"finish_reason":"length"}]}),
            json!({"model":"test-model", "choices":[], "usage":{"prompt_tokens":10,"completion_tokens":8192,"total_tokens":8202}}),
        ];
        let lines = events
            .iter()
            .map(|event| format!("data: {event}"))
            .collect::<Vec<_>>()
            .join("\n")
            + "\ndata: [DONE]\n";
        let result = run_streaming_test(&lines).await?;
        assert_eq!(
            result.usage.unwrap().incomplete_reason.as_deref(),
            Some("length")
        );
        assert_eq!(result.tool_calls, vec!["check"]);
        Ok(())
    }

    #[tokio::test]
    async fn streamed_usage_is_preserved_before_later_parse_error() {
        let lines = vec![
            r#"data: {"id":"chatcmpl-partial","object":"chat.completion.chunk","created":1,"model":"served-model","choices":[{"index":0,"delta":{"role":"assistant","content":"ok"},"finish_reason":null}]}"#.to_string(),
            r#"data: {"id":"chatcmpl-partial","object":"chat.completion.chunk","created":1,"model":"served-model","choices":[],"usage":{"prompt_tokens":10,"completion_tokens":2,"total_tokens":12}}"#.to_string(),
            "data: {not-json".to_string(),
        ];
        let stream = tokio_stream::iter(lines.into_iter().map(Ok));
        let mut messages = std::pin::pin!(response_to_streaming_message(stream));
        let mut usage = None;
        let mut saw_error = false;
        while let Some(item) = messages.next().await {
            match item {
                Ok((_, Some(observed))) => usage = Some(observed),
                Ok(_) => {}
                Err(_) => {
                    saw_error = true;
                    break;
                }
            }
        }
        let usage = usage.expect("authoritative usage is yielded before later parse failure");
        assert_eq!(usage.usage.input_tokens, Some(10));
        assert_eq!(usage.served_model_observed.as_deref(), Some("served-model"));
        assert!(saw_error);
    }

    #[tokio::test]
    async fn test_openai_gpt5_streaming_usage_yielded_once() -> anyhow::Result<()> {
        let response_lines = r#"
data: {"id":"chatcmpl-Bk9Ye6Y0t9E7bC3DOMxCpW8eJkTKU","object":"chat.completion.chunk","created":1737368310,"model":"gpt-5.2-1106-preview","service_tier":"default","system_fingerprint":"fp_5f325d54e6","choices":[{"index":0,"delta":{"role":"assistant","content":null,"tool_calls":[{"index":0,"id":"call_x4CIvBVfQhYMhyO0T1VEddua","type":"function","function":{"name":"developer__shell","arguments":""}}],"refusal":null},"logprobs":null,"finish_reason":null}],"usage":null}
data: {"id":"chatcmpl-Bk9Ye6Y0t9E7bC3DOMxCpW8eJkTKU","object":"chat.completion.chunk","created":1737368310,"model":"gpt-5.2-1106-preview","service_tier":"default","system_fingerprint":"fp_5f325d54e6","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"command\":\"ls ~/Desktop | wc -l\"}"}}]},"logprobs":null,"finish_reason":null}],"usage":null}
data: {"id":"chatcmpl-Bk9Ye6Y0t9E7bC3DOMxCpW8eJkTKU","object":"chat.completion.chunk","created":1737368310,"model":"gpt-5.2-1106-preview","service_tier":"default","system_fingerprint":"fp_5f325d54e6","choices":[{"index":0,"delta":{},"logprobs":null,"finish_reason":"tool_calls"}],"usage":null}
data: {"id":"chatcmpl-Bk9Ye6Y0t9E7bC3DOMxCpW8eJkTKU","object":"chat.completion.chunk","created":1737368310,"model":"gpt-5.2-1106-preview","service_tier":"default","system_fingerprint":"fp_5f325d54e6","choices":[],"usage":{"prompt_tokens":8320,"completion_tokens":172,"total_tokens":8492}}
data: [DONE]
"#;

        let result = run_streaming_test(response_lines).await?;

        assert_eq!(result.tool_calls.len(), 1, "Expected 1 tool call");
        assert_eq!(result.tool_calls[0], "developer__shell");
        assert_usage_yielded_once(&result, 8320, 172, 8492);

        Ok(())
    }

    #[tokio::test]
    async fn test_tetrate_claude_streaming_usage_yielded_once() -> anyhow::Result<()> {
        let response_lines = r#"
data: {"id":"msg_01BbvMfNhbdm2hmmTbWjaeYt","choices":[{"index":0,"delta":{"role":"assistant"}}],"created":1768898776,"model":"claude-sonnet-4-5-20250929","object":"chat.completion.chunk"}
data: {"id":"msg_01BbvMfNhbdm2hmmTbWjaeYt","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"toolu_011Yj5pGczhs1597iLXp5XJK","type":"function","function":{"name":"developer__shell","arguments":""}}]}}],"created":1768898776,"model":"claude-sonnet-4-5-20250929","object":"chat.completion.chunk"}
data: {"id":"msg_01BbvMfNhbdm2hmmTbWjaeYt","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"type":"function","function":{"arguments":"{\"command\": \"find ~/Desktop -type f | wc -l\"}"}}]}}],"created":1768898776,"model":"claude-sonnet-4-5-20250929","object":"chat.completion.chunk"}
data: {"id":"msg_01BbvMfNhbdm2hmmTbWjaeYt","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}],"created":1768898776,"model":"claude-sonnet-4-5-20250929","object":"chat.completion.chunk","usage":{"completion_tokens":79,"prompt_tokens":12376,"total_tokens":12455}}
data: [DONE]
"#;

        let result = run_streaming_test(response_lines).await?;

        assert_eq!(result.tool_calls.len(), 1, "Expected 1 tool call");
        assert_eq!(result.tool_calls[0], "developer__shell");
        assert_usage_yielded_once(&result, 12376, 79, 12455);

        Ok(())
    }

    #[test]
    fn test_response_to_message_with_nested_extra_content() -> anyhow::Result<()> {
        let response = json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "tool_calls": [{
                        "id": "call_456",
                        "type": "function",
                        "function": {
                            "name": "test_tool",
                            "arguments": "{}"
                        },
                        "extra_content": {
                            "google": {
                                "thought_signature": "nested_sig_xyz789"
                            }
                        }
                    }]
                }
            }]
        });

        let message = response_to_message(&response)?;
        assert_eq!(message.content.len(), 1);

        if let MessageContent::ToolRequest(request) = &message.content[0] {
            assert!(request.tool_call.is_ok());
            assert!(request.metadata.is_some());
            let metadata = request.metadata.as_ref().unwrap();
            let extra_content = metadata.get("extra_content").unwrap();
            assert_eq!(
                extra_content["google"]["thought_signature"],
                "nested_sig_xyz789"
            );
        } else {
            panic!("Expected ToolRequest content");
        }

        Ok(())
    }

    #[test]
    fn test_response_to_message_with_multiple_extra_fields() -> anyhow::Result<()> {
        let response = json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "tool_calls": [{
                        "id": "call_789",
                        "type": "function",
                        "function": {
                            "name": "test_tool",
                            "arguments": "{}"
                        },
                        "thoughtSignature": "sig_top_level",
                        "extra_content": {
                            "google": {
                                "thought_signature": "sig_nested"
                            }
                        },
                        "custom_field": "custom_value"
                    }]
                }
            }]
        });

        let message = response_to_message(&response)?;

        if let MessageContent::ToolRequest(request) = &message.content[0] {
            let metadata = request.metadata.as_ref().unwrap();
            assert_eq!(metadata.get("thoughtSignature").unwrap(), "sig_top_level");
            assert_eq!(
                metadata.get("extra_content").unwrap()["google"]["thought_signature"],
                "sig_nested"
            );
            assert_eq!(metadata.get("custom_field").unwrap(), "custom_value");
        } else {
            panic!("Expected ToolRequest content");
        }

        Ok(())
    }

    #[tokio::test]
    async fn test_streaming_response_with_nested_extra_content() -> anyhow::Result<()> {
        let response_lines = r#"data: {"model":"test-model","choices":[{"delta":{"role":"assistant","tool_calls":[{"extra_content":{"google":{"thought_signature":"nested_stream_sig"}},"id":"call_nested","function":{"name":"test_tool","arguments":"{}"},"type":"function","index":0}]},"index":0,"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":100,"completion_tokens":10,"total_tokens":110},"object":"chat.completion.chunk","id":"test-id","created":1234567890}
data: [DONE]"#;

        let response_stream =
            tokio_stream::iter(response_lines.lines().map(|line| Ok(line.to_string())));
        let messages = response_to_streaming_message(response_stream);
        pin!(messages);

        while let Some(Ok((message, _usage))) = messages.next().await {
            if let Some(msg) = message {
                if let MessageContent::ToolRequest(request) = &msg.content[0] {
                    assert!(request.tool_call.is_ok());
                    assert!(request.metadata.is_some());
                    let metadata = request.metadata.as_ref().unwrap();
                    let extra_content = metadata.get("extra_content").unwrap();
                    assert_eq!(
                        extra_content["google"]["thought_signature"],
                        "nested_stream_sig"
                    );
                    return Ok(());
                }
            }
        }

        panic!("Expected tool call message with nested extra_content metadata");
    }

    #[test]
    fn test_response_to_message_with_reasoning_content() -> anyhow::Result<()> {
        // Test capturing reasoning_content from DeepSeek reasoning models
        let response = json!({
            "choices": [{
                "role": "assistant",
                "message": {
                    "reasoning_content": "Let me think about this step by step...",
                    "content": "The answer is 9.11 is greater than 9.8"
                }
            }],
            "usage": {
                "input_tokens": 10,
                "output_tokens": 25,
                "total_tokens": 35
            }
        });

        let message = response_to_message(&response)?;
        assert_eq!(message.content.len(), 2);

        // First should be thinking content (reasoning is mapped to thinking)
        if let MessageContent::Thinking(thinking) = &message.content[0] {
            assert_eq!(thinking.thinking, "Let me think about this step by step...");
        } else {
            panic!("Expected Thinking content, got {:?}", message.content[0]);
        }

        // Second should be text content
        if let MessageContent::Text(text) = &message.content[1] {
            assert_eq!(text.text, "The answer is 9.11 is greater than 9.8");
        } else {
            panic!("Expected Text content");
        }

        Ok(())
    }

    fn thinking_tool_call(id: &str, thought: &str) -> Message {
        Message::assistant()
            .with_thinking(thought, "")
            .with_tool_request(id, Ok(CallToolRequestParams::new("read")))
    }

    fn tool_answer(id: &str) -> Message {
        Message::user().with_tool_response(
            id,
            Ok(CallToolResult::success(vec![Content::text(
                "file contents",
            )])),
        )
    }

    /// Two finished turns then a third in flight.
    fn two_turns_then_one_in_flight() -> Vec<Message> {
        vec![
            Message::user().with_text("first question"),
            thinking_tool_call("call-1", "OLD REASONING"),
            tool_answer("call-1"),
            Message::user().with_text("second question"),
            thinking_tool_call("call-2", "LIVE REASONING"),
            tool_answer("call-2"),
        ]
    }

    /// Z.AI (and OpenAI) report cache hits as a subset of `prompt_tokens`.
    /// Before this they were invisible, so nobody could tell whether the prompt
    /// cache was working at all.
    #[test]
    fn usage_reads_openai_style_cached_prompt_tokens() {
        let usage = get_usage(&json!({
            "usage": {
                "prompt_tokens": 63_485,
                "completion_tokens": 512,
                "total_tokens": 63_997,
                "prompt_tokens_details": { "cached_tokens": 60_000 }
            }
        }));
        assert_eq!(usage.input_tokens, Some(63_485));
        assert_eq!(usage.cache_read_input_tokens, Some(60_000));
        // input still carries the full prompt surface: the cached count is a
        // breakdown of it, not an addition to it.
        assert_eq!(usage.total_tokens, Some(63_997));
    }

    /// The flat Anthropic-style field still wins where a gateway sends both.
    #[test]
    fn usage_prefers_the_flat_cache_read_field() {
        let usage = get_usage(&json!({
            "usage": {
                "prompt_tokens": 100,
                "completion_tokens": 1,
                "cache_read_input_tokens": 40,
                "prompt_tokens_details": { "cached_tokens": 90 }
            }
        }));
        assert_eq!(usage.cache_read_input_tokens, Some(40));
    }

    /// No cache block at all stays `None`, not `Some(0)` — "not reported" and
    /// "reported as zero" are different facts.
    #[test]
    fn usage_without_a_cache_block_reports_none() {
        let usage = get_usage(&json!({
            "usage": { "prompt_tokens": 10, "completion_tokens": 2 }
        }));
        assert_eq!(usage.cache_read_input_tokens, None);
    }

    /// The bug this whole policy exists for.
    ///
    /// A live GLM-5.3 coding session was measured sending 581,819 characters of
    /// `reasoning_content` from turns that had already finished, inside a 1 MB
    /// request — over half the payload, resent every turn, and the direct cause
    /// of the Z.AI 429s. Z.AI discards it server-side by default, so it bought
    /// nothing at all.
    #[test]
    fn prior_turn_reasoning_is_absent_from_the_payload() -> anyhow::Result<()> {
        let spec = format_messages_with_echo(
            &two_turns_then_one_in_flight(),
            &ImageFormat::OpenAi,
            ReasoningEcho::CurrentTurnOnly,
        );
        let payload = serde_json::to_string(&spec)?;

        assert!(
            !payload.contains("OLD REASONING"),
            "reasoning from a finished turn must not be resent: {payload}"
        );
        assert!(
            payload.contains("LIVE REASONING"),
            "reasoning from the in-flight turn must survive: {payload}"
        );

        // The stale message loses the field entirely rather than keeping an
        // empty one — an empty `reasoning_content` is itself rejected by some
        // providers, which is why the writer at format time skips empties too.
        let stale = spec
            .iter()
            .find(|m| {
                m.get("tool_calls")
                    .and_then(|tc| tc.as_array())
                    .is_some_and(|a| a.first().and_then(|c| c.get("id")) == Some(&json!("call-1")))
            })
            .expect("the first turn's tool call is still in the payload");
        assert!(stale.get("reasoning_content").is_none());

        Ok(())
    }

    /// The families that document the echo as required keep every byte.
    #[test]
    fn always_policy_keeps_prior_turn_reasoning() -> anyhow::Result<()> {
        let spec = format_messages_with_echo(
            &two_turns_then_one_in_flight(),
            &ImageFormat::OpenAi,
            ReasoningEcho::Always,
        );
        let payload = serde_json::to_string(&spec)?;
        assert!(payload.contains("OLD REASONING"), "{payload}");
        assert!(payload.contains("LIVE REASONING"), "{payload}");
        Ok(())
    }

    /// With no user message yet there is no prior turn, so nothing is stale.
    #[test]
    fn reasoning_survives_when_there_is_no_prior_turn() -> anyhow::Result<()> {
        let spec = format_messages_with_echo(
            &[thinking_tool_call("call-1", "LIVE REASONING")],
            &ImageFormat::OpenAi,
            ReasoningEcho::CurrentTurnOnly,
        );
        assert_eq!(spec[0]["reasoning_content"], json!("LIVE REASONING"));
        Ok(())
    }

    /// A tool result is carried as a user-role message. It must not be mistaken
    /// for the user speaking, or the whole in-flight loop reads as a prior turn.
    #[test]
    fn a_tool_result_does_not_end_the_in_flight_turn() -> anyhow::Result<()> {
        let messages = vec![
            Message::user().with_text("question"),
            thinking_tool_call("call-1", "FIRST STEP"),
            tool_answer("call-1"),
            thinking_tool_call("call-2", "SECOND STEP"),
        ];
        let payload = serde_json::to_string(&format_messages_with_echo(
            &messages,
            &ImageFormat::OpenAi,
            ReasoningEcho::CurrentTurnOnly,
        ))?;
        assert!(payload.contains("FIRST STEP"), "{payload}");
        assert!(payload.contains("SECOND STEP"), "{payload}");
        Ok(())
    }

    /// Per-family table. DeepSeek and Moonshot/Kimi (which resolves to `Other`)
    /// document the echo as required, so they must never be trimmed.
    #[test]
    fn echo_policy_per_family() {
        use ReasoningEcho::*;
        let expected = [
            (ModelFamily::Glm, CurrentTurnOnly),
            (ModelFamily::OpenAi, CurrentTurnOnly),
            (ModelFamily::Xai, CurrentTurnOnly),
            (ModelFamily::Anthropic, CurrentTurnOnly),
            (ModelFamily::DeepSeek, Always),
            (ModelFamily::QwenLocal, Always),
            (ModelFamily::Other, Always),
        ];
        for (family, want) in expected {
            assert_eq!(ReasoningEcho::for_family(family), want, "{family:?}");
        }
        // exhaustive: every family in the enum is covered above
        assert_eq!(expected.len(), ModelFamily::ALL.len());

        // Kimi is not a named family, so it lands on the safe default.
        assert_eq!(
            ReasoningEcho::for_family(ModelFamily::resolve("kimicode", "kimi-k2.5")),
            Always
        );
    }

    /// `create_request` must pick the policy up, not just `format_messages`.
    #[test]
    fn create_request_strips_prior_turn_reasoning_for_glm() -> anyhow::Result<()> {
        let payload = serde_json::to_string(&create_request(
            &ModelConfig::new_or_fail("glm-5.3"),
            "system",
            &two_turns_then_one_in_flight(),
            &[],
            &ImageFormat::OpenAi,
            false,
        )?)?;
        assert!(!payload.contains("OLD REASONING"), "{payload}");
        assert!(payload.contains("LIVE REASONING"), "{payload}");
        Ok(())
    }

    /// ...and must not strip it for a family that needs it.
    #[test]
    fn create_request_keeps_prior_turn_reasoning_for_deepseek() -> anyhow::Result<()> {
        let payload = serde_json::to_string(&create_request(
            &ModelConfig::new_or_fail("deepseek-reasoner"),
            "system",
            &two_turns_then_one_in_flight(),
            &[],
            &ImageFormat::OpenAi,
            false,
        )?)?;
        assert!(payload.contains("OLD REASONING"), "{payload}");
        Ok(())
    }

    // ── Tool loops that end on per-turn host context (MOIM) ─────────────────
    //
    // Every tool-loop request ends on the results just returned plus the MOIM
    // block (clock, working directory, context fill). The agent sends MOIM as
    // its own user message after the results; for a while it rode INSIDE the
    // tool-result message, and this formatter emitted it AHEAD of the
    // `role: tool` item, so every chat/completions provider got a 400 on every
    // tool-loop turn. Both shapes must reach the wire in a legal order.

    const MOIM_TEXT: &str =
        "<info-msg>\nIt is currently 2026-09-26 10:00:00\nWorking directory: /w\n</info-msg>";

    /// The chat/completions contract: an assistant message with `tool_calls` is
    /// followed at once by one `tool` message per call id, before any other
    /// role.
    fn assert_tool_calls_answered_in_place(messages: &[Value]) {
        for (i, message) in messages.iter().enumerate() {
            let Some(calls) = message.get("tool_calls").and_then(Value::as_array) else {
                continue;
            };
            let mut wanted: Vec<&str> = calls.iter().filter_map(|c| c["id"].as_str()).collect();
            let mut answered: Vec<&str> = messages[i + 1..]
                .iter()
                .take_while(|next| next["role"] == "tool")
                .filter_map(|next| next["tool_call_id"].as_str())
                .collect();
            wanted.sort_unstable();
            answered.sort_unstable();
            assert_eq!(
                answered, wanted,
                "tool_calls at {i} are not answered in place: {messages:#?}"
            );
        }
    }

    fn wire_roles(payload: &Value) -> Vec<String> {
        payload["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["role"].as_str().unwrap_or_default().to_string())
            .collect()
    }

    /// The shape that shipped the 400: MOIM as a trailing text block of the
    /// tool-result message. The tool item goes first, the text after it.
    #[test]
    fn a_tool_result_message_carrying_text_emits_the_tool_item_first() -> anyhow::Result<()> {
        let messages = vec![
            Message::user().with_text("list the files"),
            Message::assistant().with_tool_request(
                "call_1",
                Ok(CallToolRequestParams::new("shell").with_arguments(object!({"command": "ls"}))),
            ),
            Message::user()
                .with_tool_response(
                    "call_1",
                    Ok(CallToolResult::success(vec![Content::text("a.py")])),
                )
                .with_text(MOIM_TEXT),
        ];
        let payload = create_request(
            &ModelConfig::new_or_fail("gpt-4o"),
            "system",
            &messages,
            &bench_tools(),
            &ImageFormat::OpenAi,
            false,
        )?;
        assert_eq!(
            wire_roles(&payload),
            ["system", "user", "assistant", "tool", "user"]
        );
        let wire = payload["messages"].as_array().unwrap();
        assert_eq!(wire[3]["tool_call_id"], "call_1");
        assert_eq!(wire[4]["content"], MOIM_TEXT);
        assert_tool_calls_answered_in_place(wire);
        Ok(())
    }

    /// Several results in one message, one of them carrying an image, plus
    /// text: every `tool` item first (in order), then the image carrier, then
    /// the text. Interleaving the image carrier between the tool items breaks
    /// the same contract as the text did.
    #[test]
    fn every_tool_item_precedes_the_user_content_of_a_mixed_message() -> anyhow::Result<()> {
        let messages = vec![
            Message::user().with_text("screenshot and list"),
            Message::assistant()
                .with_tool_request("call_a", Ok(CallToolRequestParams::new("screenshot")))
                .with_tool_request("call_b", Ok(CallToolRequestParams::new("shell"))),
            Message::user()
                .with_tool_response(
                    "call_a",
                    Ok(CallToolResult::success(vec![Content::image(
                        "aGk=",
                        "image/png",
                    )])),
                )
                .with_tool_response(
                    "call_b",
                    Ok(CallToolResult::success(vec![Content::text("a.py")])),
                )
                .with_text(MOIM_TEXT),
        ];
        let spec = format_messages(&messages, &ImageFormat::OpenAi);
        let roles: Vec<&str> = spec.iter().map(|m| m["role"].as_str().unwrap()).collect();
        assert_eq!(roles, ["user", "assistant", "tool", "tool", "user", "user"]);
        assert_eq!(spec[2]["tool_call_id"], "call_a");
        assert_eq!(spec[3]["tool_call_id"], "call_b");
        assert!(is_image_only_user_message(&spec[4]), "{:#?}", spec[4]);
        assert_eq!(spec[5]["content"], MOIM_TEXT);
        assert_tool_calls_answered_in_place(&spec);
        Ok(())
    }

    /// Two shapes of the same tool-loop tail: MOIM as its own message after the
    /// results (what the agent sends) and MOIM inside the result message (what
    /// it sent before). Both must format identically.
    fn with_moim_at_the_tail(mut messages: Vec<Message>) -> [(&'static str, Vec<Message>); 2] {
        let own_message = {
            let mut m = messages.clone();
            m.push(Message::user().with_text(MOIM_TEXT));
            m
        };
        let last = messages.pop().expect("a tool-loop tail");
        messages.push(last.with_text(MOIM_TEXT));
        [
            ("MOIM as its own message", own_message),
            ("MOIM inside the result message", messages),
        ]
    }

    /// GLM (CurrentTurnOnly) mid tool loop: the MOIM message at the tail is not
    /// the user speaking, so it must not become the turn boundary. Before the
    /// fix it did, and the in-flight call lost the reasoning behind it.
    #[test]
    fn moim_at_the_tail_of_a_tool_loop_does_not_end_the_in_flight_turn() -> anyhow::Result<()> {
        for (shape, messages) in with_moim_at_the_tail(two_turns_then_one_in_flight()) {
            let payload = create_request(
                &ModelConfig::new_or_fail("glm-5.3"),
                "system",
                &messages,
                &[],
                &ImageFormat::OpenAi,
                false,
            )?;
            let wire = payload["messages"].as_array().unwrap();
            assert_tool_calls_answered_in_place(wire);
            let rendered = serde_json::to_string(wire)?;
            assert!(!rendered.contains("OLD REASONING"), "{shape}: {rendered}");
            assert!(rendered.contains("LIVE REASONING"), "{shape}: {rendered}");
            let in_flight = &wire[wire.len() - 3];
            assert_eq!(in_flight["tool_calls"][0]["id"], "call-2", "{shape}");
            assert_eq!(in_flight["reasoning_content"], "LIVE REASONING", "{shape}");
            let last = wire.last().unwrap();
            assert_eq!(last["role"], "user", "{shape}");
            assert_eq!(last["content"], MOIM_TEXT, "{shape}");
        }
        Ok(())
    }

    /// A real user message that happens to end with MOIM (the user's words plus
    /// the trailing block) IS the user speaking, and still ends the prior turn.
    #[test]
    fn a_user_message_with_moim_appended_still_ends_the_prior_turn() -> anyhow::Result<()> {
        let mut messages = two_turns_then_one_in_flight();
        messages.push(Message::assistant().with_text("done"));
        messages.push(
            Message::user()
                .with_text("third question")
                .with_text(MOIM_TEXT),
        );
        let rendered = serde_json::to_string(&format_messages_with_echo(
            &messages,
            &ImageFormat::OpenAi,
            ReasoningEcho::CurrentTurnOnly,
        ))?;
        assert!(!rendered.contains("OLD REASONING"), "{rendered}");
        assert!(!rendered.contains("LIVE REASONING"), "{rendered}");
        Ok(())
    }

    /// DeepSeek re-merges one response's split tool calls. MOIM at the tail, in
    /// either shape, must not cut the merge short or sit between a call and its
    /// result.
    #[test]
    fn split_parallel_calls_stay_answered_in_place_with_moim_at_the_tail() -> anyhow::Result<()> {
        let loop_tail = vec![
            Message::user().with_text("read both files"),
            thinking_tool_call("call-a", "PLAN"),
            tool_answer("call-a"),
            thinking_tool_call("call-b", "PLAN"),
            tool_answer("call-b"),
        ];
        for (shape, messages) in with_moim_at_the_tail(loop_tail) {
            let payload = create_request(
                &ModelConfig::new_or_fail("deepseek-reasoner"),
                "system",
                &messages,
                &[],
                &ImageFormat::OpenAi,
                false,
            )?;
            assert_eq!(
                wire_roles(&payload),
                ["system", "user", "assistant", "tool", "tool", "user"],
                "{shape}"
            );
            let wire = payload["messages"].as_array().unwrap();
            assert_eq!(
                wire[2]["tool_calls"].as_array().map(Vec::len),
                Some(2),
                "{shape}: the split calls merge back into one message"
            );
            assert_tool_calls_answered_in_place(wire);
        }
        Ok(())
    }

    #[test]
    fn test_format_messages_with_reasoning_content() -> anyhow::Result<()> {
        // Test that reasoning_content is properly included in formatted messages
        let mut message = Message::assistant()
            .with_content(MessageContent::thinking(
                "Thinking through the problem...",
                "",
            ))
            .with_text("The result is 42");

        // Add a tool call to test that reasoning_content works with tool calls
        message = message.with_tool_request(
            "tool1",
            Ok(rmcp::model::CallToolRequestParams::new("test_tool")
                .with_arguments(rmcp::object!({"param": "value"}))),
        );

        let spec = format_messages(&[message], &ImageFormat::OpenAi);

        assert_eq!(spec.len(), 1);
        assert_eq!(spec[0]["role"], "assistant");

        // Should have reasoning_content field
        assert!(spec[0].get("reasoning_content").is_some());
        assert_eq!(
            spec[0]["reasoning_content"],
            "Thinking through the problem..."
        );

        // Should have content
        assert_eq!(spec[0]["content"], "The result is 42");

        // Should have tool_calls
        assert!(spec[0]["tool_calls"].is_array());
        assert_eq!(spec[0]["tool_calls"][0]["function"]["name"], "test_tool");

        Ok(())
    }

    #[test_case(
        "data: {\"error\":{\"message\":\"Internal server error\",\"type\":\"server_error\",\"code\":500}}\ndata: [DONE]",
        "Internal server error";
        "openai error format"
    )]
    #[test_case(
        "data: {\"object\":\"error\",\"message\":\"CUDA out of memory\",\"code\":500}\ndata: [DONE]",
        "CUDA out of memory";
        "vllm error format"
    )]
    #[test_case(
        "data: {\"error\":{\"message\":\"Rate limit exceeded\",\"type\":\"rate_limit_error\"}}",
        "Rate limit exceeded";
        "error as first chunk"
    )]
    #[tokio::test]
    async fn test_mid_stream_server_error(response_lines: &str, expected_msg: &str) {
        let lines: Vec<String> = response_lines.lines().map(|s| s.to_string()).collect();
        let response_stream = tokio_stream::iter(lines.into_iter().map(Ok));
        let mut messages = std::pin::pin!(response_to_streaming_message(response_stream));
        let mut found_error = false;
        while let Some(result) = messages.next().await {
            if let Err(e) = result {
                let err_str = e.to_string();
                assert!(
                    err_str.contains(expected_msg),
                    "unexpected error text: {err_str}"
                );
                found_error = true;
                break;
            }
        }
        assert!(
            found_error,
            "expected an error but stream completed successfully"
        );
    }

    #[test]
    fn test_merge_split_tool_calls_with_reasoning() {
        let mut messages = vec![
            json!({"role": "assistant", "tool_calls": [{"id": "tc1", "type": "function", "function": {"name": "read", "arguments": "{}"}}], "reasoning_content": "thinking..."}),
            json!({"role": "tool", "tool_call_id": "tc1", "content": "result1"}),
            json!({"role": "assistant", "tool_calls": [{"id": "tc2", "type": "function", "function": {"name": "write", "arguments": "{}"}}], "reasoning_content": "thinking..."}),
            json!({"role": "tool", "tool_call_id": "tc2", "content": "result2"}),
        ];
        merge_split_tool_call_messages(&mut messages);

        assert_eq!(messages.len(), 3);
        assert_eq!(messages[0]["tool_calls"].as_array().unwrap().len(), 2);
        assert_eq!(messages[1]["role"], "tool");
        assert_eq!(messages[2]["role"], "tool");
    }

    #[test]
    fn test_no_merge_without_reasoning() {
        let mut messages = vec![
            json!({"role": "assistant", "tool_calls": [{"id": "tc1", "type": "function", "function": {"name": "read", "arguments": "{}"}}]}),
            json!({"role": "tool", "tool_call_id": "tc1", "content": "result1"}),
            json!({"role": "assistant", "tool_calls": [{"id": "tc2", "type": "function", "function": {"name": "write", "arguments": "{}"}}]}),
            json!({"role": "tool", "tool_call_id": "tc2", "content": "result2"}),
        ];
        merge_split_tool_call_messages(&mut messages);

        assert_eq!(messages.len(), 4);
        assert_eq!(messages[0]["tool_calls"].as_array().unwrap().len(), 1);
        assert_eq!(messages[2]["tool_calls"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn test_merge_split_tool_calls_with_image_gap() {
        let mut messages = vec![
            json!({"role": "assistant", "tool_calls": [{"id": "tc1", "type": "function", "function": {"name": "screenshot", "arguments": "{}"}}], "reasoning_content": "thinking..."}),
            json!({"role": "tool", "tool_call_id": "tc1", "content": "This tool result included an image that is uploaded in the next message."}),
            json!({"role": "user", "content": [{"type": "image_url", "image_url": {"url": "data:image/png;base64,abc"}}]}),
            json!({"role": "assistant", "tool_calls": [{"id": "tc2", "type": "function", "function": {"name": "click", "arguments": "{}"}}], "reasoning_content": "thinking..."}),
            json!({"role": "tool", "tool_call_id": "tc2", "content": "clicked"}),
        ];
        merge_split_tool_call_messages(&mut messages);

        assert_eq!(messages.len(), 4);
        assert_eq!(messages[0]["tool_calls"].as_array().unwrap().len(), 2);
        assert_eq!(messages[0]["role"], "assistant");
        assert_eq!(messages[1]["role"], "tool");
        assert_eq!(messages[1]["tool_call_id"], "tc1");
        assert_eq!(messages[2]["role"], "user");
        assert_eq!(messages[3]["role"], "tool");
        assert_eq!(messages[3]["tool_call_id"], "tc2");
    }

    #[test]
    fn test_merge_does_not_skip_real_user_message() {
        let mut messages = vec![
            json!({"role": "assistant", "tool_calls": [{"id": "tc1", "type": "function", "function": {"name": "read", "arguments": "{}"}}], "reasoning_content": "thinking..."}),
            json!({"role": "tool", "tool_call_id": "tc1", "content": "result1"}),
            json!({"role": "user", "content": "what happened?"}),
            json!({"role": "assistant", "tool_calls": [{"id": "tc2", "type": "function", "function": {"name": "write", "arguments": "{}"}}], "reasoning_content": "thinking..."}),
            json!({"role": "tool", "tool_call_id": "tc2", "content": "result2"}),
        ];
        merge_split_tool_call_messages(&mut messages);

        assert_eq!(messages.len(), 5);
        assert_eq!(messages[0]["tool_calls"].as_array().unwrap().len(), 1);
        assert_eq!(messages[2]["role"], "user");
        assert_eq!(messages[2]["content"], "what happened?");
        assert_eq!(messages[3]["tool_calls"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn test_get_usage_with_ollama_native_fields() {
        // Ollama-native fields should be picked up as fallback
        let usage = json!({
            "prompt_eval_count": 42,
            "eval_count": 128
        });
        let result = get_usage(&usage);
        assert_eq!(result.input_tokens, Some(42));
        assert_eq!(result.output_tokens, Some(128));
        assert_eq!(result.total_tokens, Some(170));
    }

    #[test]
    fn test_get_usage_prefers_openai_fields_over_ollama() {
        // Standard OpenAI fields should take precedence
        let usage = json!({
            "prompt_tokens": 10,
            "completion_tokens": 20,
            "prompt_eval_count": 42,
            "eval_count": 128
        });
        let result = get_usage(&usage);
        assert_eq!(result.input_tokens, Some(10));
        assert_eq!(result.output_tokens, Some(20));
        assert_eq!(result.total_tokens, Some(30));
    }

    #[test]
    fn test_get_usage_falls_back_when_openai_fields_are_null() {
        // When OpenAI fields exist but are null, should fall back to Ollama-native
        let usage = json!({
            "prompt_tokens": null,
            "completion_tokens": null,
            "prompt_eval_count": 42,
            "eval_count": 128
        });
        let result = get_usage(&usage);
        assert_eq!(result.input_tokens, Some(42));
        assert_eq!(result.output_tokens, Some(128));
        assert_eq!(result.total_tokens, Some(170));
    }
    // ── Prompt-cache prefix stability, on the OpenAI wire shape ──────────────
    //
    // DeepSeek, Z.AI and OpenAI all cache automatically on an exact prompt
    // prefix; there is no `cache_control` marker to place. What the provider
    // hashes is the rendered prompt, in this order: the leading system message,
    // the tool schemas, then the conversation. The tests below reconstruct that
    // order deliberately rather than serialising the whole payload, because
    // `serde_json` sorts object keys alphabetically and would put `messages`
    // before `tools` — a JSON artefact that has nothing to do with what the
    // provider caches on.

    fn bench_model() -> ModelConfig {
        ModelConfig {
            model_name: "deepseek-chat".to_string(),
            context_limit: Some(128_000),
            temperature: None,
            max_tokens: Some(1024),
            toolshim: false,
            toolshim_model: None,
            fast_model_config: None,
            request_params: None,
            reasoning: None,
        }
    }

    fn bench_tools() -> Vec<Tool> {
        vec![
            Tool::new(
                "edit",
                "Edit a file in place",
                object!({"type": "object", "properties": {"path": {"type": "string"}}}),
            ),
            Tool::new(
                "shell",
                "Run a shell command",
                object!({"type": "object", "properties": {"command": {"type": "string"}}}),
            ),
        ]
    }

    /// The byte sequence a prefix cache actually sees, in provider render order.
    fn cacheable_render(payload: &Value) -> String {
        let messages = payload["messages"].as_array().expect("messages array");
        let system = serde_json::to_string(&messages[0]).unwrap();
        let tools = serde_json::to_string(payload.get("tools").unwrap_or(&Value::Null)).unwrap();
        let rest: String = messages[1..]
            .iter()
            .map(|m| serde_json::to_string(m).unwrap())
            .collect();
        format!("{system}{tools}{rest}")
    }

    /// Turn N's conversation: user asks, model calls a tool, tool answers.
    fn three_turn_history() -> Vec<Message> {
        let mut messages = vec![
            Message::user().with_text("Implement the affine cipher."),
            Message::assistant().with_tool_request(
                "call_1",
                Ok(CallToolRequestParams::new("shell").with_arguments(object!({"command": "ls"}))),
            ),
        ];
        messages.push(Message::user().with_tool_response(
            "call_1",
            Ok(CallToolResult::success(vec![Content::text(
                "affine_cipher.py",
            )])),
        ));
        messages
    }

    #[test]
    fn the_volatile_tail_never_sits_inside_the_system_message() -> anyhow::Result<()> {
        let system = SystemPromptParts::new(
            "You are a coding agent.\n".to_string(),
            "\n# Live Status\n- 3 unread briefings\n".to_string(),
        );
        let payload = create_request_split(
            &bench_model(),
            &system,
            &three_turn_history(),
            &bench_tools(),
            &ImageFormat::OpenAi,
            false,
        )?;

        let messages = payload["messages"].as_array().unwrap();
        assert_eq!(
            messages[0]["content"], "You are a coding agent.\n",
            "the leading system message must carry the stable prefix ONLY"
        );

        // The tail is present, and it is last — after the whole conversation.
        let last = messages.last().unwrap();
        assert_eq!(last["role"], "system");
        assert_eq!(last["content"], "\n# Live Status\n- 3 unread briefings\n");
        assert_eq!(
            messages.len(),
            1 + three_turn_history().len() + 1,
            "system + history + one trailing volatile block"
        );
        Ok(())
    }

    #[test]
    fn two_consecutive_turns_share_a_prefix_covering_system_tools_and_history() -> anyhow::Result<()>
    {
        let tools = bench_tools();
        let model = bench_model();
        let stable = "You are a coding agent. Follow the recipe.\n".to_string();

        // Turn N.
        let history_a = three_turn_history();
        let request_a = create_request_split(
            &model,
            &SystemPromptParts::new(stable.clone(), "\n# Live Status\n- 3 unread\n".to_string()),
            &history_a,
            &tools,
            &ImageFormat::OpenAi,
            false,
        )?;

        // Turn N+1: the history has grown, and the live status has moved on.
        let mut history_b = history_a.clone();
        history_b.push(Message::assistant().with_text("Found it."));
        history_b.push(Message::user().with_text("Now make the tests pass."));
        let request_b = create_request_split(
            &model,
            &SystemPromptParts::new(
                stable.clone(),
                "\n# Live Status\n- 11 unread, 2 workers pending\n".to_string(),
            ),
            &history_b,
            &tools,
            &ImageFormat::OpenAi,
            false,
        )?;

        let render_a = cacheable_render(&request_a);
        let render_b = cacheable_render(&request_b);

        // Everything turn N sent EXCEPT its volatile tail must be a byte-prefix
        // of what turn N+1 sends. That is the whole property: system prompt,
        // tool schemas, and every prior message, all cacheable.
        let volatile_a =
            serde_json::to_string(request_a["messages"].as_array().unwrap().last().unwrap())
                .unwrap();
        let shared = render_a
            .strip_suffix(&volatile_a)
            .expect("turn N's render ends with its volatile block");
        assert!(
            render_b.starts_with(shared),
            "turn N+1 diverges from turn N inside the cacheable region"
        );

        // And the shared region is the bulk of the request, not a token or two.
        let lcp = render_a
            .as_bytes()
            .iter()
            .zip(render_b.as_bytes())
            .take_while(|(x, y)| x == y)
            .count();
        let system_bytes = serde_json::to_string(&request_a["messages"][0])
            .unwrap()
            .len();
        let tool_bytes = serde_json::to_string(&request_a["tools"]).unwrap().len();
        assert!(
            lcp >= system_bytes + tool_bytes,
            "longest common prefix ({lcp} bytes) does not even cover the system \
             prompt ({system_bytes}) plus the tool schemas ({tool_bytes})"
        );
        Ok(())
    }

    #[test]
    fn an_all_stable_prompt_is_byte_identical_to_the_unsplit_request() -> anyhow::Result<()> {
        let model = bench_model();
        let tools = bench_tools();
        let history = three_turn_history();
        let flat = create_request(
            &model,
            "You are a coding agent.\n",
            &history,
            &tools,
            &ImageFormat::OpenAi,
            false,
        )?;
        let split = create_request_split(
            &model,
            &SystemPromptParts::all_stable("You are a coding agent.\n".to_string()),
            &history,
            &tools,
            &ImageFormat::OpenAi,
            false,
        )?;
        assert_eq!(flat, split, "an empty volatile suffix must add nothing");
        Ok(())
    }

    // ── Cache-token reporting across the three OpenAI-compatible shapes ──────

    #[test]
    fn get_usage_reads_deepseeks_cache_hit_field() {
        let usage = get_usage(&json!({
            "prompt_tokens": 24_600,
            "completion_tokens": 120,
            "total_tokens": 24_720,
            "prompt_cache_hit_tokens": 23_552,
            "prompt_cache_miss_tokens": 1_048
        }));
        assert_eq!(usage.input_tokens, Some(24_600));
        assert_eq!(usage.cache_read_input_tokens, Some(23_552));
        // A miss is ordinary fresh input on a provider with no write premium —
        // never a cache *creation* charge.
        assert_eq!(usage.cache_write_input_tokens, None);
    }

    #[test]
    fn get_usage_reads_the_openai_shaped_cached_tokens_detail() {
        let usage = get_usage(&json!({
            "prompt_tokens": 10_000,
            "completion_tokens": 50,
            "prompt_tokens_details": { "cached_tokens": 9_216 }
        }));
        assert_eq!(usage.cache_read_input_tokens, Some(9_216));
    }

    #[test]
    fn get_usage_still_prefers_an_anthropic_shaped_passthrough() {
        // OpenRouter/LiteLLM proxying an Anthropic model keep Anthropic's names;
        // those must keep winning so their existing numbers do not move.
        let usage = get_usage(&json!({
            "prompt_tokens": 500,
            "completion_tokens": 10,
            "cache_read_input_tokens": 400,
            "cache_creation_input_tokens": 60,
            "prompt_cache_hit_tokens": 1
        }));
        assert_eq!(usage.cache_read_input_tokens, Some(400));
        assert_eq!(usage.cache_write_input_tokens, Some(60));
    }

    #[test]
    fn get_usage_reports_no_cache_when_the_provider_says_nothing() {
        let usage = get_usage(&json!({ "prompt_tokens": 100, "completion_tokens": 10 }));
        assert_eq!(usage.cache_read_input_tokens, None);
        assert_eq!(usage.cache_write_input_tokens, None);
    }
}
