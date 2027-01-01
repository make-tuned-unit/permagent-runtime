use anyhow::Result;
use async_stream::try_stream;
use async_trait::async_trait;
use futures::TryStreamExt;
use reqwest::StatusCode;
use serde_json::Value;
use std::io;
use tokio::pin;
use tokio_util::io::StreamReader;

use super::api_client::{ApiClient, AuthMethod};
use super::base::{
    collect_stream, ConfigKey, MessageStream, ModelInfo, Provider, ProviderDef, ProviderMetadata,
    ProviderUsage,
};
use super::errors::ProviderError;
use super::formats::anthropic::{
    cache_ttl, create_prewarm_request, create_request_split, get_usage, is_between_tools_rejection,
    response_to_streaming_message, thinking_type, voice_latency_config, without_voice_latency,
    ThinkingType,
};
use super::inventory::{config_secret_value, serialize_string_map, InventoryIdentityInput};
use super::openai_compatible::handle_status_openai_compat;
use super::openai_compatible::map_http_error_to_provider_error;
use super::retry::ProviderRetry;
use super::stream_budget::StreamBudget;
use crate::config::declarative_providers::DeclarativeProviderConfig;
use crate::conversation::message::Message;
use crate::cost_router::cache::SystemPromptParts;
use crate::model::ModelConfig;
use crate::providers::utils::RequestLog;
use futures::future::BoxFuture;
use rmcp::model::Tool;

const ANTHROPIC_PROVIDER_NAME: &str = "anthropic";
pub const ANTHROPIC_DEFAULT_MODEL: &str = "claude-sonnet-5-5";
const ANTHROPIC_DEFAULT_FAST_MODEL: &str = "claude-haiku-5-5";
pub(crate) const ANTHROPIC_KNOWN_MODELS: &[&str] = &[
    // Frontier / current generation
    "claude-fable-5-2",
    "claude-opus-5-5",
    "claude-sonnet-5-5",
    "claude-haiku-5-5",
    "claude-fable-5-1",
    "claude-fable-5",
    "claude-opus-4-8",
    "claude-sonnet-5",
    "claude-opus-4-7",
    "claude-opus-4-6",
    "claude-sonnet-4-6",
    // 4.5 line (still widely used)
    "claude-sonnet-4-5",
    "claude-sonnet-4-5-20250929",
    "claude-haiku-4-5",
    "claude-haiku-4-5-20251001",
    "claude-opus-4-5",
    "claude-opus-4-5-20251101",
];

const ANTHROPIC_DOC_URL: &str = "https://docs.anthropic.com/en/docs/about-claude/models";
const ANTHROPIC_API_VERSION: &str = "2023-06-01";

#[derive(serde::Serialize)]
pub struct AnthropicProvider {
    #[serde(skip)]
    api_client: ApiClient,
    model: ModelConfig,
    supports_streaming: bool,
    name: String,
    custom_models: Option<Vec<String>>,
    skip_canonical_filtering: bool,
}

/// Anthropic's own API host. A host match only; the caller resolved the URL.
pub(crate) fn is_first_party_anthropic_host(host: Option<&str>) -> bool {
    host.is_some_and(|h| h.eq_ignore_ascii_case("api.anthropic.com"))
}

/// How long an endpoint that refused `between_tools` is left alone before it
/// is tried again (a gateway gets upgraded; do not remember it forever).
const BETWEEN_TOOLS_REMEMBER_FOR: std::time::Duration = std::time::Duration::from_secs(10 * 60);

type RejectedMap =
    std::sync::Mutex<std::collections::HashMap<(String, String), std::time::Instant>>;

fn between_tools_rejections() -> &'static RejectedMap {
    static MAP: std::sync::OnceLock<RejectedMap> = std::sync::OnceLock::new();
    MAP.get_or_init(Default::default)
}

/// Whether this (endpoint, model) is currently remembered as refusing
/// `between_tools`.
pub(crate) fn between_tools_remembered(
    host: Option<&str>,
    model: &str,
    now: std::time::Instant,
) -> bool {
    let mut map = between_tools_rejections()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let key = (host.unwrap_or_default().to_string(), model.to_string());
    match map.get(&key) {
        Some(at) if now.saturating_duration_since(*at) < BETWEEN_TOOLS_REMEMBER_FOR => true,
        Some(_) => {
            map.remove(&key);
            false
        }
        None => false,
    }
}

