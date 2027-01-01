//! Declarative (JSON) model providers.
//!
//! Two sources, both registered by [`register_declarative_providers`]:
//! - **bundled** providers, compiled in from `src/providers/declarative/*.json`
//!   ([`ProviderType::Declarative`]): public endpoints and generic local
//!   runtimes only. No personal host, port, script or machine layout ships
//!   here;
//! - **user** providers, one `<name>.json` per provider in
//!   [`custom_providers_dir`], i.e. `<config dir>/custom_providers/`
//!   (`~/.permagent/custom_providers/`, or
//!   `$PERMAGENT_PATH_ROOT/custom_providers/` when that is set)
//!   ([`ProviderType::Custom`]).
//!
//! ## Split inference
//!
//! A *split-inference* provider serves ONE model whose layers are spread
//! across several machines (for example a llama-server split) behind one
//! OpenAI-compatible endpoint. It is an ordinary declarative provider:
//! `engine: openai`, a self-hosted `cost_tier`, `requires_auth: false`, and its
//! endpoint in an `env_vars` entry. Nothing about the kind is personal or
//! vendor-specific, so it is first-class here, but no concrete split ships as a
//! default: `src/providers/declarative_examples/` holds an example to copy into
//! the user directory.
//!
//! Direction, not implemented: pooled split inference among verified users or
//! agents would extend this kind from one endpoint to N peers serving the same
//! model (a peer list with per-peer identity and verification, and a routing
//! policy over it), without changing what a single-endpoint split means today.

use crate::config::paths::Paths;
use crate::config::Config;
use crate::providers::anthropic::AnthropicProvider;
use crate::providers::base::{ModelInfo, ProviderType};
use crate::providers::inventory::declarative_inventory_identity;
use crate::providers::ollama::OllamaProvider;
use crate::providers::openai::OpenAiProvider;
use anyhow::Result;
use include_dir::{include_dir, Dir};
use once_cell::sync::Lazy;
use serde::{Deserialize, Deserializer, Serialize};
use url::Url;

/// Deserialize an optional string, treating empty/whitespace-only values as None.
fn deserialize_non_empty_string<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let opt: Option<String> = Option::deserialize(deserializer)?;
    Ok(opt.filter(|s| !s.trim().is_empty()))
}
use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;
use utoipa::ToSchema;

static FIXED_PROVIDERS: Dir = include_dir!("$CARGO_MANIFEST_DIR/src/providers/declarative");

pub fn custom_providers_dir() -> std::path::PathBuf {
    Paths::config_dir().join("custom_providers")
}

