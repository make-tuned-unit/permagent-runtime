use super::api_client::{ApiClient, AuthMethod};
use super::base::{ConfigKey, ModelInfo, Provider, ProviderDef, ProviderMetadata};
use super::embedding::{EmbeddingCapable, EmbeddingRequest, EmbeddingResponse};
use super::errors::ProviderError;
use super::formats::openai::{create_request_split, get_usage, response_to_message};
use super::formats::openai_responses::{
    create_responses_request_split_with_prompt_cache, get_responses_incomplete_reason,
    get_responses_usage, responses_api_to_message, responses_api_to_streaming_message,
    ResponsesApiResponse,
};
use super::inventory::{config_secret_value, InventoryIdentityInput};
use super::openai_compatible::{
    handle_response_openai_compat, handle_status_openai_compat, stream_openai_compat,
    with_raw_line_liveness,
};
use super::retry::ProviderRetry;
use super::stream_budget::StreamBudget;
use super::utils::ImageFormat;
use crate::config::declarative_providers::DeclarativeProviderConfig;
use crate::conversation::message::Message;
use crate::cost_router::cache::SystemPromptParts;
use crate::session::CostTier;
use anyhow::Result;
use async_stream::try_stream;
use async_trait::async_trait;
use futures::future::BoxFuture;
use futures::{StreamExt, TryStreamExt};
use reqwest::StatusCode;
use std::collections::HashMap;
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::pin;
use tokio_util::codec::{FramedRead, LinesCodec};
use tokio_util::io::StreamReader;

use crate::model::ModelConfig;
use crate::providers::base::MessageStream;
use crate::providers::utils::RequestLog;
use rmcp::model::Tool;

const OPEN_AI_PROVIDER_NAME: &str = "openai";
const OPEN_AI_DEFAULT_BASE_PATH: &str = "v1/chat/completions";
const OPEN_AI_DEFAULT_RESPONSES_PATH: &str = "v1/responses";
const OPEN_AI_DEFAULT_MODELS_PATH: &str = "v1/models";
pub const OPEN_AI_DEFAULT_MODEL: &str = "gpt-6.2-sol";
pub const OPEN_AI_DEFAULT_FAST_MODEL: &str = "gpt-6-luna";
pub const OPEN_AI_KNOWN_MODELS: &[(&str, usize)] = &[
    // GPT-6.2 / 6.1 / 6 family (Astra / Sol / Terra / Luna capability tiers)
    ("gpt-6.2-astra", 1_050_000),
    ("gpt-6.2-sol", 1_000_000),
    ("gpt-6.1-terra", 1_000_000),
    ("gpt-6.1-sol", 1_000_000),
    ("gpt-6-sol", 1_000_000),
    ("gpt-6-luna", 1_000_000),
    ("gpt-6-astra", 1_000_000),
    // GPT-5.6 family (Sol / Terra / Luna capability tiers)
    ("gpt-5.6-sol", 1_000_000),
    ("gpt-5.6-terra", 1_000_000),
    ("gpt-5.6-luna", 1_000_000),
    ("gpt-5.6", 1_000_000),
    ("gpt-5.6-mini", 1_000_000),
    // GPT-5.4 / 5.3 / 5.2
    ("gpt-5.4", 1_000_000),
    ("gpt-5.4-mini", 400_000),
    ("gpt-5.4-nano", 400_000),
    ("gpt-5.4-pro", 1_000_000),
    ("gpt-5.3-codex", 400_000),
    ("gpt-5.2", 400_000),
    ("gpt-5.2-codex", 400_000),
    ("gpt-5.1-codex", 400_000),
    ("gpt-5-codex", 400_000),
    ("gpt-5-nano", 400_000),
    // Reasoning / prior gen still useful as fallbacks
    ("o3", 200_000),
    ("o4-mini", 128_000),
    ("gpt-4.1", 128_000),
    ("gpt-4.1-mini", 128_000),
    ("gpt-4o", 128_000),
    ("gpt-4o-mini", 128_000),
];

pub const OPEN_AI_DOC_URL: &str = "https://platform.openai.com/docs/models";

#[derive(Debug, serde::Serialize)]
pub struct OpenAiProvider {
    #[serde(skip)]
    api_client: ApiClient,
    base_path: String,
    organization: Option<String>,
    project: Option<String>,
    model: ModelConfig,
    custom_headers: Option<HashMap<String, String>>,
    supports_streaming: bool,
    name: String,
    custom_models: Option<Vec<String>>,
    skip_canonical_filtering: bool,
    /// Resolved billing class for this provider instance. Internal state for the
    /// reservation path, not part of the provider's serialized form — and
    /// `CostTier` deliberately carries no serde derives, because it is already
    /// validated in Rust and stored as TEXT (see its doc comment on the
    /// widen-in-two-places footgun).
    #[serde(skip)]
    cost_tier: CostTier,
}

impl OpenAiProvider {
    pub async fn from_env(model: ModelConfig) -> Result<Self> {
        let config = crate::config::Config::global();
        let host: String = config
            .get_param("OPENAI_HOST")
            .unwrap_or_else(|_| "https://api.openai.com".to_string());

        // Only apply the default fast model when talking to OpenAI directly.
        // Custom/compatible endpoints likely don't serve gpt-4o-mini, so
        // leave fast_model unset (complete_fast will fall back to the main model).
        // Parse the URL and compare the hostname exactly to avoid false positives
        // (e.g. https://api.openai.com.local:8000 or proxy paths containing api.openai.com).
        let is_openai = url::Url::parse(&host)
            .ok()
            .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
            .map(|h| h == "api.openai.com" || h.ends_with(".api.openai.com"))
            .unwrap_or(false);
        let model = if is_openai {
            model.with_fast(OPEN_AI_DEFAULT_FAST_MODEL, OPEN_AI_PROVIDER_NAME)?
        } else {
            model
        };

        let secrets = config
            .get_secrets("OPENAI_API_KEY", &["OPENAI_CUSTOM_HEADERS"])
            .unwrap_or_default();
        let api_key: Option<String> = secrets.get("OPENAI_API_KEY").cloned();
        let custom_headers: Option<HashMap<String, String>> = secrets
            .get("OPENAI_CUSTOM_HEADERS")
            .cloned()
            .map(parse_custom_headers);

        let base_path: String = config
            .get_param("OPENAI_BASE_PATH")
            .unwrap_or_else(|_| OPEN_AI_DEFAULT_BASE_PATH.to_string());
        let organization: Option<String> = config.get_param("OPENAI_ORGANIZATION").ok();
        let project: Option<String> = config.get_param("OPENAI_PROJECT").ok();
        let timeout_secs: u64 = config.get_param("OPENAI_TIMEOUT").unwrap_or(600);

        let auth = match api_key {
            Some(key) if !key.is_empty() => AuthMethod::BearerToken(key),
            _ => AuthMethod::NoAuth,
        };
        let mut api_client =
            ApiClient::with_timeout(host, auth, std::time::Duration::from_secs(timeout_secs))?;

        if let Some(org) = &organization {
            api_client = api_client.with_header("OpenAI-Organization", org)?;
        }

        if let Some(project) = &project {
            api_client = api_client.with_header("OpenAI-Project", project)?;
        }

        if let Some(headers) = &custom_headers {
            let mut header_map = reqwest::header::HeaderMap::new();
            for (key, value) in headers {
                let header_name = reqwest::header::HeaderName::from_bytes(key.as_bytes())?;
                let header_value = reqwest::header::HeaderValue::from_str(value)?;
                header_map.insert(header_name, header_value);
            }
            api_client = api_client.with_headers(header_map)?;
        }

        Ok(Self {
            api_client,
            base_path,
            organization,
            project,
            model,
            custom_headers,
            supports_streaming: true,
            name: OPEN_AI_PROVIDER_NAME.to_string(),
            custom_models: None,
            skip_canonical_filtering: false,
            cost_tier: CostTier::PaidApi,
        })
    }

