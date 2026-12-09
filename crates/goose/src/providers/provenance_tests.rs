//! Wire-level coverage for every declarative completion transport. No real API calls.
use super::anthropic::AnthropicProvider;
use super::api_client::{ApiClient, AuthMethod};
use super::base::Provider;
use super::ollama::OllamaProvider;
use super::openai::OpenAiProvider;
use super::openai_compatible::OpenAiCompatibleProvider;
use super::utils::RequestLog;
use crate::config::declarative_providers::DeclarativeProviderConfig;
use crate::conversation::message::Message;
use crate::cost_router::cache::SystemPromptParts;
use crate::model::ModelConfig;
use futures::StreamExt;
use serde_json::{json, Value};
use wiremock::{
    matchers::{method, path},
    Mock, MockServer, ResponseTemplate,
};

fn latest_provenance(root: &std::path::Path) -> Value {
    let text = std::fs::read_to_string(root.join("logs/llm_request.0.jsonl")).unwrap();
    let records: Vec<Value> = text
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter_map(|line| line.get("provenance").cloned())
        .collect();
    assert_eq!(records.len(), 1, "exactly one provenance line: {text}");
    records[0].clone()
}

fn sse(events: &[Value]) -> String {
    events
        .iter()
        .map(|event| format!("data: {event}\n\n"))
        .collect()
}