/// Remember that this (endpoint, model) refused `between_tools`. Called only
/// once the same request WITHOUT it has succeeded, so a bad request that merely
/// mentions thinking cannot switch the feature off. Logs once, when first set.
pub(crate) fn remember_between_tools_rejected(
    host: Option<&str>,
    model: &str,
    now: std::time::Instant,
) {
    let mut map = between_tools_rejections()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let key = (host.unwrap_or_default().to_string(), model.to_string());
    if map.insert(key, now).is_none() {
        tracing::warn!(
            host = host.unwrap_or("unknown"),
            model,
            "endpoint refused thinking between_tools; voice turns go without it for 10 minutes"
        );
    }
}

impl AnthropicProvider {
    /// The request config for this call: a spoken turn on Sonnet 5.5 gets
    /// thinking off, applied here per request and never stored in the session's
    /// config, so typed turns are unchanged. An endpoint that is remembered as
    /// refusing it (see [`remember_between_tools_rejected`]) gets the plain one.
    fn request_config(&self, model_config: &ModelConfig, session_id: &str) -> ModelConfig {
        let voice = crate::events::voice_origin::is_voice_turn(session_id);
        let config = voice_latency_config(model_config, voice);
        if between_tools_remembered(
            self.api_client.endpoint_host().as_deref(),
            &model_config.model_name,
            std::time::Instant::now(),
        ) {
            return without_voice_latency(&config);
        }
        config
    }

    fn sent_between_tools(&self, config: &ModelConfig) -> bool {
        config
            .request_params
            .as_ref()
            .and_then(|p| p.get("thinking_type"))
            == Some(&serde_json::json!("between_tools"))
    }

    /// True only for Anthropic's own API: decided by the resolved base URL's
    /// host, so a custom provider pointed at `api.anthropic.com` qualifies and
    /// any gateway does not, whatever the provider is called.
    fn is_first_party_endpoint(&self) -> bool {
        is_first_party_anthropic_host(self.api_client.endpoint_host().as_deref())
    }

    /// The streaming request body for this call.
    fn stream_payload(
        &self,
        model_config: &ModelConfig,
        session_id: &str,
        system: &SystemPromptParts,
        messages: &[Message],
        tools: &[Tool],
    ) -> Result<(ModelConfig, Value), ProviderError> {
        let sent = self.request_config(model_config, session_id);
        let ttl = cache_ttl(&sent);
        let mut payload = create_request_split(&sent, system, messages, tools, &[], ttl)?;
        payload
            .as_object_mut()
            .unwrap()
            .insert("stream".to_string(), Value::Bool(true));
        Ok((sent, payload))
    }

    /// The zero-output prewarm body for this call.
    fn prewarm_payload(
        &self,
        model_config: &ModelConfig,
        session_id: &str,
        system: &SystemPromptParts,
        messages: &[Message],
        tools: &[Tool],
    ) -> Result<(ModelConfig, Value), ProviderError> {
        let sent = self.request_config(model_config, session_id);
        let payload = create_prewarm_request(&sent, system, messages, tools, cache_ttl(&sent))?;
        Ok((sent, payload))
    }

    pub async fn from_env(model: ModelConfig) -> Result<Self> {
        let model = model.with_fast(ANTHROPIC_DEFAULT_FAST_MODEL, ANTHROPIC_PROVIDER_NAME)?;

        let config = crate::config::Config::global();
        let api_key: String = config.get_secret("ANTHROPIC_API_KEY")?;
        let host: String = config
            .get_param("ANTHROPIC_HOST")
            .unwrap_or_else(|_| "https://api.anthropic.com".to_string());

        let auth = AuthMethod::ApiKey {
            header_name: "x-api-key".to_string(),
            key: api_key,
        };

        let api_client =
            ApiClient::new(host, auth)?.with_header("anthropic-version", ANTHROPIC_API_VERSION)?;

        Ok(Self {
            api_client,
            model,
            supports_streaming: true,
            name: ANTHROPIC_PROVIDER_NAME.to_string(),
            custom_models: None,
            skip_canonical_filtering: false,
        })
    }