    #[doc(hidden)]
    pub fn new(api_client: ApiClient, model: ModelConfig) -> Self {
        Self {
            api_client,
            base_path: OPEN_AI_DEFAULT_BASE_PATH.to_string(),
            organization: None,
            project: None,
            model,
            custom_headers: None,
            supports_streaming: true,
            name: OPEN_AI_PROVIDER_NAME.to_string(),
            custom_models: None,
            skip_canonical_filtering: false,
            cost_tier: CostTier::PaidApi,
        }
    }

    pub fn from_custom_config(
        model: ModelConfig,
        config: DeclarativeProviderConfig,
    ) -> Result<Self> {
        let global_config = crate::config::Config::global();

        let api_key: Option<String> = if config.requires_auth && !config.api_key_env.is_empty() {
            Some(global_config.get_secret::<String>(&config.api_key_env).map_err(|e| {
                use crate::config::ConfigError;
                match e {
                    ConfigError::NotFound(_) => anyhow::anyhow!(
                        "Required API key {} is not set. Configure it via Settings or set the {} environment variable.",
                        config.api_key_env,
                        config.api_key_env
                    ),
                    other => anyhow::anyhow!("Failed to read {}: {}", config.api_key_env, other),
                }
            })?)
        } else {
            None
        };

        let url = url::Url::parse(&config.base_url)
            .map_err(|e| anyhow::anyhow!("Invalid base URL '{}': {}", config.base_url, e))?;

        let host = if let Some(port) = url.port() {
            format!(
                "{}://{}:{}",
                url.scheme(),
                url.host_str().unwrap_or(""),
                port
            )
        } else {
            format!("{}://{}", url.scheme(), url.host_str().unwrap_or(""))
        };
        let base_path = if let Some(ref explicit_path) = config.base_path {
            explicit_path.trim_start_matches('/').to_string()
        } else {
            Self::derive_base_path(url.path())
        };

        let timeout_secs = config.timeout_seconds.unwrap_or(600);

        let auth = match api_key {
            Some(key) if !key.is_empty() => AuthMethod::BearerToken(key),
            _ => AuthMethod::NoAuth,
        };
        let mut api_client =
            ApiClient::with_timeout(host, auth, std::time::Duration::from_secs(timeout_secs))?;

        // Add custom headers if present
        if let Some(headers) = &config.headers {
            let mut header_map = reqwest::header::HeaderMap::new();
            for (key, value) in headers {
                let header_name = reqwest::header::HeaderName::from_bytes(key.as_bytes())?;
                let header_value = reqwest::header::HeaderValue::from_str(value)?;
                header_map.insert(header_name, header_value);
            }
            api_client = api_client.with_headers(header_map)?;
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
            base_path,
            organization: None,
            project: None,
            model,
            custom_headers: config.headers,
            supports_streaming: config.supports_streaming.unwrap_or(true),
            name: config.name.clone(),
            custom_models,
            skip_canonical_filtering: config.skip_canonical_filtering,
            cost_tier: config
                .cost_tier
                .map(Into::into)
                .unwrap_or(CostTier::PaidApi),
        })
    }

    // Derive a base path from the raw URL path
    fn derive_base_path(url_path: &str) -> String {
        let stripped = url_path.trim_start_matches('/');
        let normalized = stripped.trim_end_matches('/');
        if normalized.is_empty() {
            "v1/chat/completions".to_string()
        } else if normalized == "v1" || normalized.ends_with("/v1") {
            format!("{}/chat/completions", normalized)
        } else {
            stripped.to_string()
        }
    }

    fn normalize_base_path(base_path: &str) -> String {
        if let Some(path) = base_path.strip_prefix('/') {
            format!("/{}", path.trim_end_matches('/'))
        } else {
            base_path.trim_end_matches('/').to_string()
        }
    }

    fn is_chat_completions_path(base_path: &str) -> bool {
        let normalized = Self::normalize_base_path(base_path).to_ascii_lowercase();
        normalized.contains("chat/completions")
    }

    fn is_responses_path(base_path: &str) -> bool {
        let normalized = Self::normalize_base_path(base_path).to_ascii_lowercase();
        normalized.ends_with("responses") || normalized.contains("/responses")
    }

    fn is_responses_model(model_name: &str) -> bool {
        let normalized_model = model_name.to_ascii_lowercase();
        (normalized_model.starts_with("gpt-5") && normalized_model.contains("codex"))
            || normalized_model.starts_with("gpt-5.2-pro")
            || normalized_model.starts_with("gpt-5.4")
            || normalized_model.starts_with("gpt-5.6")
            // newer generations take the newest known route (unchanged behaviour for 5.x)
            || crate::providers::utils::gpt_generation(&normalized_model)
                .is_some_and(|(major, _)| major >= 6)
    }

    fn should_use_responses_api(model_name: &str, base_path: &str) -> bool {
        let normalized_base_path = Self::normalize_base_path(base_path);
        let has_custom_base_path = normalized_base_path != OPEN_AI_DEFAULT_BASE_PATH;

        if has_custom_base_path {
            if Self::is_responses_path(&normalized_base_path) {
                return true;
            }
            if Self::is_chat_completions_path(&normalized_base_path) {
                return false;
            }
        }

        Self::is_responses_model(model_name)
    }

    fn should_use_explicit_prompt_cache(
        model_name: &str,
        endpoint_host: Option<&str>,
        use_responses: bool,
    ) -> bool {
        if !use_responses || endpoint_host != Some("api.openai.com") {
            return false;
        }
        crate::providers::utils::gpt_generation(model_name)
            .is_some_and(|(major, minor)| major > 5 || (major == 5 && minor >= 6))
    }

    /// Providers known to reject `max_completion_tokens` and require
    /// the legacy `max_tokens` field instead.
    const PROVIDERS_NEEDING_MAX_TOKENS_REMAP: &[&str] = &[
        "cerebras",
        "custom_deepseek",
        "groq",
        "inception",
        "kimi",
        "lmstudio",
        "mistral",
        "moonshot",
        "ovhcloud",
        "qwen38_split",
    ];

    fn sanitize_request_for_compat(&self, mut payload: serde_json::Value) -> serde_json::Value {
        if !Self::PROVIDERS_NEEDING_MAX_TOKENS_REMAP.contains(&self.name.as_str()) {
            return payload;
        }

        if let Some(obj) = payload.as_object_mut() {
            if let Some(value) = obj.remove("max_completion_tokens") {
                obj.entry("max_tokens").or_insert(value);
            }
        }

        payload
    }

    fn map_base_path(base_path: &str, target: &str, fallback: &str) -> String {
        let normalized = Self::normalize_base_path(base_path);
        if normalized.ends_with(target) || normalized.contains(&format!("/{target}")) {
            return normalized;
        }

        if Self::is_chat_completions_path(&normalized) {
            return normalized.replacen("chat/completions", target, 1);
        }

        if Self::is_responses_path(&normalized) {
            return normalized.replacen("responses", target, 1);
        }

        if normalized.starts_with('/') {
            format!("/{}", fallback.trim_start_matches('/'))
        } else {
            fallback.to_string()
        }
    }

    async fn fetch_models_from_api(&self) -> Result<Vec<String>, ProviderError> {
        let models_path =
            Self::map_base_path(&self.base_path, "models", OPEN_AI_DEFAULT_MODELS_PATH);
        let response = self
            .api_client
            .request(None, &models_path)
            .response_get()
            .await?;

        if response.status() == StatusCode::NOT_FOUND {
            let body = response.text().await.unwrap_or_default();
            return Err(ProviderError::EndpointNotFound(body));
        }

        let json = handle_response_openai_compat(response).await?;
        if let Some(err_obj) = json.get("error") {
            let msg = err_obj
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown error");
            return Err(ProviderError::Authentication(msg.to_string()));
        }

        let data = json.get("data").and_then(|v| v.as_array()).ok_or_else(|| {
            ProviderError::UsageError("Missing data field in JSON response".into())
        })?;
        let mut models: Vec<String> = data
            .iter()
            .filter_map(|m| m.get("id").and_then(|v| v.as_str()).map(str::to_string))
            .collect();
        models.sort();
        Ok(models)
    }
}