/// Persist one declarative provider file and invalidate routing only when the
/// durable definition actually changes. The caller refreshes the live registry
/// after this write; invalidating here also covers CLI and future non-HTTP
/// callers that share the config mutation API.
fn write_custom_provider_file(path: &Path, contents: &str) -> Result<bool> {
    match std::fs::read_to_string(path) {
        Ok(existing) if existing == contents => return Ok(false),
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    std::fs::write(path, contents)?;
    crate::providers::canonical::published_prices::clear_pricing_identity_cache();
    crate::cost_router::invalidate_derived_role_map();
    Ok(true)
}

/// Remove a declarative provider file and invalidate only after a real removal.
fn remove_custom_provider_file(path: &Path) -> Result<bool> {
    match std::fs::remove_file(path) {
        Ok(()) => {
            crate::providers::canonical::published_prices::clear_pricing_identity_cache();
            crate::cost_router::invalidate_derived_role_map();
            Ok(true)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum ProviderEngine {
    OpenAI,
    Ollama,
    Anthropic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DeclarativeCostTier {
    LocalFree,
    Subscription,
    PaidApi,
}

impl From<DeclarativeCostTier> for crate::session::CostTier {
    fn from(value: DeclarativeCostTier) -> Self {
        match value {
            DeclarativeCostTier::LocalFree => crate::session::CostTier::LocalFree,
            DeclarativeCostTier::Subscription => crate::session::CostTier::Subscription,
            DeclarativeCostTier::PaidApi => crate::session::CostTier::PaidApi,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ProviderBillingOverride {
    pub endpoint: String,
    pub cost_tier: DeclarativeCostTier,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct EnvVarConfig {
    pub name: String,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub secret: bool,
    /// When true, the field is shown prominently in the UI (not collapsed).
    /// Defaults to the value of `required` if not specified.
    pub primary: Option<bool>,
    pub description: Option<String>,
    pub default: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DeclarativeProviderConfig {
    pub name: String,
    pub engine: ProviderEngine,
    pub display_name: String,
    pub description: Option<String>,
    #[serde(default)]
    pub api_key_env: String,
    pub base_url: String,
    pub models: Vec<ModelInfo>,
    pub headers: Option<HashMap<String, String>>,
    pub timeout_seconds: Option<u64>,
    pub supports_streaming: Option<bool>,
    #[serde(default = "default_requires_auth")]
    pub requires_auth: bool,
    #[serde(default)]
    pub catalog_provider_id: Option<String>,
    #[serde(default)]
    pub base_path: Option<String>,
    #[serde(default)]
    pub env_vars: Option<Vec<EnvVarConfig>>,
    /// Include this provider in automatic model discovery (the daemon's
    /// `model_discovery` loop, `POST /config/models/refresh`, and the inventory
    /// refresh the UI uses). `None` means true: every declarative engine
    /// (OpenAI, Anthropic, Ollama) can list its models. `Some(false)` opts out,
    /// and the provider keeps only its static `models` list.
    #[serde(default)]
    pub dynamic_models: Option<bool>,
    #[serde(default)]
    pub cost_tier: Option<DeclarativeCostTier>,
    #[serde(default)]
    pub skip_canonical_filtering: bool,
    #[serde(default, deserialize_with = "deserialize_non_empty_string")]
    pub fast_model: Option<String>,
}

fn default_requires_auth() -> bool {
    true
}

impl DeclarativeProviderConfig {
    pub fn id(&self) -> &str {
        &self.name
    }

    pub fn display_name(&self) -> &str {
        &self.display_name
    }

    pub fn models(&self) -> &[ModelInfo] {
        &self.models
    }
}

/// Expand `${VAR_NAME}` placeholders in a template string using the given env var configs.
/// Resolves values via Config (secret if `secret`, param otherwise), falls back to `default`.
/// Returns an error if a `required` var is missing.
pub fn expand_env_vars(template: &str, env_vars: &[EnvVarConfig]) -> Result<String> {
    let config = Config::global();
    let mut result = template.to_string();
    for var in env_vars {
        let placeholder = format!("${{{}}}", var.name);
        if !result.contains(&placeholder) {
            continue;
        }
        let value = if var.secret {
            config.get_secret::<String>(&var.name).ok()
        } else {
            config.get_param::<String>(&var.name).ok()
        };
        let value = match value {
            Some(v) => v,
            None => match &var.default {
                Some(d) => d.clone(),
                None if var.required => {
                    return Err(anyhow::anyhow!(
                        "Required environment variable {} is not set",
                        var.name
                    ));
                }
                None => continue,
            },
        };
        result = result.replace(&placeholder, &value);
    }
    Ok(result)
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct LoadedProvider {
    pub config: DeclarativeProviderConfig,
    pub is_editable: bool,
}

static ID_GENERATION_LOCK: Lazy<Mutex<()>> = Lazy::new(|| Mutex::new(()));

pub fn generate_id(display_name: &str) -> String {
    let _guard = ID_GENERATION_LOCK.lock().unwrap();

    let normalized = display_name.to_lowercase().replace(' ', "_");
    let base_id = format!("custom_{}", normalized);

    let custom_dir = custom_providers_dir();
    let mut candidate_id = base_id.clone();
    let mut counter = 1;

    while custom_dir.join(format!("{}.json", candidate_id)).exists() {
        candidate_id = format!("{}_{}", base_id, counter);
        counter += 1;
    }

    candidate_id
}

pub fn generate_api_key_name(id: &str) -> String {
    format!("{}_API_KEY", id.to_uppercase())
}

#[derive(Debug, Clone)]
pub struct CreateCustomProviderParams {
    pub engine: String,
    pub display_name: String,
    pub api_url: String,
    pub api_key: String,
    pub models: Vec<String>,
    pub supports_streaming: Option<bool>,
    pub headers: Option<HashMap<String, String>>,
    pub requires_auth: bool,
    pub catalog_provider_id: Option<String>,
    pub base_path: Option<String>,
}

#[derive(Debug, Clone)]
pub struct UpdateCustomProviderParams {
    pub id: String,
    pub engine: String,
    pub display_name: String,
    pub api_url: String,
    pub api_key: String,
    pub models: Vec<String>,
    pub supports_streaming: Option<bool>,
    pub headers: Option<HashMap<String, String>>,
    pub requires_auth: bool,
    pub catalog_provider_id: Option<String>,
    pub base_path: Option<String>,
}

/// Validate billing choices entered through the custom-provider API.
/// Local-free is an explicit owner declaration; endpoint locality never
/// changes a provider's billing tier automatically. The declaration is
/// accepted only for an OpenAI-compatible HTTP(S) endpoint. Network locality
/// remains independently classified by the provider adapter contract.
pub fn validate_custom_provider_cost_tier(
    engine: &str,
    endpoint: &str,
    cost_tier: Option<DeclarativeCostTier>,
) -> Result<(), String> {
    let Some(tier) = cost_tier else {
        return Ok(());
    };
    if engine != "openai_compatible" {
        return Err(
            "Billing tier selection is supported only for OpenAI-compatible providers.".into(),
        );
    }
    if tier != DeclarativeCostTier::LocalFree {
        return Ok(());
    }
    let parsed = Url::parse(endpoint.trim())
        .map_err(|_| "Self-hosted billing requires a valid endpoint URL.".to_string())?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err(
            "Self-hosted billing requires an HTTP or HTTPS endpoint URL with a host.".into(),
        );
    }
    Ok(())
}

pub fn create_custom_provider(
    params: CreateCustomProviderParams,
) -> Result<DeclarativeProviderConfig> {
    create_custom_provider_with_cost_tier(params, None)
}

pub fn create_custom_provider_with_cost_tier(
    params: CreateCustomProviderParams,
    cost_tier: Option<DeclarativeCostTier>,
) -> Result<DeclarativeProviderConfig> {
    validate_custom_provider_cost_tier(&params.engine, &params.api_url, cost_tier)
        .map_err(anyhow::Error::msg)?;
    let id = generate_id(&params.display_name);

    let api_key_env = if params.requires_auth {
        let api_key_name = generate_api_key_name(&id);
        let config = Config::global();
        config.set_secret(&api_key_name, &params.api_key)?;
        api_key_name
    } else {
        String::new()
    };

    let model_infos: Vec<ModelInfo> = params
        .models
        .into_iter()
        .map(|name| ModelInfo::new(name, 128000))
        .collect();

    let provider_config = DeclarativeProviderConfig {
        name: id.clone(),
        engine: match params.engine.as_str() {
            "openai_compatible" => ProviderEngine::OpenAI,
            "anthropic_compatible" => ProviderEngine::Anthropic,
            "ollama_compatible" => ProviderEngine::Ollama,
            _ => return Err(anyhow::anyhow!("Invalid provider type: {}", params.engine)),
        },
        display_name: params.display_name.clone(),
        description: Some(format!("Custom {} provider", params.display_name)),
        api_key_env,
        base_url: params.api_url,
        models: model_infos,
        headers: params.headers,
        timeout_seconds: None,
        supports_streaming: params.supports_streaming,
        requires_auth: params.requires_auth,
        catalog_provider_id: params.catalog_provider_id,
        base_path: params.base_path,
        env_vars: None,
        dynamic_models: None,
        cost_tier,
        skip_canonical_filtering: false,
        fast_model: None,
    };

    let custom_providers_dir = custom_providers_dir();
    std::fs::create_dir_all(&custom_providers_dir)?;

    let json_content = serde_json::to_string_pretty(&provider_config)?;
    let file_path = custom_providers_dir.join(format!("{}.json", id));
    write_custom_provider_file(&file_path, &json_content)?;

    Ok(provider_config)
}

pub fn update_custom_provider(params: UpdateCustomProviderParams) -> Result<()> {
    update_custom_provider_with_cost_tier(params, None)
}

pub fn update_custom_provider_with_cost_tier(
    params: UpdateCustomProviderParams,
    requested_cost_tier: Option<DeclarativeCostTier>,
) -> Result<()> {
    let loaded_provider = load_provider(&params.id)?;
    let existing_config = loaded_provider.config;
    let editable = loaded_provider.is_editable;
    let cost_tier = requested_cost_tier.or(existing_config.cost_tier);
    validate_custom_provider_cost_tier(&params.engine, &params.api_url, cost_tier)
        .map_err(anyhow::Error::msg)?;

    let config = Config::global();

    let api_key_env = if params.requires_auth {
        let api_key_name = if existing_config.api_key_env.is_empty() {
            generate_api_key_name(&params.id)
        } else {
            existing_config.api_key_env.clone()
        };
        if !params.api_key.is_empty() {
            config.set_secret(&api_key_name, &params.api_key)?;
        }
        api_key_name
    } else {
        String::new()
    };

    if editable {
        let model_infos: Vec<ModelInfo> = params
            .models
            .into_iter()
            .map(|name| ModelInfo::new(name, 128000))
            .collect();

        let updated_config = DeclarativeProviderConfig {
            name: params.id.clone(),
            engine: match params.engine.as_str() {
                "openai_compatible" => ProviderEngine::OpenAI,
                "anthropic_compatible" => ProviderEngine::Anthropic,
                "ollama_compatible" => ProviderEngine::Ollama,
                _ => return Err(anyhow::anyhow!("Invalid provider type: {}", params.engine)),
            },
            display_name: params.display_name,
            description: existing_config.description,
            api_key_env,
            base_url: params.api_url,
            models: model_infos,
            headers: match params.headers {
                Some(h) if h.is_empty() => None,
                Some(h) => Some(h),
                None => existing_config.headers,
            },
            timeout_seconds: existing_config.timeout_seconds,
            supports_streaming: params.supports_streaming,
            requires_auth: params.requires_auth,
            catalog_provider_id: params.catalog_provider_id,
            base_path: params.base_path,
            env_vars: existing_config.env_vars,
            dynamic_models: existing_config.dynamic_models,
            cost_tier,
            skip_canonical_filtering: existing_config.skip_canonical_filtering,
            fast_model: existing_config.fast_model.clone(),
        };

        let file_path = custom_providers_dir().join(format!("{}.json", updated_config.name));
        let json_content = serde_json::to_string_pretty(&updated_config)?;
        write_custom_provider_file(&file_path, &json_content)?;
    }
    Ok(())
}

pub fn remove_custom_provider(id: &str) -> Result<()> {
    let config = Config::global();
    let api_key_name = generate_api_key_name(id);
    let _ = config.delete_secret(&api_key_name);

    let custom_providers_dir = custom_providers_dir();
    let file_path = custom_providers_dir.join(format!("{}.json", id));

    remove_custom_provider_file(&file_path)?;

    Ok(())
}

pub fn load_provider(id: &str) -> Result<LoadedProvider> {
    let custom_file_path = custom_providers_dir().join(format!("{}.json", id));

    if custom_file_path.exists() {
        let content = std::fs::read_to_string(&custom_file_path)?;
        let config: DeclarativeProviderConfig = serde_json::from_str(&content)?;
        return Ok(LoadedProvider {
            config,
            is_editable: true,
        });
    }

    for file in FIXED_PROVIDERS.files() {
        if file.path().extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }

        let content = file
            .contents_utf8()
            .ok_or_else(|| anyhow::anyhow!("Failed to read file as UTF-8: {:?}", file.path()))?;

        let config: DeclarativeProviderConfig = match serde_json::from_str(content) {
            Ok(config) => config,
            Err(_) => continue,
        };
        if config.name == id {
            return Ok(LoadedProvider {
                config,
                is_editable: false,
            });
        }
    }

    Err(anyhow::anyhow!("Provider not found: {}", id))
}
pub fn load_custom_providers(dir: &Path) -> Result<Vec<DeclarativeProviderConfig>> {
    if !dir.exists() {
        return Ok(Vec::new());
    }

    std::fs::read_dir(dir)?
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            (path.extension()? == "json").then_some(path)
        })
        .map(|path| {
            let content = std::fs::read_to_string(&path)?;
            serde_json::from_str(&content)
                .map_err(|e| anyhow::anyhow!("Failed to parse {}: {}", path.display(), e))
        })
        .collect()
}

fn load_fixed_providers() -> Result<Vec<DeclarativeProviderConfig>> {
    let mut res = Vec::new();
    for file in FIXED_PROVIDERS.files() {
        if file.path().extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }

        let content = file
            .contents_utf8()
            .ok_or_else(|| anyhow::anyhow!("Failed to read file as UTF-8: {:?}", file.path()))?;

        match serde_json::from_str(content) {
            Ok(config) => res.push(config),
            Err(e) => {
                tracing::warn!(
                    "Skipping invalid declarative provider {:?}: {}",
                    file.path(),
                    e
                );
            }
        }
    }

    Ok(res)
}

/// Enumerate ALL declarative provider configs — the bundled fixed providers plus
/// any operator-defined custom providers — WITHOUT registering or instantiating
/// them.
///
/// This is the data-driven surface the cost-router's cheap ladder walks to
/// discover configured, priced cheap-cloud providers (see
/// [`crate::cost_router::cheap`]): each config carries the provider id
/// ([`DeclarativeProviderConfig::name`]), the `api_key_env` that activates it,
/// and the [`DeclarativeProviderConfig::models`] it serves. Adding a new priced
/// provider is a matter of dropping a JSON here — it then auto-appears to the
/// router, no code change. Best-effort: a missing custom dir or an unreadable
/// file yields fewer entries, never an error.
pub fn all_declarative_provider_configs() -> Vec<DeclarativeProviderConfig> {
    let mut out = load_fixed_providers().unwrap_or_default();
    out.extend(load_custom_providers(&custom_providers_dir()).unwrap_or_default());
    out
}

pub fn register_declarative_providers(
    registry: &mut crate::providers::provider_registry::ProviderRegistry,
) -> Result<()> {
    let dir = custom_providers_dir();
    let custom_providers = load_custom_providers(&dir)?;
    let fixed_providers = load_fixed_providers()?;
    for config in fixed_providers {
        register_declarative_provider(registry, config, ProviderType::Declarative);
    }

    for config in custom_providers {
        register_declarative_provider(registry, config, ProviderType::Custom);
    }

    Ok(())
}

/// Resolve `${VAR}` placeholders in the config's `base_url` and apply
/// runtime overrides from env_vars. Called lazily (at provider instantiation)
/// so values configured through the UI after startup are picked up.
fn resolve_config(config: &mut DeclarativeProviderConfig) -> Result<()> {
    let overrides = crate::config::provider_billing_overrides();
    resolve_config_with_overrides(config, &overrides)
}

fn resolve_config_with_overrides(
    config: &mut DeclarativeProviderConfig,
    overrides: &HashMap<String, ProviderBillingOverride>,
) -> Result<()> {
    if let Some(ref env_vars) = config.env_vars {
        config.base_url = expand_env_vars(&config.base_url, env_vars)?;

        // Check for streaming override via env_vars.
        // Config/env may store the value as a string ("true") or a native bool,
        // so try String first, then fall back to bool.
        let global_config = Config::global();
        for var in env_vars {
            if var.name.ends_with("_STREAMING") {
                let val: Option<bool> = global_config
                    .get_param::<String>(&var.name)
                    .ok()
                    .map(|s| s.to_lowercase() == "true")
                    .or_else(|| global_config.get_param::<bool>(&var.name).ok())
                    .or_else(|| var.default.as_deref().map(|d| d.to_lowercase() == "true"));
                if let Some(v) = val {
                    config.supports_streaming = Some(v);
                }
            }
        }
    }
    apply_provider_billing_overrides(config, overrides)?;
    validate_billing_metadata_support(config)?;
    Ok(())
}

fn normalize_endpoint_for_billing(endpoint: &str) -> Result<String> {
    let parsed = Url::parse(endpoint.trim())
        .map_err(|e| anyhow::anyhow!("Invalid endpoint '{}': {}", endpoint, e))?;
    let host = parsed
        .host_str()
        .ok_or_else(|| anyhow::anyhow!("Invalid endpoint '{}': missing host", endpoint))?
        .to_ascii_lowercase();
    let port = parsed
        .port_or_known_default()
        .ok_or_else(|| anyhow::anyhow!("Invalid endpoint '{}': missing port", endpoint))?;
    let scheme = parsed.scheme().to_ascii_lowercase();
    let path = match parsed.path().trim_end_matches('/') {
        "" => "/".to_string(),
        p => p.to_string(),
    };
    let query = parsed.query().map(|q| format!("?{q}")).unwrap_or_default();
    Ok(format!("{scheme}://{host}:{port}{path}{query}"))
}

fn apply_provider_billing_overrides(
    config: &mut DeclarativeProviderConfig,
    overrides: &HashMap<String, ProviderBillingOverride>,
) -> Result<()> {
    let Some(override_cfg) = overrides.get(&config.name) else {
        return Ok(());
    };
    let expected = normalize_endpoint_for_billing(&override_cfg.endpoint)?;
    let effective = normalize_endpoint_for_billing(&config.base_url)?;
    if expected == effective {
        config.cost_tier = Some(override_cfg.cost_tier);
    }
    Ok(())
}

fn validate_billing_metadata_support(config: &DeclarativeProviderConfig) -> Result<()> {
    if config.cost_tier.is_some() && !matches!(config.engine, ProviderEngine::OpenAI) {
        return Err(anyhow::anyhow!(
            "Provider '{}' declares billing metadata but engine '{:?}' does not support it",
            config.name,
            config.engine
        ));
    }
    Ok(())
}

pub fn register_declarative_provider(
    registry: &mut crate::providers::provider_registry::ProviderRegistry,
    config: DeclarativeProviderConfig,
    provider_type: ProviderType,
) {
    // Each closure needs its own owned copy of config because closures are
    // moved into the registry and may be invoked much later than registration.
    // Env var expansion happens lazily inside resolve_base_url so that values
    // configured through the UI after startup are picked up.
    match config.engine {
        ProviderEngine::OpenAI => {
            let captured = config.clone();
            let identity_config = config.clone();
            registry.register_with_name::<OpenAiProvider, _, _>(
                &config,
                provider_type,
                config.dynamic_models.unwrap_or(true),
                move |model| {
                    let mut cfg = captured.clone();
                    resolve_config(&mut cfg)?;
                    OpenAiProvider::from_custom_config(model, cfg)
                },
                move || {
                    let mut cfg = identity_config.clone();
                    resolve_config(&mut cfg)?;
                    declarative_inventory_identity(&cfg)
                },
            );
        }
        ProviderEngine::Ollama => {
            let captured = config.clone();
            let identity_config = config.clone();
            registry.register_with_name::<OllamaProvider, _, _>(
                &config,
                provider_type,
                config.dynamic_models.unwrap_or(true),
                move |model| {
                    let mut cfg = captured.clone();
                    resolve_config(&mut cfg)?;
                    OllamaProvider::from_custom_config(model, cfg)
                },
                move || {
                    let mut cfg = identity_config.clone();
                    resolve_config(&mut cfg)?;
                    declarative_inventory_identity(&cfg)
                },
            );
        }
        ProviderEngine::Anthropic => {
            let captured = config.clone();
            let identity_config = config.clone();
            registry.register_with_name::<AnthropicProvider, _, _>(
                &config,
                provider_type,
                config.dynamic_models.unwrap_or(true),
                move |model| {
                    let mut cfg = captured.clone();
                    resolve_config(&mut cfg)?;
                    AnthropicProvider::from_custom_config(model, cfg)
                },
                move || {
                    let mut cfg = identity_config.clone();
                    resolve_config(&mut cfg)?;
                    declarative_inventory_identity(&cfg)
                },
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    #[serial_test::serial(routing_env)]
    fn custom_provider_definition_changes_invalidate_but_noops_do_not() {
        let _restore = crate::cost_router::derived::RoutingCacheTestGuard::new();
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("provider.json");

        crate::cost_router::derived::seed_caches_for_test();
        let initial_generation = crate::cost_router::inventory::decision_generation();
        assert!(write_custom_provider_file(&path, "{\"models\":[\"alpha\"]}").unwrap());
        assert!(crate::cost_router::inventory::decision_generation() > initial_generation);
        assert!(!crate::cost_router::derived::caches_populated_for_test());

        crate::cost_router::derived::seed_caches_for_test();
        let stable_generation = crate::cost_router::inventory::decision_generation();
        let stable_marks = crate::cost_router::inventory::stale_marks_on_this_thread_for_test();
        assert!(!write_custom_provider_file(&path, "{\"models\":[\"alpha\"]}").unwrap());
        assert_eq!(
            crate::cost_router::inventory::stale_marks_on_this_thread_for_test(),
            stable_marks,
            "an identical provider definition does not churn the snapshot generation"
        );
        assert!(crate::cost_router::derived::caches_populated_for_test());

        assert!(remove_custom_provider_file(&path).unwrap());
        assert!(crate::cost_router::inventory::decision_generation() > stable_generation);
        assert!(!crate::cost_router::derived::caches_populated_for_test());
        crate::cost_router::derived::seed_caches_for_test();
        let after_remove_marks =
            crate::cost_router::inventory::stale_marks_on_this_thread_for_test();
        assert!(!remove_custom_provider_file(&path).unwrap());
        assert_eq!(
            crate::cost_router::inventory::stale_marks_on_this_thread_for_test(),
            after_remove_marks,
            "removing an absent provider file is a no-op"
        );
    }

    #[test]
    fn test_tanzu_json_deserializes() {
        let json = include_str!("../providers/declarative/tanzu.json");
        let config: DeclarativeProviderConfig =
            serde_json::from_str(json).expect("tanzu.json should parse");
        assert_eq!(config.name, "tanzu_ai");
        assert_eq!(config.display_name, "VMware Tanzu Platform");
        assert!(matches!(config.engine, ProviderEngine::OpenAI));
        assert_eq!(config.api_key_env, "TANZU_AI_API_KEY");
        assert_eq!(
            config.base_url,
            "${TANZU_AI_ENDPOINT}/openai/v1/chat/completions"
        );
        assert_eq!(config.dynamic_models, Some(true));
        assert_eq!(config.supports_streaming, Some(true));

        let env_vars = config.env_vars.as_ref().expect("env_vars should be set");
        assert_eq!(env_vars.len(), 2);
        assert_eq!(env_vars[0].name, "TANZU_AI_ENDPOINT");
        assert!(env_vars[0].required);
        assert!(!env_vars[0].secret);
        assert_eq!(env_vars[1].name, "TANZU_AI_STREAMING");
        assert!(!env_vars[1].required);
        assert_eq!(env_vars[1].default, Some("true".to_string()));

        assert_eq!(config.models.len(), 1);
        assert_eq!(config.models[0].name, "openai/gpt-oss-120b");
    }

    #[test]
    fn test_llama_swap_json_deserializes() {
        let json = include_str!("../providers/declarative/llama_swap.json");
        let config: DeclarativeProviderConfig =
            serde_json::from_str(json).expect("llama_swap.json should parse");
        assert_eq!(config.name, "llama_swap");
        assert_eq!(config.display_name, "Llama Swap");
        assert!(matches!(config.engine, ProviderEngine::OpenAI));
        assert_eq!(config.api_key_env, "");
        assert!(!config.requires_auth);
        assert!(config.skip_canonical_filtering);
        assert_eq!(config.dynamic_models, Some(true));
        assert_eq!(config.cost_tier, Some(DeclarativeCostTier::LocalFree));
        assert!(config
            .description
            .as_deref()
            .unwrap_or("")
            .contains("self-hosted"));
        assert_eq!(config.supports_streaming, Some(true));
        assert_eq!(config.base_url, "${LLAMA_SWAP_HOST}/v1/chat/completions");
        assert!(config.models.is_empty());

        let env_vars = config.env_vars.as_ref().expect("env_vars should be set");
        assert_eq!(env_vars.len(), 1);
        assert_eq!(env_vars[0].name, "LLAMA_SWAP_HOST");
        assert!(!env_vars[0].required);
        assert!(!env_vars[0].secret);
        assert_eq!(env_vars[0].primary, Some(true));
        assert_eq!(
            env_vars[0].default,
            Some("http://localhost:8080".to_string())
        );
    }

    #[test]
    fn the_split_inference_example_parses_as_a_user_declarative_provider() {
        let json = include_str!("../providers/declarative_examples/qwen38_split.example.json");
        let config: DeclarativeProviderConfig =
            serde_json::from_str(json).expect("qwen38_split.example.json should parse");
        assert_eq!(config.name, "qwen38_split");
        assert_eq!(config.display_name, "Qwen3.8-27B (split)");
        assert!(matches!(config.engine, ProviderEngine::OpenAI));
        assert_eq!(config.api_key_env, "");
        assert!(!config.requires_auth);
        assert!(config.skip_canonical_filtering);
        assert_eq!(config.cost_tier, Some(DeclarativeCostTier::LocalFree));
        assert!(config
            .description
            .as_deref()
            .unwrap_or("")
            .contains("self-hosted"));
        assert_eq!(config.supports_streaming, Some(true));
        assert_eq!(config.base_url, "${QWEN38_SPLIT_HOST}/v1/chat/completions");
        assert_eq!(config.models.len(), 1);
        assert_eq!(config.models[0].name, "qwen3.8-27b");
        assert_eq!(config.models[0].context_limit, 4096);

        let env_vars = config.env_vars.as_ref().expect("env_vars should be set");
        assert_eq!(env_vars[0].name, "QWEN38_SPLIT_HOST");
        assert_eq!(
            env_vars[0].default,
            Some("http://127.0.0.1:8081".to_string())
        );
    }

    #[test]
    fn the_bundled_providers_ship_no_split_inference_setup() {
        let bundled: Vec<String> = load_fixed_providers()
            .expect("the bundled providers load")
            .into_iter()
            .map(|config| config.name)
            .collect();
        assert!(!bundled.is_empty());
        assert!(
            !bundled.iter().any(|name| name == "qwen38_split"),
            "a personal split setup is an example, not a default: {bundled:?}"
        );
    }

    #[test]
    fn a_user_copy_of_the_split_example_registers_as_a_custom_provider() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("qwen38_split.json"),
            include_str!("../providers/declarative_examples/qwen38_split.example.json"),
        )
        .unwrap();
        let configs = load_custom_providers(dir.path()).expect("the user file parses");
        assert_eq!(configs.len(), 1);
        assert_eq!(configs[0].name, "qwen38_split");

        let mut registry = crate::providers::provider_registry::ProviderRegistry::new();
        register_declarative_provider(&mut registry, configs[0].clone(), ProviderType::Custom);
        let entry = registry
            .entries
            .get("qwen38_split")
            .expect("the user copy registers");
        assert_eq!(entry.provider_type(), ProviderType::Custom);
    }

    #[test]
    fn test_lmstudio_json_deserializes_with_local_free_tier() {
        let json = include_str!("../providers/declarative/lmstudio.json");
        let config: DeclarativeProviderConfig =
            serde_json::from_str(json).expect("lmstudio.json should parse");
        assert_eq!(config.name, "lmstudio");
        assert_eq!(config.cost_tier, Some(DeclarativeCostTier::LocalFree));
    }

    #[test]
    fn test_ollama_cloud_json_deserializes_with_paid_api_tier() {
        let json = include_str!("../providers/declarative/ollama_cloud.json");
        let config: DeclarativeProviderConfig =
            serde_json::from_str(json).expect("ollama_cloud.json should parse");
        assert_eq!(config.name, "ollama_cloud");
        assert_eq!(config.cost_tier, Some(DeclarativeCostTier::PaidApi));
    }

    #[test]
    fn custom_provider_billing_tier_is_explicit_and_self_hosted_accepts_http_network_hosts() {
        // A loopback address alone does not imply a free tier.
        assert_eq!(
            validate_custom_provider_cost_tier(
                "openai_compatible",
                "http://127.0.0.1:1234/v1",
                None,
            ),
            Ok(())
        );
        assert_eq!(
            validate_custom_provider_cost_tier(
                "openai_compatible",
                "http://localhost:1234/v1",
                Some(DeclarativeCostTier::PaidApi),
            ),
            Ok(())
        );

        assert_eq!(
            validate_custom_provider_cost_tier(
                "openai_compatible",
                "http://gpu.lan:8080/v1",
                Some(DeclarativeCostTier::LocalFree),
            ),
            Ok(()),
            "billing classification is independent of LAN/loopback locality"
        );
        assert_eq!(
            validate_custom_provider_cost_tier(
                "openai_compatible",
                "https://[::1]:8080/v1",
                Some(DeclarativeCostTier::LocalFree),
            ),
            Ok(()),
            "IPv6 loopback is a valid HTTP(S) endpoint, but does not imply billing tier"
        );
        assert!(validate_custom_provider_cost_tier(
            "openai_compatible",
            "file://localhost/tmp/provider",
            Some(DeclarativeCostTier::LocalFree),
        )
        .unwrap_err()
        .contains("HTTP or HTTPS"));
        assert!(validate_custom_provider_cost_tier(
            "anthropic_compatible",
            "http://localhost:1234/v1",
            Some(DeclarativeCostTier::LocalFree),
        )
        .unwrap_err()
        .contains("OpenAI-compatible"));

        let lan_contract = crate::providers::provider_registry::declarative_adapter_contract(
            Some(DeclarativeCostTier::LocalFree),
            false,
            Some("http://192.168.50.12:8081/v1/chat/completions"),
            false,
        );
        assert_eq!(
            lan_contract.billing,
            crate::providers::base::BillingClass::SelfHosted
        );
        assert_eq!(
            lan_contract.locality,
            crate::providers::base::AdapterLocality::Remote
        );
    }

    #[test]
    fn test_unknown_cost_tier_value_is_rejected() {
        let json = serde_json::json!({
            "name": "bad_tier_provider",
            "engine": "openai",
            "display_name": "Bad Tier",
            "api_key_env": "",
            "base_url": "http://localhost:1234/v1/chat/completions",
            "models": [],
            "cost_tier": "local"
        });
        let parsed = serde_json::from_value::<DeclarativeProviderConfig>(json);
        assert!(parsed.is_err(), "unknown cost_tier must be rejected");
    }

    #[test]
    fn test_billing_override_applies_only_on_exact_endpoint_match() {
        let mut config: DeclarativeProviderConfig = serde_json::from_value(serde_json::json!({
            "name": "lmstudio",
            "engine": "openai",
            "display_name": "LM Studio",
            "api_key_env": "",
            "base_url": "${LMSTUDIO_HOST}/v1/chat/completions",
            "models": [],
            "cost_tier": "local_free",
            "supports_streaming": true,
            "requires_auth": false,
            "env_vars": [{
                "name": "LMSTUDIO_HOST",
                "required": false,
                "secret": false,
                "default": "http://localhost:1234"
            }]
        }))
        .expect("fixture should parse");
        let mut overrides = HashMap::new();
        overrides.insert(
            "lmstudio".to_string(),
            ProviderBillingOverride {
                endpoint: "http://localhost:1234/v1/chat/completions".to_string(),
                cost_tier: DeclarativeCostTier::PaidApi,
            },
        );

        resolve_config_with_overrides(&mut config, &overrides).expect("resolve should succeed");
        assert_eq!(
            config.cost_tier,
            Some(DeclarativeCostTier::PaidApi),
            "exact endpoint match must apply override"
        );

        config.base_url = "http://localhost:9999/v1/chat/completions".to_string();
        config.cost_tier = Some(DeclarativeCostTier::LocalFree);
        resolve_config_with_overrides(&mut config, &overrides).expect("resolve should succeed");
        assert_eq!(
            config.cost_tier,
            Some(DeclarativeCostTier::LocalFree),
            "endpoint change must invalidate override"
        );
    }

    #[test]
    fn test_billing_metadata_on_unsupported_engine_is_rejected_explicitly() {
        let mut config: DeclarativeProviderConfig = serde_json::from_value(serde_json::json!({
            "name": "custom_ollama",
            "engine": "ollama",
            "display_name": "Custom Ollama",
            "api_key_env": "",
            "base_url": "http://localhost:11434",
            "models": [],
            "cost_tier": "local_free"
        }))
        .expect("fixture should parse");
        let overrides = HashMap::new();
        let err = resolve_config_with_overrides(&mut config, &overrides).expect_err(
            "billing metadata on a non-openai declarative engine must be rejected explicitly",
        );
        assert!(
            err.to_string().contains("does not support"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn test_existing_json_files_still_deserialize_without_new_fields() {
        let json = include_str!("../providers/declarative/groq.json");
        let config: DeclarativeProviderConfig =
            serde_json::from_str(json).expect("groq.json should parse without env_vars");
        assert!(config.env_vars.is_none());
        assert!(config.dynamic_models.is_none());
    }

    #[test]
    fn test_moonshot_kimi_json_resolves_endpoint_model_and_key_env() {
        // Kimi (Moonshot) cheap-cloud provider: OpenAI-compatible chat-completions,
        // activates on MOONSHOT_API_KEY. Verifies the declarative config the
        // operator relies on resolves — endpoint + model + key-env.
        use crate::cost_router::cheap;
        let json = include_str!("../providers/declarative/moonshot.json");
        let config: DeclarativeProviderConfig =
            serde_json::from_str(json).expect("moonshot.json should parse");
        assert_eq!(config.name, cheap::PROVIDER_MOONSHOT);
        assert_eq!(config.display_name, "Moonshot");
        assert!(matches!(config.engine, ProviderEngine::OpenAI));
        assert_eq!(
            config.base_url,
            "https://api.moonshot.ai/v1/chat/completions"
        );
        assert_eq!(config.supports_streaming, Some(true));
        // The env var the operator sets to activate Kimi must match the one the
        // cost-router's cheap ladder checks for availability.
        assert_eq!(config.api_key_env, cheap::DEFAULT_KIMI_KEY_ENV);
        // The router's default cheap Kimi model must be one this provider serves.
        assert!(
            config
                .models
                .iter()
                .any(|m| m.name == cheap::DEFAULT_KIMI_MODEL),
            "moonshot.json must serve {} (the cost-router's default cheap Kimi model)",
            cheap::DEFAULT_KIMI_MODEL
        );
    }

    #[test]
    fn test_minimax_json_resolves_endpoint_model_and_key_env() {
        // MiniMax cheap-cloud provider: Anthropic-compatible endpoint, activates
        // on MINIMAX_API_KEY. Endpoint + model + key-env all resolve.
        use crate::cost_router::cheap;
        let json = include_str!("../providers/declarative/minimax.json");
        let config: DeclarativeProviderConfig =
            serde_json::from_str(json).expect("minimax.json should parse");
        assert_eq!(config.name, cheap::PROVIDER_MINIMAX);
        assert_eq!(config.display_name, "MiniMax");
        assert!(matches!(config.engine, ProviderEngine::Anthropic));
        assert_eq!(config.base_url, "https://api.minimax.io/anthropic");
        assert_eq!(config.supports_streaming, Some(true));
        assert_eq!(config.api_key_env, cheap::DEFAULT_MINIMAX_KEY_ENV);
        assert!(
            config
                .models
                .iter()
                .any(|m| m.name == cheap::DEFAULT_MINIMAX_MODEL),
            "minimax.json must serve {} (the cost-router's default cheap MiniMax model)",
            cheap::DEFAULT_MINIMAX_MODEL
        );
    }

    #[test]
    fn test_expand_env_vars_replaces_placeholder() {
        let _guard = env_lock::lock_env([("TEST_EXPAND_HOST", Some("https://example.com/api"))]);

        let env_vars = vec![EnvVarConfig {
            name: "TEST_EXPAND_HOST".to_string(),
            required: true,
            secret: false,
            primary: None,
            description: None,
            default: None,
        }];

        let result = expand_env_vars("${TEST_EXPAND_HOST}/v1/chat/completions", &env_vars).unwrap();
        assert_eq!(result, "https://example.com/api/v1/chat/completions");
    }

    #[test]
    fn test_expand_env_vars_required_missing_errors() {
        let _guard = env_lock::lock_env([("TEST_EXPAND_MISSING", None::<&str>)]);

        let env_vars = vec![EnvVarConfig {
            name: "TEST_EXPAND_MISSING".to_string(),
            required: true,
            secret: false,
            primary: None,
            description: None,
            default: None,
        }];

        let result = expand_env_vars("${TEST_EXPAND_MISSING}/path", &env_vars);
        assert!(result.is_err());
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("TEST_EXPAND_MISSING"));
    }

    #[test]
    fn test_expand_env_vars_uses_default_when_missing() {
        let _guard = env_lock::lock_env([("TEST_EXPAND_DEFAULT", None::<&str>)]);

        let env_vars = vec![EnvVarConfig {
            name: "TEST_EXPAND_DEFAULT".to_string(),
            required: false,
            secret: false,
            primary: None,
            description: None,
            default: Some("https://fallback.example.com".to_string()),
        }];

        let result =
            expand_env_vars("${TEST_EXPAND_DEFAULT}/v1/chat/completions", &env_vars).unwrap();
        assert_eq!(result, "https://fallback.example.com/v1/chat/completions");
    }

    #[test]
    fn test_expand_env_vars_no_placeholders_passthrough() {
        let env_vars = vec![EnvVarConfig {
            name: "UNUSED_VAR".to_string(),
            required: true,
            secret: false,
            primary: None,
            description: None,
            default: None,
        }];

        let result =
            expand_env_vars("https://static.example.com/v1/chat/completions", &env_vars).unwrap();
        assert_eq!(result, "https://static.example.com/v1/chat/completions");
    }

    #[test]
    fn test_expand_env_vars_empty_slice_passthrough() {
        let result = expand_env_vars("${WHATEVER}/path", &[]).unwrap();
        assert_eq!(result, "${WHATEVER}/path");
    }

    #[test]
    fn test_expand_env_vars_env_value_overrides_default() {
        let _guard = env_lock::lock_env([("TEST_EXPAND_OVERRIDE", Some("https://from-env.com"))]);

        let env_vars = vec![EnvVarConfig {
            name: "TEST_EXPAND_OVERRIDE".to_string(),
            required: false,
            secret: false,
            primary: None,
            description: None,
            default: Some("https://from-default.com".to_string()),
        }];

        let result = expand_env_vars("${TEST_EXPAND_OVERRIDE}/path", &env_vars).unwrap();
        assert_eq!(result, "https://from-env.com/path");
    }
}