    pub fn from_custom_config(
        model: ModelConfig,
        config: DeclarativeProviderConfig,
    ) -> Result<Self> {
        let global_config = crate::config::Config::global();
        let api_key: String = global_config
            .get_secret(&config.api_key_env)
            .map_err(|_| anyhow::anyhow!("Missing API key: {}", config.api_key_env))?;

        let auth = AuthMethod::ApiKey {
            header_name: "x-api-key".to_string(),
            key: api_key,
        };

        let mut api_client = ApiClient::new(config.base_url, auth)?
            .with_header("anthropic-version", ANTHROPIC_API_VERSION)?;

        if let Some(headers) = &config.headers {
            let mut header_map = reqwest::header::HeaderMap::new();
            for (key, value) in headers {
                let header_name = reqwest::header::HeaderName::from_bytes(key.as_bytes())?;
                let header_value = reqwest::header::HeaderValue::from_str(value)?;
                header_map.insert(header_name, header_value);
            }
            api_client = api_client.with_headers(header_map)?;
        }

        let supports_streaming = config.supports_streaming.unwrap_or(true);

        if !supports_streaming {
            return Err(anyhow::anyhow!(
                "Anthropic provider does not support non-streaming mode. All Claude models support streaming. \
                Please remove 'supports_streaming: false' from your provider configuration."
            ));
        }

        let custom_models = if !config.models.is_empty() {
            Some(config.models.iter().map(|m| m.name.clone()).collect())
        } else {
            None
        };

        let model = if let Some(ref fast_model_name) = config.fast_model {
            model.with_fast(fast_model_name, &config.name)?
        } else {
            model
        };

        Ok(Self {
            api_client,
            model,
            supports_streaming,
            name: config.name.clone(),
            custom_models,
            skip_canonical_filtering: config.skip_canonical_filtering,
        })
    }

    fn get_conditional_headers(&self) -> Vec<(&str, &str)> {
        let mut headers = Vec::new();

        if self.model.model_name.starts_with("claude-3-7-sonnet-") {
            if thinking_type(&self.model) == ThinkingType::Enabled {
                headers.push(("anthropic-beta", "output-128k-2025-02-19"));
            }
            headers.push(("anthropic-beta", "token-efficient-tools-2025-02-19"));
        }

        headers
    }

    async fn fetch_models_from_api(&self) -> Result<Vec<String>, ProviderError> {
        let response = self.api_client.request(None, "v1/models").api_get().await?;

        if response.status == StatusCode::NOT_FOUND {
            let msg = response
                .payload
                .as_ref()
                .and_then(|p| p.get("error").and_then(|e| e.get("message")))
                .and_then(|m| m.as_str())
                .unwrap_or("models endpoint not found")
                .to_string();
            return Err(ProviderError::EndpointNotFound(msg));
        }

        if response.status != StatusCode::OK {
            return Err(map_http_error_to_provider_error(
                response.status,
                response.payload,
            ));
        }

        let json = response.payload.unwrap_or_default();
        let arr = json.get("data").and_then(|v| v.as_array()).ok_or_else(|| {
            ProviderError::RequestFailed(
                "Missing 'data' array in Anthropic models response".to_string(),
            )
        })?;

        let mut models: Vec<String> = arr
            .iter()
            .filter_map(|m| m.get("id").and_then(|v| v.as_str()).map(str::to_string))
            .collect();
        models.sort();
        Ok(models)
    }
}

impl ProviderDef for AnthropicProvider {
    type Provider = Self;