/// Pure: whether the configured host is the one the built-in catalogue
/// describes. Unset means the default host.
fn host_is_catalogue_default(host: Option<&str>) -> bool {
    host.is_none_or(|host| host == "https://api.openai.com")
}

impl ProviderDef for OpenAiProvider {
    type Provider = Self;

    fn metadata() -> ProviderMetadata {
        let models = OPEN_AI_KNOWN_MODELS
            .iter()
            .map(|(name, limit)| ModelInfo::new(*name, *limit))
            .collect();
        ProviderMetadata::with_models(
            OPEN_AI_PROVIDER_NAME,
            "OpenAI",
            "GPT-5.6 and other OpenAI models, including OpenAI compatible ones",
            OPEN_AI_DEFAULT_MODEL,
            models,
            OPEN_AI_DOC_URL,
            vec![
                ConfigKey::new("OPENAI_API_KEY", false, true, None, true),
                ConfigKey::new(
                    "OPENAI_HOST",
                    true,
                    false,
                    Some("https://api.openai.com"),
                    false,
                ),
                ConfigKey::new(
                    "OPENAI_BASE_PATH",
                    true,
                    false,
                    Some("v1/chat/completions"),
                    false,
                ),
                ConfigKey::new("OPENAI_ORGANIZATION", false, false, None, false),
                ConfigKey::new("OPENAI_PROJECT", false, false, None, false),
                ConfigKey::new("OPENAI_CUSTOM_HEADERS", false, true, None, false),
                ConfigKey::new("OPENAI_TIMEOUT", false, false, Some("600"), false),
            ],
        )
        .with_setup_steps(vec![
            "Go to https://platform.openai.com and sign up or log in",
            "Navigate to API Keys in the left sidebar",
            "Click 'Create new secret key'",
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

    /// Presence here is this adapter's own evidence check, never a default.
    fn configured_only_by_defaults() -> bool {
        false
    }

    fn inventory_configured() -> bool {
        let config = crate::config::Config::global();
        // If the host is explicitly set to something non-default, trust the user's
        // custom setup (e.g. a local server that doesn't require an API key).
        if let Ok(host) = config.get_param::<String>("OPENAI_HOST") {
            if host != "https://api.openai.com" {
                return true;
            }
        }
        // Standard OpenAI endpoint requires an API key.
        config
            .get_secret::<serde_json::Value>("OPENAI_API_KEY")
            .is_ok()
    }

    fn catalogue_describes_endpoint() -> bool {
        let host = crate::config::Config::global()
            .get_param::<String>("OPENAI_HOST")
            .ok();
        host_is_catalogue_default(host.as_deref())
    }

    fn inventory_identity() -> Result<InventoryIdentityInput> {
        let config = crate::config::Config::global();
        let mut identity =
            InventoryIdentityInput::new(OPEN_AI_PROVIDER_NAME, OPEN_AI_PROVIDER_NAME)
                .with_public(
                    "host",
                    config
                        .get_param::<String>("OPENAI_HOST")
                        .unwrap_or_else(|_| "https://api.openai.com".to_string()),
                )
                .with_public(
                    "base_path",
                    config
                        .get_param::<String>("OPENAI_BASE_PATH")
                        .unwrap_or_else(|_| OPEN_AI_DEFAULT_BASE_PATH.to_string()),
                );

        if let Ok(organization) = config.get_param::<String>("OPENAI_ORGANIZATION") {
            identity = identity.with_public("organization", organization);
        }
        if let Ok(project) = config.get_param::<String>("OPENAI_PROJECT") {
            identity = identity.with_public("project", project);
        }
        if let Some(api_key) = config_secret_value(config, "OPENAI_API_KEY") {
            identity = identity.with_secret("api_key", api_key);
        }
        if let Some(custom_headers) = config_secret_value(config, "OPENAI_CUSTOM_HEADERS") {
            identity = identity.with_secret("custom_headers", custom_headers);
        }

        Ok(identity)
    }
}

#[async_trait]
impl Provider for OpenAiProvider {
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

    fn cost_tier(&self) -> crate::session::CostTier {
        self.cost_tier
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

    fn supports_embeddings(&self) -> bool {
        true
    }

    async fn create_embeddings(
        &self,
        session_id: &str,
        texts: Vec<String>,
    ) -> Result<Vec<Vec<f32>>, ProviderError> {
        EmbeddingCapable::create_embeddings(self, session_id, texts)
            .await
            .map_err(|e| ProviderError::ExecutionError(e.to_string()))
    }

    async fn stream(
        &self,
        model_config: &ModelConfig,
        session_id: &str,
        system: &str,
        messages: &[Message],
        tools: &[Tool],
    ) -> Result<MessageStream, ProviderError> {
        self.stream_parts(
            model_config,
            session_id,
            &SystemPromptParts::all_stable(system.to_string()),
            messages,
            tools,
        )
        .await
    }

    /// Overridden so the turn-volatile tail lands AFTER the conversation instead
    /// of inside the leading system message.
    ///
    /// This impl serves OpenAI itself AND every declarative provider whose
    /// engine is `openai` — DeepSeek among them (see
    /// `config::declarative_providers::register_declarative_provider`). All of
    /// them cache automatically on an exact prompt prefix, so a volatile block
    /// concatenated into the system message evicts the tool schemas and the
    /// whole conversation from that cache every turn. See
    /// `formats::openai::create_request_split`.
    ///
    /// Both branches act on the split: chat/completions via
    /// `formats::openai::create_request_split`, the responses API via
    /// `formats::openai_responses::create_responses_request_split` (a trailing
    /// `system` input item after the conversation).
    async fn stream_split(
        &self,
        model_config: &ModelConfig,
        session_id: &str,
        system: &SystemPromptParts,
        messages: &[Message],
        tools: &[Tool],
    ) -> Result<MessageStream, ProviderError> {
        self.stream_parts(model_config, session_id, system, messages, tools)
            .await
    }
}

impl OpenAiProvider {
    async fn stream_parts(
        &self,
        model_config: &ModelConfig,
        session_id: &str,
        system: &SystemPromptParts,
        messages: &[Message],
        tools: &[Tool],
    ) -> Result<MessageStream, ProviderError> {
        let use_responses =
            Self::should_use_responses_api(&model_config.model_name, &self.base_path);
        tracing::info!(
            model = %model_config.model_name,
            base_path = %self.base_path,
            endpoint = if use_responses { "responses" } else { "chat_completions" },
            "openai endpoint routing"
        );
        if !use_responses && Self::is_responses_model(&model_config.model_name) {
            tracing::warn!(
                model = %model_config.model_name,
                base_path = %self.base_path,
                "responses-preferred model routed to chat/completions — check OPENAI_BASE_PATH"
            );
        }
        if use_responses {
            let use_explicit_prompt_cache = Self::should_use_explicit_prompt_cache(
                &model_config.model_name,
                self.api_client.endpoint_host().as_deref(),
                use_responses,
            );
            let mut payload = create_responses_request_split_with_prompt_cache(
                model_config,
                system,
                messages,
                tools,
                use_explicit_prompt_cache,
            )?;
            payload["stream"] = serde_json::Value::Bool(self.supports_streaming);

            let mut log = RequestLog::start_with_provenance(
                model_config,
                &payload,
                self.api_client.endpoint_host(),
            )?;

            let (response, pacing_ticket) = self
                .with_retry(|| async {
                    let payload_clone = payload.clone();
                    let ticket = super::openai_pacing::admit(&self.name, &payload_clone).await?;
                    let resp = self
                        .api_client
                        .response_post(
                            Some(session_id),
                            &Self::map_base_path(
                                &self.base_path,
                                "responses",
                                OPEN_AI_DEFAULT_RESPONSES_PATH,
                            ),
                            &payload_clone,
                        )
                        .await?;
                    Ok((handle_status_openai_compat(resp).await?, ticket))
                })
                .await
                .inspect_err(|e| {
                    let _ = log.error(e);
                })?;

            if self.supports_streaming {
                let stream = response.bytes_stream().map_err(io::Error::other);

                let stream: MessageStream = Box::pin(try_stream! {
                    let stream_reader = StreamReader::new(stream);
                    let framed = FramedRead::new(stream_reader, LinesCodec::new()).map_err(anyhow::Error::from);

                    let framed = log.observe_stream(framed);
                    // The Responses path used to read this stream with no
                    // liveness bound at all (only the HTTP client's 600 s
                    // whole-request timeout), so a connection that went
                    // quiet froze the turn — and the CLI with it — for ten
                    // minutes. Same first-byte / stall / wall-clock windows
                    // (and env overrides) as the chat-completions consumer.
                    let budget_source = StreamBudget::from_env();
                    let content_chars = Arc::new(AtomicU64::new(0));
                    let framed = with_raw_line_liveness(
                        framed,
                        budget_source.first_byte_window(),
                        budget_source.stall_window(),
                        Arc::clone(&content_chars),
                    );

                    let message_stream = responses_api_to_streaming_message(framed);
                    pin!(message_stream);
                    let mut budget = budget_source;
                    loop {
                        let next = match budget.remaining() {
                            Some(remaining) if !remaining.is_zero() => {
                                tokio::time::timeout(remaining, message_stream.next())
                                    .await
                                    .map_err(|_| budget.wall_clock_error())?
                            }
                            Some(_) => Err(budget.wall_clock_error())?,
                            None => message_stream.next().await,
                        };
                        let Some(message) = next else { break };
                        let (message, usage) = message.map_err(ProviderError::from_stream_failure)?;
                        budget.record(message.as_ref())?;
                        content_chars.store(budget.chars_so_far(), Ordering::Relaxed);
                        log.write(&message, usage.as_ref().map(|f| f.usage).as_ref())?;
                        yield (message, usage);
                    }
                });
                Ok(super::openai_pacing::reconcile_stream(
                    pacing_ticket,
                    stream,
                ))
            } else {
                let json: serde_json::Value = response.json().await.map_err(|e| {
                    ProviderError::RequestFailed(format!("Failed to parse JSON: {}", e))
                })?;

                log.observe_response(&json);
                let responses_api_response: ResponsesApiResponse =
                    serde_json::from_value(json.clone()).map_err(|e| {
                        ProviderError::ExecutionError(format!(
                            "Failed to parse responses API response: {}",
                            e
                        ))
                    })?;

                let message = responses_api_to_message(&responses_api_response)?;
                let usage_data = get_responses_usage(&responses_api_response);
                let usage =
                    super::base::ProviderUsage::new(model_config.model_name.clone(), usage_data)
                        .with_served_model_observed(
                            json.get("model")
                                .and_then(serde_json::Value::as_str)
                                .map(str::to_string),
                        )
                        .with_incomplete_reason(get_responses_incomplete_reason(
                            &responses_api_response,
                        ));

                log.write(
                    &serde_json::to_value(&message).unwrap_or_default(),
                    Some(&usage_data),
                )?;

                Ok(super::openai_pacing::reconcile_stream(
                    pacing_ticket,
                    super::base::stream_from_single_message(message, usage),
                ))
            }
        } else {
            let payload = create_request_split(
                model_config,
                system,
                messages,
                tools,
                &ImageFormat::OpenAi,
                self.supports_streaming,
            )?;
            let payload = self.sanitize_request_for_compat(payload);
            let mut log = RequestLog::start_with_provenance(
                model_config,
                &payload,
                self.api_client.endpoint_host(),
            )?;

            let (response, pacing_ticket) = self
                .with_retry(|| async {
                    let ticket = super::openai_pacing::admit(&self.name, &payload).await?;
                    let resp = self
                        .api_client
                        .response_post(Some(session_id), &self.base_path, &payload)
                        .await?;
                    Ok((handle_status_openai_compat(resp).await?, ticket))
                })
                .await
                .inspect_err(|e| {
                    let _ = log.error(e);
                })?;

            if self.supports_streaming {
                Ok(super::openai_pacing::reconcile_stream(
                    pacing_ticket,
                    stream_openai_compat(response, log, None, None)?,
                ))
            } else {
                let json: serde_json::Value = response.json().await.map_err(|e| {
                    ProviderError::RequestFailed(format!("Failed to parse JSON: {}", e))
                })?;

                log.observe_response(&json);
                let message = response_to_message(&json).map_err(|e| {
                    ProviderError::RequestFailed(format!("Failed to parse message: {}", e))
                })?;

                let usage_data = get_usage(json.get("usage").unwrap_or(&serde_json::Value::Null));
                let usage =
                    super::base::ProviderUsage::new(model_config.model_name.clone(), usage_data)
                        .with_served_model_observed(
                            json.get("model")
                                .and_then(serde_json::Value::as_str)
                                .map(str::to_string),
                        );

                log.write(
                    &serde_json::to_value(&message).unwrap_or_default(),
                    Some(&usage_data),
                )?;

                Ok(super::openai_pacing::reconcile_stream(
                    pacing_ticket,
                    super::base::stream_from_single_message(message, usage),
                ))
            }
        }
    }
}

fn parse_custom_headers(s: String) -> HashMap<String, String> {
    s.split(',')
        .filter_map(|header| {
            let mut parts = header.splitn(2, '=');
            let key = parts.next().map(|s| s.trim().to_string())?;
            let value = parts.next().map(|s| s.trim().to_string())?;
            Some((key, value))
        })
        .collect()
}

#[async_trait]
impl EmbeddingCapable for OpenAiProvider {
    async fn create_embeddings(
        &self,
        session_id: &str,
        texts: Vec<String>,
    ) -> Result<Vec<Vec<f32>>> {
        if texts.is_empty() {
            return Ok(vec![]);
        }

        let embedding_model = std::env::var("GOOSE_EMBEDDING_MODEL")
            .unwrap_or_else(|_| "text-embedding-3-small".to_string());

        let request = EmbeddingRequest {
            input: texts,
            model: embedding_model,
        };

        let response = self
            .with_retry(|| async {
                let request_clone = EmbeddingRequest {
                    input: request.input.clone(),
                    model: request.model.clone(),
                };
                let request_value = serde_json::to_value(request_clone)
                    .map_err(|e| ProviderError::ExecutionError(e.to_string()))?;
                self.api_client
                    .api_post(Some(session_id), "v1/embeddings", &request_value)
                    .await
                    .map_err(|e| ProviderError::ExecutionError(e.to_string()))
            })
            .await?;

        if response.status != StatusCode::OK {
            let error_text = response
                .payload
                .as_ref()
                .and_then(|p| p.as_str())
                .unwrap_or("Unknown error");
            return Err(anyhow::anyhow!("Embedding API error: {}", error_text));
        }

        let embedding_response: EmbeddingResponse = serde_json::from_value(
            response
                .payload
                .ok_or_else(|| anyhow::anyhow!("Empty response body"))?,
        )?;

        Ok(embedding_response
            .data
            .into_iter()
            .map(|d| d.embedding)
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_built_in_catalogue_describes_only_the_default_host() {
        assert!(host_is_catalogue_default(None));
        assert!(host_is_catalogue_default(Some("https://api.openai.com")));
        assert!(!host_is_catalogue_default(Some("http://127.0.0.1:49217")));
        assert!(!host_is_catalogue_default(Some("https://gateway.example")));
    }

    #[test]
    fn known_models_include_the_gpt_6_family() {
        for name in ["gpt-6.1-sol", "gpt-6-sol", "gpt-6-luna", "gpt-6-astra"] {
            assert!(
                OPEN_AI_KNOWN_MODELS.iter().any(|(m, _)| *m == name),
                "{name} missing from OPEN_AI_KNOWN_MODELS"
            );
        }
    }

    #[test]
    fn explicit_prompt_cache_is_limited_to_direct_gpt_56_responses() {
        assert!(OpenAiProvider::should_use_explicit_prompt_cache(
            "gpt-5.6-luna",
            Some("api.openai.com"),
            true,
        ));
        assert!(OpenAiProvider::should_use_explicit_prompt_cache(
            "gpt-6.1-sol",
            Some("api.openai.com"),
            true,
        ));
        assert!(!OpenAiProvider::should_use_explicit_prompt_cache(
            "gpt-5.4-mini",
            Some("api.openai.com"),
            true,
        ));
        assert!(!OpenAiProvider::should_use_explicit_prompt_cache(
            "gpt-5.6-luna",
            Some("proxy.api.openai.com"),
            true,
        ));
        assert!(!OpenAiProvider::should_use_explicit_prompt_cache(
            "gpt-5.6-luna",
            Some("api.openai.com.local"),
            true,
        ));
        assert!(!OpenAiProvider::should_use_explicit_prompt_cache(
            "gpt-5.6-luna",
            Some("api.openai.com"),
            false,
        ));
    }

    fn make_provider(name: &str) -> OpenAiProvider {
        OpenAiProvider {
            api_client: ApiClient::new("http://localhost".to_string(), AuthMethod::NoAuth).unwrap(),
            base_path: "v1/chat/completions".to_string(),
            organization: None,
            project: None,
            model: ModelConfig::new_or_fail("test-model"),
            custom_headers: None,
            supports_streaming: true,
            name: name.to_string(),
            custom_models: None,
            skip_canonical_filtering: false,
            cost_tier: CostTier::PaidApi,
        }
    }

    #[tokio::test]
    async fn openai_physical_posts_and_transport_retries_obey_shared_pacing() {
        use std::sync::{Arc, Mutex};
        use std::time::{Duration, Instant};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let _env = env_lock::lock_env([
            ("PERMAGENT_OPENAI_TPM_BUDGET", Some("1000000")),
            ("PERMAGENT_OPENAI_MIN_INTERVAL_MS", Some("100")),
        ]);
        // Real adapter -> retry closure -> local HTTP server, for both APIs.
        // A provider-named zero retry delay must not bypass physical pacing.
        for responses in [false, true] {
            let server = MockServer::start().await;
            let received = Arc::new(Mutex::new(Vec::new()));
            let stamps = received.clone();
            Mock::given(wiremock::matchers::method("POST"))
                .respond_with(move |_: &wiremock::Request| {
                    let mut stamps = stamps.lock().unwrap();
                    stamps.push(Instant::now());
                    if stamps.len() == 1 {
                        return ResponseTemplate::new(429).insert_header("retry-after", "0")
                            .set_body_json(json!({"error":{"message":"rate limit"}}));
                    }
                    let body = if responses {
                        json!({"id":"resp_test","object":"response","created_at":1,"status":"completed","model":"gpt-5.4-mini","output":[{"type":"message","id":"msg_test","role":"assistant","status":"completed","content":[{"type":"output_text","text":"ok","annotations":[]}]}],"usage":{"input_tokens":10,"output_tokens":1,"total_tokens":11}})
                    } else {
                        json!({"id":"chat_test","object":"chat.completion","created":1,"model":"gpt-4o","choices":[{"index":0,"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],"usage":{"prompt_tokens":10,"completion_tokens":1,"total_tokens":11}})
                    };
                    ResponseTemplate::new(200).set_body_json(body)
                }).mount(&server).await;
            let mut provider = make_provider("openai");
            provider.api_client = ApiClient::new(server.uri(), AuthMethod::NoAuth).unwrap();
            provider.supports_streaming = false;
            provider.model =
                ModelConfig::new_or_fail(if responses { "gpt-5.4-mini" } else { "gpt-4o" });
            provider.model.max_tokens = Some(8192);
            let mut stream = provider
                .stream(
                    &provider.model,
                    "pacing-test",
                    "system",
                    &[Message::user().with_text("hello")],
                    &[],
                )
                .await
                .unwrap();
            while let Some(chunk) = stream.next().await {
                chunk.unwrap();
            }
            let stamps = received.lock().unwrap();
            assert_eq!(stamps.len(), 2);
            assert!(
                stamps[1].duration_since(stamps[0]) >= Duration::from_millis(90),
                "physical retry bypassed the configured100ms spacing"
            );
        }
    }

    #[tokio::test]
    async fn local_503_retry_joins_reserved_attempts_and_authoritative_usage() {
        use sha2::Digest;
        use std::sync::{Arc, Mutex};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let temp = tempfile::tempdir().unwrap();
        let governor_db_path = temp.path().join("governor.sqlite");
        let _env = env_lock::lock_env([
            ("PERMAGENT_PATH_ROOT", Some(temp.path().to_str().unwrap())),
            ("GOOSE_PROVIDER_SKIP_BACKOFF", Some("true")),
            ("PERMAGENT_OPENAI_TPM_BUDGET", Some("1000000")),
            ("PERMAGENT_OPENAI_MIN_INTERVAL_MS", Some("0")),
            (
                "PERMAGENT_SPEND_GOVERNOR_DB",
                Some(governor_db_path.to_str().unwrap()),
            ),
            ("PERMAGENT_SPEND_SCOPE", Some("wiremock-scope")),
            ("PERMAGENT_SPEND_RUN_ID", Some("wiremock-run")),
            ("PERMAGENT_SPEND_RUN_CEILING_USD", Some("5")),
            ("PERMAGENT_SPEND_AGGREGATE_CEILING_USD", Some("5")),
            ("PERMAGENT_SPEND_PROVIDER_CEILINGS_JSON", None),
        ]);
        let _governor_env = crate::cost_router::spend_governor::EnvScopeForTest::enter();
        let manager = Arc::new(crate::session::SessionManager::new(
            temp.path().to_path_buf(),
        ));
        let session = manager
            .create_session(
                temp.path().to_path_buf(),
                "physical attempt join fixture".into(),
                crate::session::SessionType::User,
                crate::config::GooseMode::Auto,
            )
            .await
            .unwrap();
        let task_id = manager.begin_budget_task(&session.id).await.unwrap();
        let reservation = manager
            .reserve_provider_invocation(
                "attempt-join-call",
                &session.id,
                Some(&task_id),
                0.5,
                "2099-01-01T00:00:00Z",
                &crate::cost_router::budget::BudgetConfig::default(),
            )
            .await
            .unwrap();
        let reservation_id = match reservation {
            crate::session::CostReservationOutcome::Granted { reservation_id } => reservation_id,
            other => panic!("test reservation was not granted: {other:?}"),
        };
        let governor = crate::cost_router::spend_governor::SpendGovernor::new(
            crate::cost_router::spend_governor::SpendGovernorConfig::from_env()
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        governor
            .reserve_for_dispatch("attempt-join-call", "openai", "gpt-4o", 0.5, 2)
            .unwrap();

        let server = MockServer::start().await;
        let count = Arc::new(Mutex::new(0usize));
        let count_for_response = Arc::clone(&count);
        Mock::given(wiremock::matchers::method("POST"))
            .respond_with(move |_: &wiremock::Request| {
                let mut count = count_for_response.lock().unwrap();
                *count += 1;
                if *count == 1 {
                    ResponseTemplate::new(503)
                        .insert_header("x-request-id", "req-attempt-1")
                        .set_body_json(json!({"error":{"message":"fixture temporary outage"}}))
                } else {
                    ResponseTemplate::new(200)
                        .insert_header("x-request-id", "req-attempt-2")
                        .set_body_json(json!({
                            "id":"chat_fixture",
                            "object":"chat.completion",
                            "created":1,
                            "model":"gpt-4o-served",
                            "choices":[{"index":0,"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],
                            "usage":{"prompt_tokens":10,"completion_tokens":1,"total_tokens":11}
                        }))
                }
            })
            .mount(&server)
            .await;
        let mut provider = make_provider("openai");
        provider.api_client = ApiClient::new(server.uri(), AuthMethod::NoAuth).unwrap();
        provider.supports_streaming = false;
        provider.model = ModelConfig::new_or_fail("gpt-4o");
        provider.model.max_tokens = Some(128);

        let invocation = crate::agents::reply_parts::ProviderInvocationContext {
            invocation_id: "attempt-join-call".into(),
            provider: "openai".into(),
            model: "gpt-4o".into(),
            cost_tier: CostTier::PaidApi,
            reservation_id: Some(reservation_id.clone()),
            attempts_reserved: Some(2),
            reserved_output_tokens: Some(128),
            provenance: crate::session::session_manager::CallProvenance::default(),
            worker_binding: None,
        };
        let (result, evidence) =
            crate::cost_router::authorized_attempts::with_reservation_attempts_evidence(
                Arc::clone(&manager),
                "attempt-join-call".into(),
                Some(2),
                provider.complete(
                    &provider.model,
                    &session.id,
                    "system",
                    &[Message::user().with_text("hello")],
                    &[],
                ),
            )
            .await;
        assert!(result.is_ok(), "provider call failed: {result:?}");
        assert!(evidence.may_have_unsettled_billable_attempts());
        let (_, usage) = result.unwrap();
        assert_eq!(usage.usage.input_tokens, Some(10));
        assert_eq!(usage.usage.output_tokens, Some(1));
        assert_eq!(
            usage.served_model_observed.as_deref(),
            Some("gpt-4o-served")
        );
        assert_eq!(*count.lock().unwrap(), 2);

        let pool = manager.pool_clone().await.unwrap();
        #[allow(clippy::type_complexity)]
        let attempts: Vec<(
            i64,
            Option<i64>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            String,
        )> = sqlx::query_as(
                "SELECT ordinal, http_status, request_id_hash, requested_model, served_model, endpoint_host, outcome
                 FROM provider_attempts WHERE invocation_id = ? ORDER BY ordinal",
            )
            .bind("attempt-join-call")
            .fetch_all(&pool)
            .await
            .unwrap();
        assert_eq!(attempts.len(), 2);
        assert_eq!(attempts[0].0, 1);
        assert_eq!(attempts[0].1, Some(503));
        let request_id_1 = hex::encode(sha2::Sha256::digest(b"req-attempt-1"));
        let request_id_2 = hex::encode(sha2::Sha256::digest(b"req-attempt-2"));
        assert_eq!(attempts[0].2.as_deref(), Some(request_id_1.as_str()));
        assert_eq!(attempts[0].3.as_deref(), Some("gpt-4o"));
        assert_eq!(attempts[0].4, None);
        assert!(attempts[0]
            .5
            .as_deref()
            .is_some_and(|host| host.contains("127.0.0.1") || host == "localhost"));
        assert_eq!(attempts[0].6, "provider_error");
        assert_eq!(attempts[1].0, 2);
        assert_eq!(attempts[1].1, Some(200));
        assert_eq!(attempts[1].2.as_deref(), Some(request_id_2.as_str()));
        assert_eq!(
            attempts[1].4, None,
            "served model is not inferred from requested model"
        );
        assert_eq!(attempts[1].5, attempts[0].5);
        assert_eq!(attempts[1].6, "returned");
        let reservation_join: Option<(String, String)> = sqlx::query_as(
            "SELECT r.invocation_id, r.reservation_id FROM cost_reservations r
             WHERE r.invocation_id = ?",
        )
        .bind("attempt-join-call")
        .fetch_optional(&pool)
        .await
        .unwrap();
        assert_eq!(
            reservation_join.as_ref().map(|row| row.0.as_str()),
            Some("attempt-join-call")
        );
        assert_eq!(
            reservation_join.as_ref().map(|row| row.1.as_str()),
            Some(reservation_id.as_str())
        );

        crate::agents::reply_parts::record_provider_usage(
            Arc::clone(&manager),
            &session.id,
            None,
            &usage,
            false,
            Some(&invocation),
            None,
            crate::session::session_manager::CallOutcome::default(),
            evidence.may_have_unsettled_billable_attempts(),
        )
        .await
        .unwrap();
        let ledger: (String, i64, i64, i64) = sqlx::query_as(
            "SELECT call_id, input_tokens, output_tokens, is_estimated FROM cost_ledger
             WHERE call_id = ?",
        )
        .bind("attempt-join-call")
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(ledger, ("attempt-join-call".into(), 10, 1, 0));
        let ledger_model: String =
            sqlx::query_scalar("SELECT model FROM cost_ledger WHERE call_id = ?")
                .bind("attempt-join-call")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            ledger_model, "gpt-4o",
            "billing remains keyed to requested model"
        );
        let served_rows: Vec<(i64, String, Option<String>)> = sqlx::query_as(
            "SELECT ordinal, outcome, served_model FROM provider_attempts
             WHERE invocation_id = ? ORDER BY ordinal",
        )
        .bind("attempt-join-call")
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(served_rows[0], (1, "provider_error".into(), None));
        assert_eq!(
            served_rows[1],
            (2, "returned".into(), Some("gpt-4o-served".into()))
        );
        assert!(!manager
            .record_provider_attempt_served_model(
                "attempt-join-call",
                "wrong-provider",
                "gpt-4o",
                "forged-model",
            )
            .await
            .unwrap());
        assert!(!manager
            .record_provider_attempt_served_model(
                "unrelated-invocation",
                "openai",
                "gpt-4o",
                "forged-model",
            )
            .await
            .unwrap());
        assert!(!manager
            .record_provider_attempt_served_model(
                "attempt-join-call",
                "openai",
                "different-requested-model",
                "forged-model",
            )
            .await
            .unwrap());
        let late_reservation = manager
            .reserve_provider_invocation(
                "attempt-latest-failure",
                &session.id,
                Some(&task_id),
                0.5,
                "2099-01-01T00:00:00Z",
                &crate::cost_router::budget::BudgetConfig::default(),
            )
            .await
            .unwrap();
        let crate::session::CostReservationOutcome::Granted { .. } = late_reservation else {
            panic!("late-failure test reservation not granted: {late_reservation:?}");
        };
        let late_invocation = "attempt-latest-failure";
        let first = manager
            .begin_provider_attempt(late_invocation, "openai")
            .await
            .unwrap();
        manager
            .record_provider_attempt_response(
                late_invocation,
                first,
                Some("127.0.0.1"),
                Some("gpt-4o"),
                200,
                None,
            )
            .await
            .unwrap();
        manager
            .finish_provider_attempt(late_invocation, first, true)
            .await
            .unwrap();
        let second = manager
            .begin_provider_attempt(late_invocation, "openai")
            .await
            .unwrap();
        manager
            .record_provider_attempt_response(
                late_invocation,
                second,
                Some("127.0.0.1"),
                Some("gpt-4o"),
                503,
                None,
            )
            .await
            .unwrap();
        manager
            .finish_provider_attempt(late_invocation, second, false)
            .await
            .unwrap();
        let _third = manager
            .begin_provider_attempt(late_invocation, "openai")
            .await
            .unwrap();
        assert!(!manager
            .record_provider_attempt_served_model(
                late_invocation,
                "openai",
                "gpt-4o",
                "gpt-4o-served",
            )
            .await
            .unwrap());
        let late_rows: Vec<(i64, String, Option<i64>, Option<String>)> = sqlx::query_as(
            "SELECT ordinal, outcome, http_status, served_model FROM provider_attempts
             WHERE invocation_id = ? ORDER BY ordinal",
        )
        .bind(late_invocation)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            late_rows,
            vec![
                (1, "returned".into(), Some(200), None),
                (2, "provider_error".into(), Some(503), None),
                (3, "started".into(), None, None),
            ]
        );
        let ambiguous_invocation = "attempt-two-successes";
        let ambiguous_reservation = manager
            .reserve_provider_invocation(
                ambiguous_invocation,
                &session.id,
                Some(&task_id),
                0.5,
                "2099-01-01T00:00:00Z",
                &crate::cost_router::budget::BudgetConfig::default(),
            )
            .await
            .unwrap();
        assert!(matches!(
            ambiguous_reservation,
            crate::session::CostReservationOutcome::Granted { .. }
        ));
        for _ in 0..2 {
            let ordinal = manager
                .begin_provider_attempt(ambiguous_invocation, "openai")
                .await
                .unwrap();
            manager
                .record_provider_attempt_response(
                    ambiguous_invocation,
                    ordinal,
                    Some("127.0.0.1"),
                    Some("gpt-4o"),
                    200,
                    None,
                )
                .await
                .unwrap();
            manager
                .finish_provider_attempt(ambiguous_invocation, ordinal, true)
                .await
                .unwrap();
        }
        assert!(!manager
            .record_provider_attempt_served_model(
                ambiguous_invocation,
                "openai",
                "gpt-4o",
                "gpt-4o-served",
            )
            .await
            .unwrap());
        let ambiguous_rows: Vec<Option<String>> = sqlx::query_scalar(
            "SELECT served_model FROM provider_attempts WHERE invocation_id = ? ORDER BY ordinal",
        )
        .bind(ambiguous_invocation)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(ambiguous_rows, vec![None, None]);

        let liability: (String, f64, Option<f64>) =
            rusqlite::Connection::open(temp.path().join("governor.sqlite"))
                .unwrap()
                .query_row(
                    "SELECT state, held_usd, settled_usd FROM spend_governor_invocations
             WHERE invocation_id = ?1",
                    ["attempt-join-call"],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .unwrap();
        assert_eq!(
            liability.0, "unknown",
            "503 retry leaves prior billing unresolved"
        );
        assert!(liability.1 >= 0.5);
        assert_eq!(liability.2, None);
    }

    #[test]
    fn sanitize_remaps_max_completion_tokens_for_compat_provider() {
        let provider = make_provider("mistral");
        let payload = json!({
            "model": "mistral-medium-latest",
            "messages": [],
            "max_completion_tokens": 16384
        });

        let result = provider.sanitize_request_for_compat(payload);
        let obj = result.as_object().unwrap();

        assert!(!obj.contains_key("max_completion_tokens"));
        assert_eq!(obj.get("max_tokens").unwrap(), &json!(16384));
    }

    #[test]
    fn sanitize_preserves_existing_max_tokens_for_compat_provider() {
        let provider = make_provider("mistral");
        let payload = json!({
            "model": "mistral-medium-latest",
            "messages": [],
            "max_tokens": 4096,
            "max_completion_tokens": 16384
        });

        let result = provider.sanitize_request_for_compat(payload);
        let obj = result.as_object().unwrap();

        assert!(!obj.contains_key("max_completion_tokens"));
        assert_eq!(obj.get("max_tokens").unwrap(), &json!(4096));
    }

    #[test]
    fn sanitize_noop_for_native_openai_provider() {
        let provider = make_provider("openai");
        let payload = json!({
            "model": "o3",
            "messages": [],
            "max_completion_tokens": 16384
        });

        let result = provider.sanitize_request_for_compat(payload);
        let obj = result.as_object().unwrap();

        assert!(obj.contains_key("max_completion_tokens"));
        assert!(!obj.contains_key("max_tokens"));
    }

    #[test]
    fn sanitize_noop_for_unknown_provider() {
        let provider = make_provider("some_future_provider");
        let payload = json!({
            "model": "future-model",
            "messages": [],
            "max_completion_tokens": 16384
        });

        let result = provider.sanitize_request_for_compat(payload);
        let obj = result.as_object().unwrap();

        assert!(obj.contains_key("max_completion_tokens"));
        assert!(!obj.contains_key("max_tokens"));
    }

    #[test]
    fn sanitize_no_token_params() {
        let provider = make_provider("groq");
        let payload = json!({
            "model": "llama-3.3-70b-versatile",
            "messages": []
        });

        let result = provider.sanitize_request_for_compat(payload.clone());
        assert_eq!(result, payload);
    }

    #[test]
    fn declarative_provider_without_cost_tier_defaults_to_paid_api() {
        let config: DeclarativeProviderConfig = serde_json::from_value(json!({
            "name": "custom_openai",
            "engine": "openai",
            "display_name": "Custom OpenAI",
            "api_key_env": "",
            "base_url": "http://localhost:1234/v1/chat/completions",
            "models": [],
            "requires_auth": false
        }))
        .expect("fixture should parse");
        let provider =
            OpenAiProvider::from_custom_config(ModelConfig::new_or_fail("test-model"), config)
                .expect("provider should construct");
        assert_eq!(provider.cost_tier(), CostTier::PaidApi);
    }

    #[test]
    fn declarative_provider_uses_configured_local_free_cost_tier() {
        let config: DeclarativeProviderConfig = serde_json::from_value(json!({
            "name": "custom_openai",
            "engine": "openai",
            "display_name": "Custom OpenAI",
            "api_key_env": "",
            "base_url": "http://localhost:1234/v1/chat/completions",
            "models": [],
            "requires_auth": false,
            "cost_tier": "local_free"
        }))
        .expect("fixture should parse");
        let provider =
            OpenAiProvider::from_custom_config(ModelConfig::new_or_fail("test-model"), config)
                .expect("provider should construct");
        assert_eq!(provider.cost_tier(), CostTier::LocalFree);
    }

    #[test]
    fn gpt_5_2_codex_uses_responses_when_base_path_is_default() {
        assert!(OpenAiProvider::should_use_responses_api(
            "gpt-5.2-codex",
            "v1/chat/completions"
        ));
    }

    #[test]
    fn gpt_5_2_pro_uses_responses_when_base_path_is_default() {
        assert!(OpenAiProvider::should_use_responses_api(
            "gpt-5.2-pro",
            "v1/chat/completions"
        ));
    }

    #[test]
    fn gpt_5_2_pro_with_date_uses_responses() {
        assert!(OpenAiProvider::should_use_responses_api(
            "gpt-5.2-pro-2025-12-11",
            "v1/chat/completions"
        ));
    }

    #[test]
    fn explicit_chat_path_forces_chat_completions() {
        assert!(!OpenAiProvider::should_use_responses_api(
            "gpt-5.2-codex",
            "openai/v1/chat/completions"
        ));
    }

    #[test]
    fn gpt_5_4_uses_responses_when_base_path_is_default() {
        assert!(OpenAiProvider::should_use_responses_api(
            "gpt-5.4",
            "v1/chat/completions"
        ));
    }

    #[test]
    fn gpt_5_4_with_date_uses_responses() {
        assert!(OpenAiProvider::should_use_responses_api(
            "gpt-5.4-2026-03-01",
            "v1/chat/completions"
        ));
    }

    #[test]
    fn gpt_5_6_terra_uses_responses_when_base_path_is_default() {
        assert!(OpenAiProvider::should_use_responses_api(
            "gpt-5.6-terra",
            "v1/chat/completions"
        ));
    }

    #[test]
    fn gpt_4o_does_not_use_responses() {
        assert!(!OpenAiProvider::should_use_responses_api(
            "gpt-4o",
            "v1/chat/completions"
        ));
    }

    #[test]
    fn custom_chat_path_maps_to_responses_path() {
        let responses_path = OpenAiProvider::map_base_path(
            "openai/v1/chat/completions",
            "responses",
            "v1/responses",
        );
        assert_eq!(responses_path, "openai/v1/responses");
    }

    #[test]
    fn responses_path_maps_to_models_path() {
        let models_path =
            OpenAiProvider::map_base_path("openai/v1/responses", "models", "v1/models");
        assert_eq!(models_path, "openai/v1/models");
    }

    #[test]
    fn unknown_path_falls_back_to_default_models_path() {
        let models_path = OpenAiProvider::map_base_path("custom/path", "models", "v1/models");
        assert_eq!(models_path, "v1/models");
    }

    #[test]
    fn absolute_chat_path_maps_to_absolute_responses_path() {
        let responses_path =
            OpenAiProvider::map_base_path("/v1/chat/completions", "responses", "v1/responses");
        assert_eq!(responses_path, "/v1/responses");
    }

    #[test]
    fn unknown_absolute_path_falls_back_to_absolute_models_path() {
        let models_path = OpenAiProvider::map_base_path("/custom/path", "models", "v1/models");
        assert_eq!(models_path, "/v1/models");
    }

    #[test]
    fn derive_base_path_empty_path_gives_default_endpoint() {
        assert_eq!(OpenAiProvider::derive_base_path("/"), "v1/chat/completions");
    }

    #[test]
    fn derive_base_path_bare_v1_gives_chat_completions() {
        assert_eq!(
            OpenAiProvider::derive_base_path("/v1"),
            "v1/chat/completions"
        );
    }

    #[test]
    fn derive_base_path_v1_with_trailing_slash() {
        assert_eq!(
            OpenAiProvider::derive_base_path("/v1/"),
            "v1/chat/completions"
        );
    }

    #[test]
    fn derive_base_path_prefixed_v1_appends_chat_completions() {
        assert_eq!(
            OpenAiProvider::derive_base_path("/zen/go/v1"),
            "zen/go/v1/chat/completions"
        );
    }

    #[test]
    fn derive_base_path_prefixed_v1_with_trailing_slash() {
        assert_eq!(
            OpenAiProvider::derive_base_path("/zen/go/v1/"),
            "zen/go/v1/chat/completions"
        );
    }

    #[test]
    fn derive_base_path_full_chat_completions_url_unchanged() {
        assert_eq!(
            OpenAiProvider::derive_base_path("/openai/v1/chat/completions"),
            "openai/v1/chat/completions"
        );
    }

    #[test]
    fn derive_base_path_non_v1_prefix_unchanged() {
        assert_eq!(OpenAiProvider::derive_base_path("/anthropic"), "anthropic");
    }
}