fn response_body(engine: &str, streaming: bool, responses: bool, native: bool) -> String {
    if engine == "anthropic" {
        return sse(&[
            json!({"type":"message_start","message":{"id":"msg_1","role":"assistant","content":[],"model":"served-revision","usage":{"input_tokens":10,"output_tokens":0}}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"ok"}}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":1}}),
            json!({"type":"message_stop"}),
        ]);
    }
    if native {
        return format!(
            "{}\n{}\n",
            json!({"model":"served-revision","message":{"role":"assistant","content":"ok"},"done":false}),
            json!({"model":"served-revision","message":{"role":"assistant","content":""},"done":true,"done_reason":"stop","prompt_eval_count":10,"eval_count":1})
        );
    }
    if responses {
        let response = json!({"id":"resp_1","object":"response","created_at":0,"status":"completed","model":"served-revision","output":[{"type":"message","id":"msg_1","role":"assistant","status":"completed","content":[{"type":"output_text","text":"ok","annotations":[]}]}],"usage":{"input_tokens":10,"output_tokens":1,"total_tokens":11}});
        return if streaming {
            sse(&[
                json!({"type":"response.created","sequence_number":1,"response":{"id":"resp_1","object":"response","created_at":0,"status":"in_progress","model":"served-revision","output":[]}}),
                json!({"type":"response.output_text.delta","sequence_number":2,"item_id":"msg_1","output_index":0,"content_index":0,"delta":"ok"}),
                json!({"type":"response.completed","sequence_number":3,"response":response}),
            ])
        } else {
            response.to_string()
        };
    }
    if streaming {
        // The model is only on the first chunk; the usage frame omits it.
        sse(&[
            json!({"id":"chat_1","model":"served-revision","choices":[{"index":0,"delta":{"role":"assistant","content":"ok"},"finish_reason":null}]}),
            json!({"id":"chat_1","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}),
            json!({"id":"chat_1","choices":[],"usage":{"prompt_tokens":10,"completion_tokens":1,"total_tokens":11}}),
        ]) + "data: [DONE]\n\n"
    } else {
        json!({"id":"chat_1","model":"served-revision","choices":[{"index":0,"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],"usage":{"prompt_tokens":10,"completion_tokens":1,"total_tokens":11}}).to_string()
    }
}

async fn exercise(engine: &str, streaming: bool, responses: bool, native: bool) {
    let root = tempfile::tempdir().unwrap();
    let _env = env_lock::lock_env([
        ("PERMAGENT_PATH_ROOT", Some(root.path().to_str().unwrap())),
        ("M2_ANTHROPIC_KEY", Some("test-secret")),
        ("GOOSE_INPUT_LIMIT", None),
        ("GOOSE_CONTEXT_LIMIT", None),
        ("OLLAMA_CONTEXT_LENGTH", None),
        ("OLLAMA_MAX_NUM_CTX", None),
        ("PERMAGENT_OPENAI_TPM_BUDGET", Some("0")),
        ("PERMAGENT_OPENAI_MIN_INTERVAL_MS", Some("0")),
    ]);
    let server = MockServer::start().await;
    let endpoint = if engine == "anthropic" {
        "/v1/messages"
    } else if native {
        "/api/chat"
    } else if responses {
        "/v1/responses"
    } else {
        "/v1/chat/completions"
    };
    Mock::given(method("POST"))
        .and(path(endpoint))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header(
                    "content-type",
                    if streaming {
                        "text/event-stream"
                    } else {
                        "application/json"
                    },
                )
                .set_body_string(response_body(engine, streaming, responses, native)),
        )
        .expect(4)
        .mount(&server)
        .await;
    if engine == "ollama" {
        Mock::given(method("POST"))
            .and(path("/api/show"))
            .respond_with(if native {
                ResponseTemplate::new(200).set_body_json(json!({
                    "model_info":{"general.architecture":"qwen2","qwen2.context_length":32768},
                    "parameters":""
                }))
            } else {
                ResponseTemplate::new(200).set_body_json(
                    json!({"remote_model":"cloud-model","remote_host":"https://ollama.com"}),
                )
            })
            .mount(&server)
            .await;
    }
    let model = ModelConfig::new_or_fail(if responses {
        "gpt-5.4-mini"
    } else if engine == "anthropic" {
        "claude-opus-4-6"
    } else {
        "requested-alias"
    })
    .with_temperature(Some(0.25))
    .with_max_tokens(Some(4096))
    .with_context_limit(Some(32768))
    .with_request_params(Some(std::collections::HashMap::from([
        ("top_p".to_string(), json!(0.8)),
        ("enable_thinking".to_string(), json!(false)),
    ])));
    let config: DeclarativeProviderConfig = serde_json::from_value(json!({
        "name":"custom_m2", "engine": if engine == "compat" { "openai" } else { engine },
        "display_name":"m2", "base_url":server.uri(), "base_path":endpoint,
        "api_key_env":"M2_ANTHROPIC_KEY", "requires_auth":false,
        "models":[], "supports_streaming":streaming
    }))
    .unwrap();
    let provider: Box<dyn Provider> = match engine {
        "openai" => Box::new(OpenAiProvider::from_custom_config(model.clone(), config).unwrap()),
        "anthropic" => {
            Box::new(AnthropicProvider::from_custom_config(model.clone(), config).unwrap())
        }
        "ollama" => Box::new(OllamaProvider::from_custom_config(model.clone(), config).unwrap()),
        "compat" => Box::new(OpenAiCompatibleProvider::new(
            "custom_m2".into(),
            ApiClient::new(format!("{}/v1", server.uri()), AuthMethod::NoAuth).unwrap(),
            model.clone(),
            String::new(),
        )),
        _ => unreachable!(),
    };
    let messages = [Message::user().with_text("hello")];
    let system = SystemPromptParts::all_stable("system".to_string());
    // Covers public streaming/completion entry points, with and without split prompts.
    for entry in 0..4 {
        match entry {
            0 | 1 => {
                let mut stream = if entry == 0 {
                    provider
                        .stream(&model, "m2", "system", &messages, &[])
                        .await
                } else {
                    provider
                        .stream_split(&model, "m2", &system, &messages, &[])
                        .await
                }
                .unwrap();
                while let Some(chunk) = stream.next().await {
                    chunk.unwrap();
                }
                drop(stream);
            }
            2 => {
                let (_, usage) = provider
                    .complete(&model, "m2", "system", &messages, &[])
                    .await
                    .unwrap();
                if matches!(engine, "openai" | "anthropic") {
                    assert_eq!(
                        usage.served_model_observed.as_deref(),
                        Some("served-revision")
                    );
                }
            }
            _ => {
                let (_, usage) = provider
                    .complete_split(&model, "m2", &system, &messages, &[])
                    .await
                    .unwrap();
                if matches!(engine, "openai" | "anthropic") {
                    assert_eq!(
                        usage.served_model_observed.as_deref(),
                        Some("served-revision")
                    );
                }
            }
        }
        let p = latest_provenance(root.path());
        assert_eq!(p["requested_model"], model.model_name);
        assert_eq!(p["returned_model"], "served-revision");
        assert_eq!(p["response_observed"], true);
        assert_eq!(p["endpoint_host"], "127.0.0.1");
        assert!(!p.to_string().contains("test-secret"));
        let requests = server.received_requests().await.unwrap();
        let sent: Value = serde_json::from_slice(
            &requests
                .iter()
                .rev()
                .find(|request| request.url.path() == endpoint)
                .unwrap()
                .body,
        )
        .unwrap();
        for key in ["temperature", "top_p"] {
            let field = sent
                .get(key)
                .or_else(|| sent.get("options").and_then(|v| v.get(key)));
            assert_eq!(p[key], field.cloned().unwrap_or(Value::Null));
            assert_eq!(p[format!("{key}_sent")], field.is_some());
        }
        for key in [
            "reasoning",
            "reasoning_effort",
            "thinking",
            "think",
            "enable_thinking",
        ] {
            assert_eq!(p[key], sent.get(key).cloned().unwrap_or(Value::Null));
        }
        assert_eq!(
            p["output_effort"],
            sent.pointer("/output_config/effort")
                .cloned()
                .unwrap_or(Value::Null)
        );
        if responses {
            assert_eq!(p["temperature_sent"], false);
            assert_eq!(p["reasoning"]["effort"], "medium");
        }
    }
}

#[tokio::test]
async fn m2_declarative_openai_chat_stream() {
    exercise("openai", true, false, false).await;
}
#[tokio::test]
async fn m2_declarative_openai_chat_json() {
    exercise("openai", false, false, false).await;
}
#[tokio::test]
async fn m2_declarative_openai_responses_stream() {
    exercise("openai", true, true, false).await;
}
#[tokio::test]
async fn m2_declarative_openai_responses_json() {
    exercise("openai", false, true, false).await;
}
#[tokio::test]
async fn m2_declarative_anthropic_stream_and_complete() {
    exercise("anthropic", true, false, false).await;
}
#[tokio::test]
async fn m2_declarative_ollama_native_stream_and_complete() {
    exercise("ollama", true, false, true).await;
}
#[tokio::test]
async fn m2_declarative_ollama_compat_stream_and_complete() {
    exercise("ollama", true, false, false).await;
}
#[tokio::test]
async fn m2_openai_compatible_stream_and_complete() {
    exercise("compat", true, false, false).await;
}

#[tokio::test]
async fn m2_log_omitted_sampling_model_late_model_and_cancellation() {
    let root = tempfile::tempdir().unwrap();
    let _env = env_lock::lock_env([("PERMAGENT_PATH_ROOT", Some(root.path().to_str().unwrap()))]);
    let model = ModelConfig::new_or_fail("alias").with_temperature(Some(0.9));
    for lines in [
        vec!["data: {\"choices\":[]}"],
        vec![
            "data: {\"choices\":[]}",
            "data: {\"model\":\"late-model\"}",
            "data: {\"model\":\"ignored-later-model\"}",
        ],
        vec![],
    ] {
        let log = RequestLog::start_with_provenance(
            &model,
            &json!({"model":"wire-alias"}),
            Some("example.test".into()),
        )
        .unwrap();
        let mut stream = log.observe_stream(futures::stream::iter(
            lines.iter().map(|line| Ok(line.to_string())),
        ));
        while stream.next().await.is_some() {}
        drop(stream);
        drop(log);
        let p = latest_provenance(root.path());
        assert_eq!(p["requested_model"], "wire-alias");
        assert_eq!(p["temperature"], Value::Null);
        assert_eq!(p["temperature_sent"], false);
        assert_eq!(p["top_p"], Value::Null);
        assert_eq!(p["top_p_sent"], false);
        assert_eq!(p["response_observed"], !lines.is_empty());
        assert_eq!(
            p["returned_model"],
            if lines.len() > 1 {
                json!("late-model")
            } else {
                Value::Null
            }
        );
    }
    let log = RequestLog::start_with_provenance(&model, &json!({}), None).unwrap();
    let mut stream = log.observe_stream(futures::stream::iter([
        Ok("data: {\"model\":\"before-cancel\"}".to_string()),
        Ok("data: {\"model\":\"unread\"}".to_string()),
    ]));
    stream.next().await.unwrap().unwrap();
    drop(stream);
    drop(log);
    assert_eq!(
        latest_provenance(root.path())["returned_model"],
        "before-cancel"
    );
}

#[test]
fn m2_endpoint_host_excludes_credentials_path_and_query() {
    let client = ApiClient::new(
        "https://user:secret@example.test:8443/v1?key=secret".into(),
        AuthMethod::NoAuth,
    )
    .unwrap();
    assert_eq!(client.endpoint_host().as_deref(), Some("example.test"));
}

#[test]
fn m2_log_sent_sampling_and_reasoning_flags_are_not_config_defaults() {
    let root = tempfile::tempdir().unwrap();
    let _env = env_lock::lock_env([("PERMAGENT_PATH_ROOT", Some(root.path().to_str().unwrap()))]);
    let model = ModelConfig::new_or_fail("alias").with_temperature(Some(0.9));
    for payload in [
        json!({"model":"alias","temperature":0.2,"top_p":0.7,
            "enable_thinking":false,"reasoning_effort":"high",
            "chat_template_kwargs":{"enable_thinking":true}}),
        json!({"model":"alias","options":{"temperature":0.2,"top_p":0.7},"think":false}),
        json!({"model":"alias","temperature":0.2,"top_p":0.7,
            "thinking":{"type":"enabled","budget_tokens":2048},"output_config":{"effort":"high"}}),
    ] {
        let mut log =
            RequestLog::start_with_provenance(&model, &payload, Some("example.test".into()))
                .unwrap();
        log.observe_response(&json!({"model":"revision"}));
        log.write(&json!({"content":"ok"}), None).unwrap();
        // Even repeated writes and drop must leave just one provenance line.
        log.write(&json!({"content":"more"}), None).unwrap();
        drop(log);
        let p = latest_provenance(root.path());
        assert_eq!(p["returned_model"], "revision");
        assert_eq!(p["temperature"], 0.2);
        assert_eq!(p["top_p"], 0.7);
        assert_eq!(p["temperature_sent"], true);
        assert_eq!(p["top_p_sent"], true);
        for key in ["reasoning_effort", "thinking", "think", "enable_thinking"] {
            assert_eq!(p[key], payload.get(key).cloned().unwrap_or(Value::Null));
        }
        assert_eq!(
            p["chat_template_enable_thinking"],
            payload
                .pointer("/chat_template_kwargs/enable_thinking")
                .cloned()
                .unwrap_or(Value::Null)
        );
        assert_eq!(
            p["output_effort"],
            payload
                .pointer("/output_config/effort")
                .cloned()
                .unwrap_or(Value::Null)
        );
    }
}

#[tokio::test]
async fn m2_chat_no_model_or_usage_still_writes_provenance() {
    let root = tempfile::tempdir().unwrap();
    let _env = env_lock::lock_env([
        ("PERMAGENT_PATH_ROOT", Some(root.path().to_str().unwrap())),
        ("PERMAGENT_OPENAI_TPM_BUDGET", Some("0")),
        ("PERMAGENT_OPENAI_MIN_INTERVAL_MS", Some("0")),
    ]);
    for streaming in [true, false] {
        let server = MockServer::start().await;
        let body = if streaming {
            sse(&[
                json!({"choices":[{"index":0,"delta":{"role":"assistant","content":"ok"},"finish_reason":"stop"}]}),
            ]) + "data: [DONE]\n\n"
        } else {
            json!({"choices":[{"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}]}).to_string()
        };
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .expect(1)
            .mount(&server)
            .await;
        let model = ModelConfig::new_or_fail("alias").with_temperature(None);
        let config = serde_json::from_value(json!({
            "name":"custom_m2", "engine":"openai", "display_name":"m2",
            "base_url":server.uri(), "base_path":"v1/chat/completions",
            "models":[], "requires_auth":false, "supports_streaming":streaming
        }))
        .unwrap();
        let provider = OpenAiProvider::from_custom_config(model.clone(), config).unwrap();
        let (_, usage) = provider
            .complete(
                &model,
                "m2",
                "system",
                &[Message::user().with_text("hello")],
                &[],
            )
            .await
            .unwrap();
        assert_eq!(usage.served_model_observed, None);
        let p = latest_provenance(root.path());
        assert_eq!(p["requested_model"], "alias");
        assert_eq!(p["returned_model"], Value::Null);
        assert_eq!(p["response_observed"], true);
        assert_eq!(p["temperature"], Value::Null);
        assert_eq!(p["temperature_sent"], false);
    }
}

#[tokio::test]
async fn m2_failed_request_logs_once_without_inventing_a_returned_model() {
    let root = tempfile::tempdir().unwrap();
    let _env = env_lock::lock_env([
        ("PERMAGENT_PATH_ROOT", Some(root.path().to_str().unwrap())),
        ("PERMAGENT_OPENAI_TPM_BUDGET", Some("0")),
        ("PERMAGENT_OPENAI_MIN_INTERVAL_MS", Some("0")),
    ]);
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(401).set_body_json(json!({"error":{"message":"invalid key"}})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let model = ModelConfig::new_or_fail("alias").with_temperature(None);
    let config = serde_json::from_value(json!({
        "name":"custom_m2", "engine":"openai", "display_name":"m2",
        "base_url":server.uri(), "models":[], "requires_auth":false
    }))
    .unwrap();
    let provider = OpenAiProvider::from_custom_config(model.clone(), config).unwrap();
    assert!(provider
        .complete(
            &model,
            "m2",
            "system",
            &[Message::user().with_text("hello")],
            &[]
        )
        .await
        .is_err());
    let p = latest_provenance(root.path());
    assert_eq!(p["requested_model"], "alias");
    assert_eq!(p["returned_model"], Value::Null);
    assert_eq!(p["response_observed"], false);
    assert_eq!(p["endpoint_host"], "127.0.0.1");
}

#[tokio::test]
async fn minimax_anthropic_response_joins_served_identity_to_settled_attempt() {
    use crate::config::GooseMode;
    use crate::session::session_manager::{CallOutcome, CallProvenance};
    use crate::session::{CostReservationOutcome, CostTier, SessionManager, SessionType};

    let root = tempfile::tempdir().unwrap();
    let _env = env_lock::lock_env([
        ("PERMAGENT_PATH_ROOT", Some(root.path().to_str().unwrap())),
        ("M2_ANTHROPIC_KEY", Some("local-fixture-secret")),
        ("PERMAGENT_OPENAI_TPM_BUDGET", Some("0")),
        ("PERMAGENT_OPENAI_MIN_INTERVAL_MS", Some("0")),
    ]);
    let server = MockServer::start().await;
    let body = sse(&[
        json!({"type":"message_start","message":{"id":"msg_1","role":"assistant","content":[],"model":"MiniMax-M2.7-served","usage":{"input_tokens":10,"output_tokens":0,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"ok"}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":1}}),
        json!({"type":"message_stop"}),
    ]);
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .insert_header("x-request-id", "minimax-request-id")
                .set_body_string(body),
        )
        .expect(1)
        .mount(&server)
        .await;

    let manager = std::sync::Arc::new(SessionManager::new(root.path().to_path_buf()));
    let session = manager
        .create_session(
            root.path().to_path_buf(),
            "MiniMax served-model join".into(),
            SessionType::User,
            GooseMode::Auto,
        )
        .await
        .unwrap();
    let task_id = manager.begin_budget_task(&session.id).await.unwrap();
    let reservation = manager
        .reserve_provider_invocation(
            "minimax-attempt-call",
            &session.id,
            Some(&task_id),
            0.5,
            "2099-01-01T00:00:00Z",
            &crate::cost_router::budget::BudgetConfig::default(),
        )
        .await
        .unwrap();
    let CostReservationOutcome::Granted { reservation_id } = reservation else {
        panic!("MiniMax reservation not granted: {reservation:?}");
    };

    let model = ModelConfig::new_or_fail("MiniMax-M2.7").with_max_tokens(Some(128));
    let config: DeclarativeProviderConfig = serde_json::from_value(json!({
        "name":"minimax", "engine":"anthropic", "display_name":"MiniMax",
        "base_url":server.uri(), "api_key_env":"M2_ANTHROPIC_KEY",
        "models":[{"name":"MiniMax-M2.7","context_limit":204800}],
        "supports_streaming":true
    }))
    .unwrap();
    let provider = AnthropicProvider::from_custom_config(model.clone(), config).unwrap();
    let invocation = crate::agents::reply_parts::ProviderInvocationContext {
        invocation_id: "minimax-attempt-call".into(),
        provider: "minimax".into(),
        model: "MiniMax-M2.7".into(),
        cost_tier: CostTier::PaidApi,
        reservation_id: Some(reservation_id),
        attempts_reserved: Some(1),
        reserved_output_tokens: Some(128),
        provenance: CallProvenance::default(),
        worker_binding: None,
    };
    let (result, evidence) =
        crate::cost_router::authorized_attempts::with_reservation_attempts_evidence(
            std::sync::Arc::clone(&manager),
            invocation.invocation_id.clone(),
            Some(1),
            provider.complete(
                &model,
                &session.id,
                "system",
                &[Message::user().with_text("hello")],
                &[],
            ),
        )
        .await;
    let (_message, usage) = result.expect("MiniMax-compatible call succeeds");
    assert_eq!(
        usage.served_model_observed.as_deref(),
        Some("MiniMax-M2.7-served")
    );
    assert!(!evidence.may_have_unsettled_billable_attempts());
    crate::agents::reply_parts::record_provider_usage(
        std::sync::Arc::clone(&manager),
        &session.id,
        None,
        &usage,
        false,
        Some(&invocation),
        None,
        CallOutcome::default(),
        false,
    )
    .await
    .unwrap();

    let pool = manager.pool_clone().await.unwrap();
    let joined: (String, String, String, String, Option<String>) = sqlx::query_as(
        "SELECT a.provider, a.requested_model, a.outcome, l.model, a.served_model
         FROM provider_attempts a JOIN cost_ledger l ON l.call_id = a.invocation_id
         WHERE a.invocation_id = ? ORDER BY a.ordinal DESC LIMIT 1",
    )
    .bind("minimax-attempt-call")
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        joined,
        (
            "minimax".into(),
            "MiniMax-M2.7".into(),
            "returned".into(),
            "MiniMax-M2.7".into(),
            Some("MiniMax-M2.7-served".into()),
        )
    );
}