    fn metadata() -> ProviderMetadata {
        let models: Vec<ModelInfo> = ANTHROPIC_KNOWN_MODELS
            .iter()
            .map(|&model_name| {
                let context = if model_name == "claude-haiku-5-5" {
                    1_000_000
                } else {
                    200_000
                };
                ModelInfo::new(model_name, context)
            })
            .collect();

        ProviderMetadata::with_models(
            ANTHROPIC_PROVIDER_NAME,
            "Anthropic",
            "Claude and other models from Anthropic",
            ANTHROPIC_DEFAULT_MODEL,
            models,
            ANTHROPIC_DOC_URL,
            vec![
                ConfigKey::new("ANTHROPIC_API_KEY", true, true, None, true),
                ConfigKey::new(
                    "ANTHROPIC_HOST",
                    true,
                    false,
                    Some("https://api.anthropic.com"),
                    false,
                ),
            ],
        )
        .with_setup_steps(vec![
            "Go to https://platform.claude.com/settings/keys",
            "Click 'Create Key'",
            "Copy the key and paste it above",
        ])
    }

    fn from_env(
        model: ModelConfig,
        _extensions: Vec<crate::config::ExtensionConfig>,
    ) -> BoxFuture<'static, Result<Self::Provider>> {
        Box::pin(Self::from_env(model))
    }

    fn supports_inventory_refresh() -> bool {
        true
    }

    fn inventory_identity() -> Result<InventoryIdentityInput> {
        let config = crate::config::Config::global();
        let mut identity =
            InventoryIdentityInput::new(ANTHROPIC_PROVIDER_NAME, ANTHROPIC_PROVIDER_NAME)
                .with_public(
                    "host",
                    config
                        .get_param::<String>("ANTHROPIC_HOST")
                        .unwrap_or_else(|_| "https://api.anthropic.com".to_string()),
                );

        if let Some(api_key) = config_secret_value(config, "ANTHROPIC_API_KEY") {
            identity = identity.with_secret("api_key", api_key);
        }
        if let Ok(headers) = config
            .get_secret::<std::collections::HashMap<String, String>>("ANTHROPIC_CUSTOM_HEADERS")
        {
            identity = identity.with_secret("headers", serialize_string_map(&headers)?);
        }

        Ok(identity)
    }
}

#[async_trait]
impl Provider for AnthropicProvider {
    fn tool_calls_gated(&self) -> bool {
        true
    }

    // Request/retry operations are direct awaits; no spawned request transport.
    fn supports_native_pretransport_gate(&self) -> bool {
        true
    }

    fn get_name(&self) -> &str {
        &self.name
    }

    fn skip_canonical_filtering(&self) -> bool {
        self.skip_canonical_filtering
    }

    fn get_model_config(&self) -> ModelConfig {
        self.model.clone()
    }

    async fn fetch_account_models(&self) -> Result<Option<Vec<String>>, ProviderError> {
        match self.fetch_models_from_api().await {
            Err(e) if e.is_endpoint_not_found() => Ok(None),
            listed => listed.map(Some),
        }
    }

    async fn fetch_supported_models(&self) -> Result<Vec<String>, ProviderError> {
        if let Some(custom_models) = &self.custom_models {
            match self.fetch_models_from_api().await {
                Ok(models) => return Ok(models),
                Err(e) if e.is_endpoint_not_found() => {
                    tracing::debug!(
                        "Models endpoint not implemented for provider '{}' ({}), using predefined list",
                        self.name,
                        e
                    );
                    return Ok(custom_models.clone());
                }
                Err(e) => return Err(e),
            }
        }

        self.fetch_models_from_api().await
    }

    async fn stream(
        &self,
        model_config: &ModelConfig,
        session_id: &str,
        system: &str,
        messages: &[Message],
        tools: &[Tool],
    ) -> Result<MessageStream, ProviderError> {
        // A caller with no split to offer: treat the whole prompt as stable.
        // permagent-dispatch: seam=anthropic_stream_delegate_v1 class=excluded reason=provider_internal_delegate authority=agent_primary_stream
        self.stream_split(
            model_config,
            session_id,
            &SystemPromptParts::all_stable(system.to_string()),
            messages,
            tools,
        )
        .await
    }

    fn prewarm_supported(&self) -> bool {
        self.is_first_party_endpoint()
    }

    fn request_model_config(&self, model_config: &ModelConfig, session_id: &str) -> ModelConfig {
        self.request_config(model_config, session_id)
    }

    async fn prewarm_prefix(
        &self,
        model_config: &ModelConfig,
        session_id: &str,
        system: &SystemPromptParts,
        messages: &[Message],
        tools: &[Tool],
    ) -> Result<Option<crate::providers::base::Usage>, ProviderError> {
        // `max_tokens: 0` is documented for Anthropic's own API only. A custom
        // endpoint or a gateway built on this engine may bill or fail it
        // differently, so it gets no prewarm.
        if !self.prewarm_supported() {
            return Ok(None);
        }
        let (model_config, payload) =
            self.prewarm_payload(model_config, session_id, system, messages, tools)?;
        let conditional_headers = self.get_conditional_headers();
        let mut log = RequestLog::start_with_provenance(
            &model_config,
            &payload,
            self.api_client.endpoint_host(),
        )?;
        // One attempt: a prewarm that fails is not retried, because a turn may
        // be waiting behind it and the turn pays the cold prefill instead.
        // permagent-dispatch: seam=anthropic_cache_prewarm_v1 class=excluded reason=zero_output_prefill_cache_write authority=voice_prewarm
        let result = self
            .with_retry_config(
                || async {
                    let mut request = self.api_client.request(Some(session_id), "v1/messages");
                    for (key, value) in &conditional_headers {
                        request = request.header(key, value)?;
                    }
                    let resp = request.response_post(&payload).await?;
                    handle_status_openai_compat(resp).await
                },
                // No retries; the same physical-attempt audit as every
                // other request, so the reservation settles.
                crate::providers::RetryConfig::new(0, 1, 2.0, 1),
            )
            .await
            .inspect_err(|e| {
                let _ = log.error(e);
            })?;
        let body: Value = result
            .json()
            .await
            .map_err(|e| ProviderError::RequestFailed(format!("prewarm response: {e}")))?;
        let usage = get_usage(&body).ok();
        let _ = log.write(&body, usage.as_ref());
        Ok(usage)
    }

    async fn stream_split(
        &self,
        model_config: &ModelConfig,
        session_id: &str,
        system: &SystemPromptParts,
        messages: &[Message],
        tools: &[Tool],
    ) -> Result<MessageStream, ProviderError> {
        // Select the prompt-cache TTL from config (default 5-minute; opt into
        // 1-hour for long interactive sessions — see `cache_ttl`). Read-only
        // context is not pinned here yet: the pinning machinery, placement, and
        // cache guards are complete (`create_request_cached` + #727 guards), but
        // the producer that decides WHICH files a session pins is a separate
        // follow-up, so the slice is empty and behavior is unchanged until then.
        let (sent_config, mut payload) =
            self.stream_payload(model_config, session_id, system, messages, tools)?;
        let model_config = &sent_config;
        let ttl = cache_ttl(model_config);

        let conditional_headers = self.get_conditional_headers();
        let mut log = RequestLog::start_with_provenance(
            model_config,
            &payload,
            self.api_client.endpoint_host(),
        )?;

        let first = self
            .with_retry(|| async {
                let mut request = self.api_client.request(Some(session_id), "v1/messages");
                for (key, value) in &conditional_headers {
                    request = request.header(key, value)?;
                }
                let resp = request.response_post(&payload).await?;
                handle_status_openai_compat(resp).await
            })
            .await;
        let response = match first {
            Err(e)
                if self.sent_between_tools(model_config)
                    && is_between_tools_rejection(&e.to_string()) =>
            {
                // This endpoint may not know the thinking-off switch (a
                // gateway, say). Send the turn once without it; only if THAT
                // succeeds is the endpoint remembered as refusing it, so a
                // different 400 never turns the feature off.
                let plain = without_voice_latency(model_config);
                payload = create_request_split(&plain, system, messages, tools, &[], ttl)?;
                payload
                    .as_object_mut()
                    .unwrap()
                    .insert("stream".to_string(), Value::Bool(true));
                let retried = self
                    .with_retry(|| async {
                        let mut request = self.api_client.request(Some(session_id), "v1/messages");
                        for (key, value) in &conditional_headers {
                            request = request.header(key, value)?;
                        }
                        let resp = request.response_post(&payload).await?;
                        handle_status_openai_compat(resp).await
                    })
                    .await
                    .inspect_err(|e| {
                        let _ = log.error(e);
                    })?;
                remember_between_tools_rejected(
                    self.api_client.endpoint_host().as_deref(),
                    &model_config.model_name,
                    std::time::Instant::now(),
                );
                retried
            }
            other => other.inspect_err(|e| {
                let _ = log.error(e);
            })?,
        };

        let stream = response.bytes_stream().map_err(io::Error::other);

        Ok(Box::pin(try_stream! {
            let stream_reader = StreamReader::new(stream);
            let framed = tokio_util::codec::FramedRead::new(stream_reader, tokio_util::codec::LinesCodec::new()).map_err(anyhow::Error::from);

            let framed = log.observe_stream(framed);
            let message_stream = response_to_streaming_message(framed);
            pin!(message_stream);
            // Y8a: the same per-response budget `stream_openai_compat` carries.
            // Anthropic has its own framing and therefore its own loop, so the
            // bound has to be applied here too — an unbounded `while let` is
            // the defect, not the provider.
            let mut budget = StreamBudget::from_env();
            loop {
                // An INACTIVITY window, not the remaining total (G13 H2) — the
                // same shape `stream_openai_compat` carries.
                let next = match budget.next_timeout() {
                    Some(window) => tokio::time::timeout(
                        window,
                        futures::StreamExt::next(&mut message_stream),
                    )
                    .await
                    .map_err(|_| budget.timeout_error())?,
                    None => futures::StreamExt::next(&mut message_stream).await,
                };
                let Some(message) = next else { break };
                let (message, usage) = message.map_err(ProviderError::from_stream_failure)?;
                budget.record(message.as_ref())?;
                log.write(&message, usage.as_ref().map(|f| f.usage).as_ref())?;
                yield (message, usage);
            }
        }))
    }

    /// 2026-09-25 DAG K cost fix (HARNESS_COST_TRACE.md fix 8): if a caller
    /// invokes `complete_split` with an already-separated
    /// [`SystemPromptParts`], route it through the SAME stable/volatile
    /// split the interactive main loop already gets via [`Self::stream_split`],
    /// instead of the trait default's [`super::base::Provider::complete_split`]
    /// flattening everything back into one blob before it reaches this
    /// provider — see that default method's doc comment for the cache-read
    /// symptom this is meant to fix.
    ///
    /// NOT YET WIRED: as of this writing no production caller reaches this
    /// override — `AccountedFastCompletion::complete_one` /
    /// `complete_fast_inner` (`agents::reply_parts`), which back the
    /// planner/reviewer/summarizer paths, still call
    /// `Provider::complete` with a flat `system: &str`. See the TODO on
    /// [`super::base::Provider::complete_split`] for the callers that need
    /// wiring and why that wiring is deferred (ledger measurement, not a
    /// pre-release behavior change to cost accounting).
    async fn complete_split(
        &self,
        model_config: &ModelConfig,
        session_id: &str,
        system: &SystemPromptParts,
        messages: &[Message],
        tools: &[Tool],
    ) -> Result<(Message, ProviderUsage), ProviderError> {
        let stream = self
            .stream_split(model_config, session_id, system, messages, tools)
            .await?;
        collect_stream(stream).await
    }
}

#[cfg(test)]
mod haiku_55_tests {
    use super::*;

    #[test]
    fn haiku_55_catalogue_has_one_million_context_without_changing_defaults() {
        let metadata = AnthropicProvider::metadata();
        let model = metadata
            .known_models
            .iter()
            .find(|m| m.name == "claude-haiku-5-5")
            .unwrap();
        assert_eq!(model.context_limit, 1_000_000);
        assert_eq!(metadata.default_model, "claude-sonnet-5-5");
        assert_eq!(ANTHROPIC_DEFAULT_FAST_MODEL, "claude-haiku-5-5");
        let config = ModelConfig {
            model_name: "claude-haiku-5-5".to_string(),
            ..Default::default()
        }
        .with_canonical_limits("anthropic");
        assert_eq!(config.context_limit(), 1_000_000);
        assert_eq!(config.max_output_tokens(), 128_000);
        assert!(config.is_reasoning_model());
        assert_eq!(
            super::super::model_family::ModelFamily::resolve("anthropic", "claude-haiku-5-5"),
            super::super::model_family::ModelFamily::Anthropic
        );
    }
}

#[cfg(test)]
mod voice_request_tests {
    use super::*;
    use crate::events::voice_origin::{self, VoiceClient, VoiceOrigin};

    fn provider(host: &str, name: &str) -> AnthropicProvider {
        let api_client = ApiClient::new(
            host.to_string(),
            AuthMethod::ApiKey {
                header_name: "x-api-key".to_string(),
                key: "test".to_string(),
            },
        )
        .unwrap();
        AnthropicProvider {
            api_client,
            model: ModelConfig::new("claude-sonnet-5-5").unwrap(),
            supports_streaming: true,
            name: name.to_string(),
            custom_models: None,
            skip_canonical_filtering: false,
        }
    }

    fn parts() -> SystemPromptParts {
        SystemPromptParts::all_stable("system".to_string())
    }

    fn history() -> Vec<Message> {
        vec![
            Message::user().with_text("first"),
            Message::assistant().with_text("reply"),
            Message::user().with_text("next"),
        ]
    }

    /// The outgoing body of a voice turn carries thinking-off, and a typed turn
    /// in the same chat does not: the main latency fix, pinned at both the
    /// streaming and the prewarm request.
    #[test]
    fn a_voice_turn_request_body_carries_thinking_off_and_a_typed_turn_does_not() {
        let _env = env_lock::lock_env([
            ("CLAUDE_THINKING_TYPE", None::<&str>),
            ("CLAUDE_THINKING_EFFORT", None::<&str>),
            ("CLAUDE_THINKING_ENABLED", None::<&str>),
        ]);
        let p = provider("https://api.anthropic.com", "anthropic");
        let config = p.get_model_config();
        let voice_sid = "voice-request-body-session";
        let typed_sid = "typed-request-body-session";
        voice_origin::begin(
            voice_sid,
            VoiceOrigin {
                client: VoiceClient::Desktop,
                device_name: None,
                voice_only: false,
                desktop_abilities: false,
                owner_credential: true,
            },
        );
        let (_, voice_stream) = p
            .stream_payload(&config, voice_sid, &parts(), &history(), &[])
            .unwrap();
        let (_, voice_warm) = p
            .prewarm_payload(&config, voice_sid, &parts(), &history()[..2], &[])
            .unwrap();
        let (_, typed_stream) = p
            .stream_payload(&config, typed_sid, &parts(), &history(), &[])
            .unwrap();
        let (_, typed_warm) = p
            .prewarm_payload(&config, typed_sid, &parts(), &history()[..2], &[])
            .unwrap();
        voice_origin::end(voice_sid);

        for body in [&voice_stream, &voice_warm] {
            assert_eq!(
                body["thinking"],
                serde_json::json!({"type": "between_tools"})
            );
            assert!(body["output_config"]["effort"].is_string());
        }
        for body in [&typed_stream, &typed_warm] {
            assert!(body.get("thinking").is_none(), "a typed turn is unchanged");
        }
        assert_eq!(voice_stream["stream"], true);
        assert_eq!(voice_warm["max_tokens"], 0);
        assert!(voice_warm.get("stream").is_none());
        // The saved config was never touched.
        assert!(config.request_params.is_none());
    }

    #[test]
    fn a_remembered_rejection_removes_thinking_off_until_it_expires() {
        let _env = env_lock::lock_env([
            ("CLAUDE_THINKING_TYPE", None::<&str>),
            ("CLAUDE_THINKING_EFFORT", None::<&str>),
            ("CLAUDE_THINKING_ENABLED", None::<&str>),
        ]);
        let p = provider("https://gateway-remember.example", "custom_gateway");
        let config = p.get_model_config();
        let sid = "voice-remember-session";
        voice_origin::begin(
            sid,
            VoiceOrigin {
                client: VoiceClient::Desktop,
                device_name: None,
                voice_only: false,
                desktop_abilities: false,
                owner_credential: true,
            },
        );
        let host = Some("gateway-remember.example");
        let t0 = std::time::Instant::now();
        let (_, before) = p
            .stream_payload(&config, sid, &parts(), &history(), &[])
            .unwrap();
        assert_eq!(before["thinking"]["type"], "between_tools");
        assert!(!between_tools_remembered(host, &config.model_name, t0));

        remember_between_tools_rejected(host, &config.model_name, t0);
        assert!(between_tools_remembered(host, &config.model_name, t0));
        // Keyed by endpoint and model.
        assert!(!between_tools_remembered(
            Some("other.example"),
            &config.model_name,
            t0
        ));
        assert!(!between_tools_remembered(host, "claude-opus-5-5", t0));
        let (_, after) = p
            .stream_payload(&config, sid, &parts(), &history(), &[])
            .unwrap();
        assert!(after.get("thinking").is_none());
        voice_origin::end(sid);

        // It expires.
        let later = t0 + BETWEEN_TOOLS_REMEMBER_FOR + std::time::Duration::from_secs(1);
        assert!(!between_tools_remembered(host, &config.model_name, later));
    }

    #[test]
    fn the_prewarm_is_for_the_first_party_host_only_whatever_the_provider_is_called() {
        // A custom provider pointed at Anthropic's own host qualifies.
        assert!(provider("https://api.anthropic.com", "custom_anthropic_main").prewarm_supported());
        assert!(provider("https://api.anthropic.com/v1", "anthropic").prewarm_supported());
        // Gateways and look-alikes do not, even when named "anthropic".
        assert!(!provider("https://gateway.example.com", "anthropic").prewarm_supported());
        assert!(!provider("https://api.anthropic.com.evil.test", "anthropic").prewarm_supported());
        assert!(
            !provider("https://api.minimax.io/anthropic", "custom_minimax").prewarm_supported()
        );
        assert!(is_first_party_anthropic_host(Some("API.ANTHROPIC.COM")));
        assert!(!is_first_party_anthropic_host(None));
    }

    /// Slice of this file's production source from the first `start` to the
    /// next `end`, whitespace-squashed (rustfmt wraps lines).
    #[allow(clippy::string_slice)]
    fn region(start: &str, end: &str) -> String {
        let squash = |text: &str| text.split_whitespace().collect::<String>();
        let source = include_str!("anthropic.rs");
        let cut = source
            .find(concat!("#[cfg(test)]", "\nmod voice_request_tests"))
            .unwrap();
        let production = squash(&source[..cut]);
        let start = squash(start);
        let from = production.find(&start).unwrap_or_else(|| panic!("{start}"));
        let rest = &production[from..];
        let to = rest[start.len()..]
            .find(&squash(end))
            .map(|i| i + start.len())
            .unwrap_or(rest.len());
        rest[..to].to_string()
    }

    /// The real call sites, not just the helpers, are what the owner's turns
    /// go through. Each assertion fails if its wiring is reverted.
    #[test]
    #[allow(clippy::string_slice)]
    fn the_request_paths_use_the_per_request_payloads_and_a_single_logged_attempt() {
        let stream = region("async fn stream_split(", "async fn complete_split(");
        assert!(stream.contains(
            &"self.stream_payload("
                .split_whitespace()
                .collect::<String>()
        ));
        // Order: the request without between_tools must succeed BEFORE the
        // endpoint is remembered as refusing it.
        let retried = stream.find("letretried=").expect("retry result");
        let remember = stream
            .find("remember_between_tools_rejected(")
            .expect("remember");
        assert!(retried < remember);
        let send = stream[retried..]
            .find("response_post(")
            .expect("retry sends");
        assert!(send < remember - retried);
        assert_eq!(
            stream.matches("remember_between_tools_rejected(").count(),
            1
        );

        let prewarm = region("async fn prewarm_prefix(", "async fn stream_split(");
        assert!(prewarm.contains("self.prewarm_payload("));
        assert!(prewarm.contains("self.prewarm_supported()"));
        // One HTTP attempt, through the attempt audit, with a request-log row.
        assert!(prewarm.contains("RetryConfig::new(0,1,2.0,1)"));
        assert!(!prewarm.contains(".with_retry("));
        assert_eq!(prewarm.matches("response_post(").count(), 1);
        assert!(prewarm.contains("RequestLog::start_with_provenance("));
        assert!(prewarm.contains("log.write(&body"));
        assert!(prewarm.contains("log.error(e)"));
    }
}
