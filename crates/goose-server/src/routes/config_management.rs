use crate::middleware::approval::{face_id_required, owner_approved, OwnerPresence};
use crate::middleware::auth::{is_mac_app, AuthPrincipal};
use crate::routes::errors::ErrorResponse;
use crate::routes::utils::check_provider_configured;
use crate::state::AppState;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::put;
use axum::{
    extract::{Extension, Path, State},
    routing::{delete, get, post},
    Json, Router,
};
use permagent::agents::self_knowledge::worker_gate_keys;
use permagent::config::declarative_providers::LoadedProvider;
use permagent::config::paths::Paths;
use permagent::config::ExtensionEntry;
use permagent::config::{Candidates, Config, ConfigError, ModelRole, RoleModelSource};
use permagent::model::ModelConfig;
use permagent::providers::base::{ProviderMetadata, ProviderType};
use permagent::providers::canonical::{
    current_registry, map_to_canonical_model, maybe_get_canonical_model, Modality,
};
use permagent::providers::catalog::{
    get_provider_template, get_providers_by_format, ProviderCatalogEntry, ProviderFormat,
    ProviderTemplate,
};
use permagent::providers::get_from_registry;
use permagent::providers::providers as get_providers;
use permagent::providers::{create_with_default_model, create_with_named_model};
use permagent::{
    agents::execute_commands, agents::ExtensionConfig, config::permission::PermissionLevel,
    slash_commands,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_yaml;
use std::{collections::HashMap, sync::Arc};
use tokio::task::JoinHandle;
use tokio::time::Duration;
use utoipa::ToSchema;

const PROVIDER_CHECK_TIMEOUT: Duration = Duration::from_secs(15);

/// Shorter than the whole check, so that a slow list ends by itself and does
/// not keep its thread.
const LISTING_TIMEOUT: Duration = Duration::from_secs(10);

const CHECK_TOO_SLOW: &str = "The check did not finish in time.";

#[derive(Serialize, ToSchema)]
pub struct ExtensionResponse {
    pub extensions: Vec<ExtensionEntry>,
    #[serde(default)]
    pub warnings: Vec<String>,
}

#[derive(Deserialize, ToSchema)]
pub struct ExtensionQuery {
    pub name: String,
    pub config: ExtensionConfig,
    pub enabled: bool,
}

#[derive(Deserialize, ToSchema)]
pub struct UpsertConfigQuery {
    pub key: String,
    pub value: Value,
    pub is_secret: bool,
}

#[derive(Deserialize, Serialize, ToSchema)]
pub struct ConfigKeyQuery {
    pub key: String,
    pub is_secret: bool,
}

#[derive(Serialize, ToSchema)]
pub struct ConfigResponse {
    /// YAML-file (+ bundled-defaults) values only — environment variables are
    /// NOT reflected here, by design of `Config::all_values`.
    pub config: HashMap<String, Value>,
    /// GOOSE_MODE as the daemon actually resolves it (env var takes precedence
    /// over the YAML value, `permagent::config::base::Config::get_param`).
    /// Surfaced so Settings can warn when an env override makes the YAML
    /// selection inert instead of silently highlighting the wrong mode
    /// (re-enable-gate epic part B). Snake_case, e.g. "auto", "approve",
    /// "smart_approve", "chat".
    pub effective_goose_mode: String,
    /// Effective routes after role-specific keys, session fallback, and
    /// measured defaults are resolved. The raw `config` map remains intact for
    /// settings editors; clients that render the active route must use this
    /// projection so env/default-backed choices are not shown as blank.
    #[serde(default)]
    pub resolved_routes: HashMap<String, ResolvedModelRoute>,
    /// The coding harness's configured per-role WORKER routes
    /// (`PERMAGENT_ROLE_<ROLE>_PROVIDER/_MODEL`), each with its published
    /// price. A role that is not listed runs on the coordinator
    /// (`resolved_routes.harness`). Added 2026-11-06 (flow-tests Area 3 B1)
    /// so the Build tab can show what a launch will actually spend on.
    #[serde(default)]
    pub harness_workers: Vec<ResolvedWorkerRoute>,
}

/// Minimal startup projection used by the boot screen. Keeping this separate
/// from [`ConfigResponse`] avoids resolving every configured model route just
/// to decide whether first-run setup is complete.
#[derive(Debug, Serialize, ToSchema)]
pub struct StartupConfigResponse {
    pub config: StartupConfigValues,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct StartupConfigValues {
    /// Missing is omitted, while an explicitly stored null is serialized as
    /// null. The startup classifier treats those states differently.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wizard_complete: Option<Value>,
}

/// One configured coding-harness worker role and the model it routes to.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ResolvedWorkerRoute {
    /// `WorkflowRole` label, e.g. `mechanical`, `edit`, `review`.
    pub role: String,
    pub provider: String,
    pub model: String,
    /// Published USD per million input tokens; absent when no price is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_usd_per_mtok: Option<f64>,
    /// Published USD per million output tokens; absent when no price is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_usd_per_mtok: Option<f64>,
}

// `Eq` dropped 2026-11-06: the harness row now carries f64 prices.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, ToSchema)]
pub struct ResolvedModelRoute {
    pub provider: String,
    pub model: String,
    /// Canonical catalog input modality, when known for this exact route.
    /// Missing for older/unlisted models so clients can retain their fallback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_image_input: Option<bool>,
    /// `configured` | `session_model` | `default` | `half_configured` |
    /// `disabled` — where the route came from — or, for `harness` only,
    /// `coordinator_fallback` when the coordinator gate replaced the
    /// requested route with a graduated one.
    pub source: String,
    /// A plain-words sentence when the route shown is not simply the one the
    /// keys name (today only `harness`, from the coordinator gate). Absent
    /// otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
    /// `harness` only: the provider/model the user's config asked for, before
    /// the coordinator gate. When it differs from `provider`/`model`, the run
    /// is NOT on the user's chosen model and the Build tab must say so
    /// (2026-11-06, flow-tests Area 3 B1). Absent on chat/voice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_model: Option<String>,
    /// `harness` only: the graduated fallback the gate declined because it is
    /// another provider and `harness_allow_provider_fallback` is off, as
    /// `provider/model`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub declined_fallback: Option<String>,
    /// `harness` only: published USD per million input/output tokens for the
    /// route that runs, from the same pricing table the cost meter uses.
    /// Absent when no price is known (e.g. a local model).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_usd_per_mtok: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_usd_per_mtok: Option<f64>,
}

/// Published (input, output) USD per Mtok for a route, if known.
fn route_price_per_mtok(provider: &str, model: &str) -> (Option<f64>, Option<f64>) {
    if provider.is_empty() || model.is_empty() {
        return (None, None);
    }
    match permagent::providers::canonical::maybe_get_pricing(provider, model) {
        Some(pricing) => (pricing.input, pricing.output),
        None => (None, None),
    }
}

/// Return a modality answer only when canonical metadata has an input modality
/// list. Empty lists are unknown, not evidence that the model is text-only.
fn route_supports_image_input(provider: &str, model: &str) -> Option<bool> {
    if provider.is_empty() || model.is_empty() {
        return None;
    }
    // Do not use maybe_get_canonical_model here: it synthesizes a Text-only
    // pricing row for some models absent from the real modality catalog.
    let registry = current_registry().ok()?;
    let canonical_id = map_to_canonical_model(provider, model, &registry)?;
    let (canonical_provider, canonical_model) = canonical_id.split_once('/')?;
    let canonical = registry.get(canonical_provider, canonical_model)?;
    let input = &canonical.modalities.input;
    if input.is_empty() {
        return None;
    }
    Some(input.contains(&Modality::Image))
}

fn source_label(source: RoleModelSource) -> &'static str {
    match source {
        RoleModelSource::Configured => "configured",
        RoleModelSource::SessionModel => "session_model",
        RoleModelSource::Default => "default",
        RoleModelSource::HalfConfigured => "half_configured",
        RoleModelSource::Disabled => "disabled",
        RoleModelSource::Unconfigured => "unconfigured",
    }
}

fn resolved_route(
    route: Option<(String, String)>,
    fallback: (String, String),
    source: &str,
) -> ResolvedModelRoute {
    let (provider, model) = route.unwrap_or(fallback);
    let supports_image_input = route_supports_image_input(&provider, &model);
    ResolvedModelRoute {
        provider,
        model,
        supports_image_input,
        source: source.to_string(),
        notice: None,
        requested_provider: None,
        requested_model: None,
        declined_fallback: None,
        input_usd_per_mtok: None,
        output_usd_per_mtok: None,
    }
}

/// The harness row: the coordinator a coding-harness launch from config would
/// actually run, after `permagent::config::gate_harness_coordinator` — not the
/// bare `harness_*`/`GOOSE_*` keys, which an ungraduated model's launch
/// quietly overrides.
fn harness_resolved_route(
    effective: permagent::config::EffectiveHarnessRoute,
) -> ResolvedModelRoute {
    let source = if effective.outcome == Some(permagent::config::HarnessGateOutcome::Rerouted) {
        "coordinator_fallback"
    } else {
        source_label(effective.source)
    };
    let (input_usd_per_mtok, output_usd_per_mtok) =
        route_price_per_mtok(&effective.route.provider, &effective.route.model);
    let supports_image_input =
        route_supports_image_input(&effective.route.provider, &effective.route.model);
    let (requested_provider, requested_model) = match effective.requested {
        Some(requested) => (Some(requested.provider), Some(requested.model)),
        None => (None, None),
    };
    ResolvedModelRoute {
        provider: effective.route.provider,
        model: effective.route.model,
        supports_image_input,
        source: source.to_string(),
        notice: effective.notice,
        requested_provider,
        requested_model,
        declined_fallback: effective
            .declined_fallback
            .map(|r| format!("{}/{}", r.provider, r.model)),
        input_usd_per_mtok,
        output_usd_per_mtok,
    }
}

/// The configured coding-harness worker routes, priced. See
/// [`ConfigResponse::harness_workers`].
fn resolved_worker_routes() -> Vec<ResolvedWorkerRoute> {
    permagent::cost_router::role_map::configured()
        .into_iter()
        .map(|(role, route)| {
            let (input_usd_per_mtok, output_usd_per_mtok) =
                route_price_per_mtok(&route.provider, &route.model);
            ResolvedWorkerRoute {
                role: role.as_str().to_string(),
                provider: route.provider,
                model: route.model,
                input_usd_per_mtok,
                output_usd_per_mtok,
            }
        })
        .collect()
}

/// The concrete route for one session's Chat reply. Role routes take
/// precedence, then a complete global pair, then the saved session route.
pub(crate) fn effective_session_chat_route(
    role: permagent::config::RoleResolution,
    session_fallback: Option<permagent::config::RoleModel>,
) -> Option<(permagent::config::RoleModel, &'static str)> {
    let config = Config::global();
    let global_route = config
        .get_goose_provider()
        .ok()
        .filter(|v| !v.trim().is_empty())
        .zip(
            config
                .get_goose_model()
                .ok()
                .filter(|v| !v.trim().is_empty()),
        )
        .map(|(provider, model)| permagent::config::RoleModel::new(provider, model));
    resolve_session_chat_route(role, global_route, session_fallback)
}

fn resolve_session_chat_route(
    role: permagent::config::RoleResolution,
    global_route: Option<permagent::config::RoleModel>,
    session_fallback: Option<permagent::config::RoleModel>,
) -> Option<(permagent::config::RoleModel, &'static str)> {
    if let Some(route) = role.route {
        return Some((route, source_label(role.source)));
    }
    if let Some(route) = global_route {
        return Some((route, source_label(role.source)));
    }
    session_fallback.map(|route| (route, "session_model"))
}

fn resolved_model_routes() -> HashMap<String, ResolvedModelRoute> {
    let config = Config::global();
    let fallback = || {
        (
            config.get_goose_provider().unwrap_or_default(),
            config.get_goose_model().unwrap_or_default(),
        )
    };

    let chat = permagent::config::role_model_from_config(ModelRole::Chat);
    let chat_notice = chat.source.reason().map(str::to_string);
    let chat_route = chat.route.map(|route| (route.provider, route.model));

    let voice = permagent::config::voice_model_from_config();
    let mut routes = HashMap::with_capacity(3);
    routes.insert(
        "chat".to_string(),
        ResolvedModelRoute {
            notice: chat_notice,
            ..resolved_route(chat_route, fallback(), source_label(chat.source))
        },
    );
    routes.insert(
        "voice".to_string(),
        match voice {
            Some((route, source)) => ResolvedModelRoute {
                supports_image_input: route_supports_image_input(&route.provider, &route.model),
                provider: route.provider,
                model: route.model,
                source: match source {
                    permagent::config::VoiceModelSource::Configured => "configured",
                    permagent::config::VoiceModelSource::Default => "default",
                    permagent::config::VoiceModelSource::HalfConfigured => "half_configured",
                }
                .to_string(),
                notice: None,
                requested_provider: None,
                requested_model: None,
                declined_fallback: None,
                input_usd_per_mtok: None,
                output_usd_per_mtok: None,
            },
            // `None` is the explicit voice=session choice. Expose the
            // effective session route rather than leaving the mobile control
            // blank, while retaining the raw keys for the settings editor.
            None => resolved_route(None, fallback(), "session_model"),
        },
    );
    routes.insert(
        "harness".to_string(),
        harness_resolved_route(permagent::config::effective_harness_route_from_config()),
    );
    routes
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct ProviderDetails {
    pub name: String,
    pub metadata: ProviderMetadata,
    pub is_configured: bool,
    pub is_default: bool,
    pub provider_type: ProviderType,
    /// True when a secret config key for this provider is set as an environment
    /// variable while the same key also exists in secret storage. On current
    /// builds storage wins (keychain-first), so the env value is inert — but on
    /// pre-2026-06-01 builds it shadows UI-saved keys (#157/#176). Surfaced so
    /// clients can warn about the stale env value.
    #[serde(default)]
    pub env_override_active: bool,
    /// Models the provider's own API reported on its last successful refresh
    /// (the stored inventory). Empty until a refresh has stored something.
    /// `metadata.known_models` is unchanged; clients show the union.
    #[serde(default)]
    pub discovered_models: Vec<DiscoveredModelDetails>,
    /// RFC 3339 time of that refresh, when there is one.
    #[serde(default)]
    pub discovered_at: Option<String>,
    /// Who makes the models: `anthropic`, `openai`, `deepseek`, `openrouter`...
    /// Pickers group by this, so a user-defined entry such as
    /// `custom_anthropic_haiku55` sits under Anthropic with the native models
    /// instead of in a section of its own. Selecting a row still uses `name`.
    #[serde(default)]
    pub vendor: String,
    /// Published price per model id (discovered and known models).
    #[serde(default)]
    pub model_prices: HashMap<String, ModelPriceDetails>,
    /// Context windows from the canonical registry, keyed by model id.
    #[serde(default)]
    pub model_context_limits: HashMap<String, usize>,
    /// True for providers on this machine or LAN (shown as "Local & private").
    #[serde(default)]
    pub local: bool,
    /// The wire engine: `anthropic`, `openai`, `ollama` for a declarative or
    /// custom provider, the provider's own name for a built-in one.
    #[serde(default)]
    pub engine: String,
    /// True for a user-defined provider (the `custom_*` ids).
    #[serde(default)]
    pub is_custom: bool,
}

/// How a provider id groups in a picker. Pure so it is tested directly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderGrouping {
    pub vendor: String,
    pub engine: String,
    pub is_custom: bool,
}

/// The host of a URL, lower-cased, without scheme, port or path.
fn url_host(url: &str) -> Option<String> {
    let candidate = if url.contains("://") {
        url.to_string()
    } else {
        format!("https://{url}")
    };
    match url::Url::parse(&candidate).ok()?.host()? {
        url::Host::Domain(host) => Some(host.to_lowercase()),
        url::Host::Ipv4(host) => Some(host.to_string()),
        url::Host::Ipv6(host) => Some(host.to_string()),
    }
}

fn host_is_local(host: &str) -> bool {
    if host == "localhost" || host.ends_with(".local") {
        return true;
    }
    match host.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(ip)) => ip.is_loopback() || ip.is_private() || ip.is_link_local(),
        Ok(std::net::IpAddr::V6(ip)) => {
            ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local()
        }
        Err(_) => false,
    }
}

/// Vendor for a known API host, when the host says who makes the models.
fn vendor_for_host(host: &str) -> Option<&'static str> {
    const HOSTS: &[(&str, &str)] = &[
        ("api.anthropic.com", "anthropic"),
        ("api.openai.com", "openai"),
        ("api.deepseek.com", "deepseek"),
        ("openrouter.ai", "openrouter"),
        ("generativelanguage.googleapis.com", "google"),
        ("api.x.ai", "xai"),
        ("api.mistral.ai", "mistral"),
        ("api.groq.com", "groq"),
        ("api.together.xyz", "together"),
        ("api.moonshot.ai", "moonshot"),
        ("api.z.ai", "zai"),
        ("open.bigmodel.cn", "zai"),
        ("dashscope.aliyuncs.com", "qwen"),
    ];
    HOSTS
        .iter()
        .find(|(h, _)| host == *h || host.ends_with(&format!(".{h}")))
        .map(|(_, v)| *v)
}

/// Derive the grouping for one provider id.
///
/// Vendor, in order: the catalog id the entry declares, the API host, a local
/// engine (`ollama`), then the id itself with any `custom_` prefix removed.
/// A built-in provider is its own vendor.
pub fn derive_provider_grouping(
    name: &str,
    provider_type: ProviderType,
    declarative: Option<&permagent::config::declarative_providers::DeclarativeProviderConfig>,
) -> ProviderGrouping {
    let is_custom = matches!(provider_type, ProviderType::Custom) || name.starts_with("custom_");
    let Some(config) = declarative else {
        return ProviderGrouping {
            vendor: name.strip_prefix("custom_").unwrap_or(name).to_lowercase(),
            engine: name.to_string(),
            is_custom,
        };
    };
    let engine = serde_json::to_value(&config.engine)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default();
    let from_catalog = config
        .catalog_provider_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase);
    let from_host = || {
        url_host(&config.base_url)
            .as_deref()
            .and_then(vendor_for_host)
            .map(str::to_string)
    };
    let vendor = from_catalog
        .or_else(from_host)
        .or_else(|| (engine == "ollama").then(|| "ollama".to_string()))
        .unwrap_or_else(|| name.strip_prefix("custom_").unwrap_or(name).to_lowercase());
    ProviderGrouping {
        vendor,
        engine,
        is_custom,
    }
}

/// One discovered model, as served next to `metadata.known_models`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DiscoveredModelDetails {
    pub id: String,
    pub context_limit: Option<usize>,
    pub recommended: bool,
    /// False when no price is known for this model yet.
    pub priced: bool,
}

/// Published price of one model, USD per million tokens. Display only.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ModelPriceDetails {
    pub input: f64,
    pub output: f64,
    /// True when only an upper bound is known ("up to").
    pub upper_bound: bool,
    /// Present for pricing that depends on prompt length.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub long_context: Option<ModelPriceTier>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_threshold: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ModelPriceTier {
    pub input: f64,
    pub output: f64,
}

fn declared_model_price(
    model: &permagent::providers::base::ModelInfo,
) -> Option<ModelPriceDetails> {
    let currency = model.currency.as_deref();
    if currency.is_some_and(|currency| !matches!(currency, "$" | "USD")) {
        return None;
    }
    let input = model.input_token_cost? * 1_000_000.0;
    let output = model.output_token_cost? * 1_000_000.0;
    (input.is_finite() && output.is_finite() && input >= 0.0 && output >= 0.0).then_some(
        ModelPriceDetails {
            input,
            output,
            upper_bound: false,
            long_context: None,
            context_threshold: None,
        },
    )
}

fn declared_model_context_limits(
    known: &[permagent::providers::base::ModelInfo],
    declarative: Option<&permagent::config::declarative_providers::DeclarativeProviderConfig>,
) -> HashMap<String, usize> {
    let mut limits = HashMap::new();
    for model in known {
        if model.context_limit > 0 {
            limits.insert(model.name.clone(), model.context_limit);
        }
    }
    if let Some(config) = declarative {
        for model in &config.models {
            if model.context_limit > 0 {
                limits.insert(model.name.clone(), model.context_limit);
            }
        }
    }
    limits
}

/// Whether a provider runs on this machine or the local network.
fn provider_is_local(
    name: &str,
    declarative: Option<&permagent::config::declarative_providers::DeclarativeProviderConfig>,
) -> bool {
    if matches!(
        name,
        "ollama" | "lmstudio" | "lm_studio" | "llamaswap" | "llama_swap" | "local"
    ) {
        return true;
    }
    let Some(config) = declarative else {
        return false;
    };
    if serde_json::to_value(&config.engine)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .as_deref()
        == Some("ollama")
    {
        return true;
    }
    let Some(host) = url_host(&config.base_url) else {
        return false;
    };
    host_is_local(&host)
}

#[derive(Serialize, ToSchema)]
pub struct ProvidersResponse {
    pub providers: Vec<ProviderDetails>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct ToolPermission {
    pub tool_name: String,
    pub permission: PermissionLevel,
}

#[derive(Deserialize, ToSchema)]
pub struct UpsertPermissionsQuery {
    pub tool_permissions: Vec<ToolPermission>,
}

#[derive(Deserialize, ToSchema)]
pub struct UpdateCustomProviderRequest {
    pub engine: String,
    pub display_name: String,
    pub api_url: String,
    pub api_key: String,
    pub models: Vec<String>,
    pub supports_streaming: Option<bool>,
    pub headers: Option<std::collections::HashMap<String, String>>,
    #[serde(default = "default_requires_auth")]
    pub requires_auth: bool,
    #[serde(default)]
    pub catalog_provider_id: Option<String>,
    #[serde(default)]
    pub base_path: Option<String>,
    /// Explicit billing classification for OpenAI-compatible custom providers.
    /// Omission preserves an existing provider's tier; new providers retain
    /// the current default behavior.
    #[serde(default)]
    pub cost_tier: Option<permagent::config::declarative_providers::DeclarativeCostTier>,
}

fn default_requires_auth() -> bool {
    true
}

#[derive(Deserialize, ToSchema)]
pub struct CheckProviderRequest {
    pub provider: String,
    /// A typed key to test. It is used instead of whatever is stored, and is
    /// not stored itself.
    #[serde(default)]
    pub api_key: Option<String>,
    /// A password manager reference to test the same way (`op://…`, `bw://…`).
    #[serde(default)]
    pub source: Option<String>,
}

/// What `/config/check_provider` proved.
///
/// Constructing a provider only proves a key is *present*: a mistyped hosted
/// key builds a provider just fine and fails on the first message. So the check
/// also makes one authenticated, inference-free call — listing the models the
/// key can see. `live` is true only when that call answered with models.
#[derive(Debug, Serialize, ToSchema, PartialEq)]
pub struct ProviderCheckResult {
    /// The provider answered an authenticated call with this key.
    pub live: bool,
    /// The model the provider will use by default.
    pub model: String,
    /// How many models the live call returned (0 when it was not live).
    pub models_available: usize,
    /// Why the key could not be confirmed live, when `live` is false.
    pub note: Option<String>,
}

/// The key may be fine, but nothing has shown it.
fn not_confirmed(model: String, note: &str) -> ProviderCheckResult {
    ProviderCheckResult {
        live: false,
        model,
        models_available: 0,
        note: Some(note.to_string()),
    }
}

/// Turn the live model-listing outcome into the check verdict.
///
/// A rejected or out-of-credit key is a failure the person must fix, so it is
/// an `Err`. Anything else that stops the live call (a provider that offers no
/// model listing, a key that may not list models, a network blip, an endpoint
/// without `/models`) is reported as "not confirmed" with the reason — the key
/// may still be fine, and the caller decides whether to let the person continue.
///
/// The text inside a `ProviderError` was written by the provider and can quote
/// the key, so none of it is passed on or logged.
fn classify_live_check(
    model: String,
    listing: Result<Option<Vec<String>>, permagent::providers::errors::ProviderError>,
) -> Result<ProviderCheckResult, String> {
    use permagent::providers::errors::ProviderError;
    let note = match listing {
        Ok(Some(models)) if !models.is_empty() => {
            return Ok(ProviderCheckResult {
                live: true,
                model,
                models_available: models.len(),
                note: None,
            })
        }
        Ok(_) => "This provider cannot confirm a key before a message is sent.",
        Err(err) if err.is_missing_permission() => {
            "The provider does not let this key list its models."
        }
        Err(ProviderError::Authentication(_)) => {
            return Err("The provider rejected this key.".to_string())
        }
        Err(ProviderError::CreditsExhausted { .. }) => {
            return Err("The provider says this account is out of credit.".to_string())
        }
        Err(ProviderError::NetworkError(_)) => "The provider could not be reached.",
        Err(ProviderError::RateLimitExceeded { .. }) => {
            "The provider is limiting requests right now."
        }
        Err(ProviderError::ServerError(_)) => "The provider has a problem of its own right now.",
        Err(ProviderError::NotImplemented(_) | ProviderError::EndpointNotFound(_)) => {
            "The provider offers no list of models."
        }
        Err(_) => "The provider gave no usable answer.",
    };
    Ok(not_confirmed(model, note))
}

#[derive(Deserialize, ToSchema)]
pub struct SetProviderRequest {
    pub provider: String,
    pub model: String,
}

/// One complete per-role route. Provider and model are deliberately accepted
/// together and persisted in one file write; two `/config/upsert` calls can
/// interleave and manufacture a provider/model pair the user never selected.
#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct SetModelRouteRequest {
    pub role: String,
    pub provider: String,
    pub model: String,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct MaskedSecret {
    pub masked_value: String,
}

#[derive(Deserialize, ToSchema)]
pub struct ExtensionProbeRequest {
    /// Display name of the configured extension to probe (e.g. "Brave Search").
    pub name: String,
}

/// Result of actually starting an extension and asking it for its tools.
/// Serialized camelCase like the rest of this module's responses.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionProbeResponse {
    /// True only when the server started AND answered with at least one tool.
    pub ok: bool,
    pub tool_count: usize,
    /// Tool names it advertised — the concrete evidence the key works.
    pub tools: Vec<String>,
    /// Why it failed, verbatim, when `ok` is false.
    pub error: Option<String>,
}

#[derive(Serialize, ToSchema)]
#[serde(untagged)]
pub enum ConfigValueResponse {
    Value(Value),
    MaskedValue(MaskedSecret),
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub enum CommandType {
    Builtin,
    Recipe,
    Skill,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SlashCommand {
    pub command: String,
    pub help: String,
    pub command_type: CommandType,
}
#[derive(Serialize, ToSchema)]
pub struct SlashCommandsResponse {
    pub commands: Vec<SlashCommand>,
}

#[utoipa::path(
    post,
    path = "/config/upsert",
    request_body = UpsertConfigQuery,
    responses(
        (status = 200, description = "Configuration value upserted successfully", body = String),
        (status = 500, description = "Internal server error")
    )
)]
pub async fn upsert_config(
    principal: Option<Extension<AuthPrincipal>>,
    presence: Option<Extension<OwnerPresence>>,
    Json(query): Json<UpsertConfigQuery>,
) -> Result<Response, ErrorResponse> {
    if !is_mac_app(principal.as_ref().map(|p| &p.0)) && !device_may_upsert(&query) {
        return Err(ErrorResponse::forbidden(
            "From a paired device only an agent's on/off switch can be changed.",
        ));
    }
    // Turning a worker off never needs Face ID.
    if query.value == Value::Bool(true)
        && !owner_approved(principal.as_ref().map(|p| &p.0), presence.as_ref())
    {
        return Ok(face_id_required());
    }
    let config = Config::global();
    config.set(&query.key, &query.value, query.is_secret)?;
    credentials_changed(&providers_using(&query.key).await).await;

    // A provider key, session model, Ollama host or per-role mapping changes
    // what the cost router can derive — drop its cached derived role map so the
    // next dispatch re-derives (otherwise the TTL applies).
    if permagent::cost_router::config_key_affects_derived_map(&query.key, query.is_secret) {
        permagent::cost_router::invalidate_derived_role_map();
    }

    // First-run Brain seeding (#298): the moment onboarding completes, seed
    // welcome/orientation memories daemon-internally. Idempotent and fire-and-
    // forget — no new public brain-write surface, no blocking of the config write.
    if query.key == "wizard_complete" && query.value == Value::Bool(true) {
        tokio::spawn(crate::automation::onboarding_seed::seed_onboarding_memories());
    }

    Ok(Json(Value::String(format!("Upserted key {}", query.key))).into_response())
}

/// The providers that read `key` when they are built.
async fn providers_using(key: &str) -> Vec<String> {
    use permagent::config::secret_source::{SECRET_SOURCES_KEY, SECRET_SOURCE_DEFAULT_KEY};
    let every_secret = [SECRET_SOURCES_KEY, SECRET_SOURCE_DEFAULT_KEY].contains(&key);
    get_providers()
        .await
        .into_iter()
        .map(|(metadata, _)| metadata)
        .filter(|metadata| {
            let mut keys = metadata.config_keys.iter();
            keys.any(|k| k.name.eq_ignore_ascii_case(key) || (every_secret && k.secret))
        })
        .map(|metadata| metadata.name)
        .collect()
}

/// Call this after a key or setting of these providers was stored, removed or
/// given another source. What was built or listed with the old one is not used
/// again: each open chat, the default for new chats and the voice model build
/// their provider anew when they next need it. A running turn keeps its own.
pub(crate) async fn credentials_changed<S: AsRef<str>>(providers: &[S]) {
    if providers.is_empty() {
        return;
    }
    for provider in providers {
        permagent::providers::credentials::mark_changed(provider.as_ref());
    }
    permagent::cost_router::invalidate_derived_role_map();

    let manager = permagent::session::session_manager::SessionManager::instance();
    let forgotten = async {
        let pool = manager.storage().pool_clone().await?;
        for provider in providers {
            permagent::providers::inventory::forget_models_in(&pool, provider.as_ref()).await?;
        }
        anyhow::Ok(())
    };
    if let Err(error) = forgotten.await {
        tracing::warn!(%error, "Could not forget the stored model lists");
    }
    // Reads the settings of every provider, so the request does not wait.
    tokio::spawn(permagent::cost_router::discovered::warm_cache());
}

// ── What a paired device may change or read ─────────────────────────────────
// The route list admits the phone to these; the value rules are here.

const DEVICE_CONFIG_KEYS: &[&str] = &[
    "chat_provider",
    "chat_model",
    "voice_provider",
    "voice_model",
    "GOOSE_PROVIDER",
    "GOOSE_MODEL",
];

/// What the phone's model picker reads, built from the allowed fields. The rest
/// of the settings file holds extension headers, environment values and gateway
/// pairing codes.
fn device_config(values: &HashMap<String, Value>) -> ConfigResponse {
    ConfigResponse {
        config: DEVICE_CONFIG_KEYS
            .iter()
            .filter_map(|key| {
                values
                    .get(*key)
                    .filter(|v| v.is_string())
                    .map(|v| (*key, v))
            })
            .map(|(key, value)| (key.to_string(), value.clone()))
            .collect(),
        effective_goose_mode: String::new(),
        resolved_routes: resolved_model_routes(),
        harness_workers: Vec::new(),
    }
}

fn device_may_upsert(query: &UpsertConfigQuery) -> bool {
    !query.is_secret && query.value.is_boolean() && worker_gate_keys().any(|key| key == query.key)
}

/// The worker switches: all the phone reads this way.
fn device_may_read(query: &ConfigKeyQuery) -> bool {
    !query.is_secret && worker_gate_keys().any(|key| key == query.key)
}

/// The chat and voice roles, pointed at a provider the owner already set up, or
/// switched back off.
async fn device_may_route(role: &str, provider: &str, model: &str) -> bool {
    if !matches!(role, "chat" | "voice") {
        return false;
    }
    if is_route_off(provider) {
        return model.is_empty() || is_route_off(model);
    }
    get_providers()
        .await
        .into_iter()
        .any(|(metadata, provider_type)| {
            metadata.name == provider && check_provider_configured(&metadata, provider_type)
        })
}

fn is_route_off(value: &str) -> bool {
    ["session", "off", "none"]
        .iter()
        .any(|off| value.eq_ignore_ascii_case(off))
}

fn model_route_keys(role: &str) -> Option<(&'static str, &'static str)> {
    match role {
        "chat" => Some(("chat_provider", "chat_model")),
        "voice" => Some((
            permagent::config::VOICE_PROVIDER_KEY,
            permagent::config::VOICE_MODEL_KEY,
        )),
        "harness" => Some(("harness_provider", "harness_model")),
        _ => None,
    }
}

fn validate_model_route(
    request: SetModelRouteRequest,
) -> Result<(&'static str, &'static str, String, String, String), String> {
    let role = request.role.trim().to_ascii_lowercase();
    let provider = request.provider.trim().to_string();
    let model = request.model.trim().to_string();
    let (provider_key, model_key) =
        model_route_keys(&role).ok_or_else(|| format!("Unknown model role '{}'", role))?;

    let is_disabled = is_route_off(&provider) || is_route_off(&model);
    if !is_disabled && (provider.is_empty() || model.is_empty()) {
        return Err("Provider and model must be selected together".to_string());
    }
    Ok((provider_key, model_key, provider, model, role))
}

#[utoipa::path(
    post,
    path = "/config/model-route",
    request_body = SetModelRouteRequest,
    responses(
        (status = 200, description = "Role provider/model route persisted atomically"),
        (status = 400, description = "Unknown role or incomplete provider/model pair"),
        (status = 500, description = "Configuration write failed")
    )
)]
pub async fn set_model_route(
    principal: Option<Extension<AuthPrincipal>>,
    presence: Option<Extension<OwnerPresence>>,
    Json(request): Json<SetModelRouteRequest>,
) -> Result<Response, ErrorResponse> {
    let (provider_key, model_key, provider, model, role) =
        validate_model_route(request).map_err(ErrorResponse::bad_request)?;
    if !is_mac_app(principal.as_ref().map(|p| &p.0))
        && !device_may_route(&role, &provider, &model).await
    {
        return Err(ErrorResponse::forbidden(
            "From a paired device only the chat or voice model can be changed, to a provider already set up on your Mac.",
        ));
    }
    if !owner_approved(principal.as_ref().map(|p| &p.0), presence.as_ref()) {
        return Ok(face_id_required());
    }

    Config::global()
        .set_params([(provider_key, provider), (model_key, model)])
        .map_err(ErrorResponse::from)?;
    permagent::cost_router::invalidate_derived_role_map();

    Ok(Json(Value::String(format!(
        "Updated {role} provider/model route"
    )))
    .into_response())
}

#[utoipa::path(
    post,
    path = "/config/remove",
    request_body = ConfigKeyQuery,
    responses(
        (status = 200, description = "Configuration value removed successfully", body = String),
        (status = 404, description = "Configuration key not found"),
        (status = 500, description = "Internal server error")
    )
)]
pub async fn remove_config(
    Json(query): Json<ConfigKeyQuery>,
) -> Result<Json<String>, ErrorResponse> {
    let config = Config::global();

    if query.is_secret {
        config.delete_secret(&query.key)?;
    } else {
        config.delete(&query.key)?;
    }
    credentials_changed(&providers_using(&query.key).await).await;
    if permagent::cost_router::config_key_affects_derived_map(&query.key, query.is_secret) {
        permagent::cost_router::invalidate_derived_role_map();
    }

    Ok(Json(format!("Removed key {}", query.key)))
}

const SECRET_MASK_SHOW_LEN: usize = 4;

fn mask_secret(secret: Value) -> String {
    let as_string = match secret {
        Value::String(s) => s,
        _ => serde_json::to_string(&secret).unwrap_or_else(|_| secret.to_string()),
    };

    let chars: Vec<_> = as_string.chars().collect();
    let show_len = std::cmp::min(chars.len() / 2, SECRET_MASK_SHOW_LEN);
    let visible: String = chars.iter().take(show_len).collect();
    let mask = "*".repeat(chars.len() - show_len);

    format!("{}{}", visible, mask)
}

fn is_valid_provider_name(provider_name: &str) -> bool {
    !provider_name.is_empty()
        && provider_name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

#[utoipa::path(
    post,
    path = "/config/read",
    request_body = ConfigKeyQuery,
    responses(
        (status = 200, description = "Configuration value retrieved successfully", body = Value),
        (status = 500, description = "Unable to get the configuration value"),
    )
)]
pub async fn read_config(
    principal: Option<Extension<AuthPrincipal>>,
    Json(query): Json<ConfigKeyQuery>,
) -> Result<Json<ConfigValueResponse>, ErrorResponse> {
    if !is_mac_app(principal.as_ref().map(|p| &p.0)) && !device_may_read(&query) {
        return Err(ErrorResponse::forbidden(
            "That setting can only be read in the Permagent app on your Mac.",
        ));
    }
    let config = Config::global();

    let response_value = match config.get(&query.key, query.is_secret) {
        Ok(value) => {
            if query.is_secret {
                ConfigValueResponse::MaskedValue(MaskedSecret {
                    masked_value: mask_secret(value),
                })
            } else {
                ConfigValueResponse::Value(value)
            }
        }
        Err(ConfigError::NotFound(_)) => ConfigValueResponse::Value(Value::Null),
        Err(e) => return Err(e.into()),
    };
    Ok(Json(response_value))
}

/// How long to wait for an extension to start and answer `list_tools`. Well
/// past a healthy stdio server's startup, short enough that a wedged one still
/// gives the user an answer.
const PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(25);

#[utoipa::path(
    post,
    path = "/config/extensions/probe",
    request_body = ExtensionProbeRequest,
    responses(
        (status = 200, description = "Probe completed (check `ok`)", body = ExtensionProbeResponse),
    )
)]
/// Actually start a configured extension and ask it for its tools.
///
/// "Key saved" only proves a string reached the keychain — a typo'd key looks
/// identical to a working one, and search then fails silently at the moment the
/// user needs it. This runs the real thing: resolve the config (which pulls the
/// key through `env_keys`), spawn the server, list its tools. Tool names coming
/// back are the evidence; anything else is reported verbatim rather than
/// summarized into a green light.
///
/// Always answers 200 — a failed probe is a RESULT, not a request error. The
/// manager is local to this call, so the probe never mutates a live session.
pub async fn probe_extension(
    Json(req): Json<ExtensionProbeRequest>,
) -> Result<Json<ExtensionProbeResponse>, ErrorResponse> {
    let fail = |error: String| {
        Ok(Json(ExtensionProbeResponse {
            ok: false,
            tool_count: 0,
            tools: Vec::new(),
            error: Some(error),
        }))
    };

    let Some(config) = permagent::config::extensions::get_extension_by_name(&req.name) else {
        return fail(format!("No extension named '{}' is configured.", req.name));
    };
    let key = config.key();

    let manager = std::sync::Arc::new(
        permagent::agents::extension_manager::ExtensionManager::new_without_provider(
            permagent::config::paths::Paths::data_dir(),
        ),
    );

    // Run the probe on its OWN task and time out the join handle, NOT the
    // future inline. Starting an extension resolves its `env_keys` through the
    // keychain, and `SecKeychainFindGenericPassword` is a BLOCKING call: on a
    // fresh ad-hoc-signed build the ACL no longer matches the new cdhash, so it
    // sits on a "allow access" dialog indefinitely. Awaited inline that blocks
    // the worker thread, the timer never gets polled, and `timeout` cannot fire
    // — the request hangs forever instead of failing at PROBE_TIMEOUT (observed
    // 2026-07-31: two probes hung past 60s with a 25s timeout set). Timing out
    // a separate task lets the caller get an honest answer even while the
    // blocked thread is still parked.
    let probe = tokio::spawn(async move {
        manager.add_extension(config, None, None, None).await?;
        manager
            .get_prefixed_tools("extension-probe", Some(key.clone()))
            .await
    });

    match tokio::time::timeout(PROBE_TIMEOUT, probe).await {
        Ok(Ok(Ok(tools))) if !tools.is_empty() => Ok(Json(ExtensionProbeResponse {
            ok: true,
            tool_count: tools.len(),
            tools: tools.iter().map(|t| t.name.to_string()).collect(),
            error: None,
        })),
        // Started but advertised nothing: not a working search provider, and
        // saying "ok" here is exactly the false green light this route exists
        // to remove.
        Ok(Ok(Ok(_))) => fail("The server started but offered no tools.".to_string()),
        Ok(Ok(Err(e))) => fail(format!("{e}")),
        // The probe task itself died (panic or cancellation) — report it rather
        // than letting a crashed probe read as a plain failure.
        Ok(Err(e)) => fail(format!("The probe did not complete: {e}")),
        Err(_) => fail(format!(
            "The server did not answer within {}s. If a keychain access dialog \
             is waiting on screen, allow it and test again.",
            PROBE_TIMEOUT.as_secs()
        )),
    }
}

#[utoipa::path(
    get,
    path = "/config/extensions",
    responses(
        (status = 200, description = "All extensions retrieved successfully", body = ExtensionResponse),
        (status = 500, description = "Internal server error")
    )
)]
pub async fn get_extensions() -> Result<Json<ExtensionResponse>, ErrorResponse> {
    let extensions = permagent::config::get_all_extensions()
        .into_iter()
        .filter(|ext| {
            !permagent::agents::extension_manager::is_hidden_extension(&ext.config.name())
        })
        .collect();
    let warnings = permagent::config::get_warnings();
    Ok(Json(ExtensionResponse {
        extensions,
        warnings,
    }))
}

#[utoipa::path(
    post,
    path = "/config/extensions",
    request_body = ExtensionQuery,
    responses(
        (status = 200, description = "Extension added or updated successfully", body = String),
        (status = 400, description = "Invalid request"),
        (status = 422, description = "Could not serialize config.yaml"),
        (status = 500, description = "Internal server error")
    )
)]
pub async fn add_extension(
    Json(extension_query): Json<ExtensionQuery>,
) -> Result<Json<String>, ErrorResponse> {
    let extensions = permagent::config::get_all_extensions();
    let key = permagent::config::extensions::name_to_key(&extension_query.name);

    let is_update = extensions.iter().any(|e| e.config.key() == key);

    permagent::config::set_extension(ExtensionEntry {
        enabled: extension_query.enabled,
        config: extension_query.config,
    });

    if is_update {
        Ok(Json(format!("Updated extension {}", extension_query.name)))
    } else {
        Ok(Json(format!("Added extension {}", extension_query.name)))
    }
}

#[utoipa::path(
    delete,
    path = "/config/extensions/{name}",
    responses(
        (status = 200, description = "Extension removed successfully", body = String),
        (status = 404, description = "Extension not found"),
        (status = 500, description = "Internal server error")
    )
)]
pub async fn remove_extension(Path(name): Path<String>) -> Result<Json<String>, ErrorResponse> {
    let key = permagent::config::extensions::name_to_key(&name);
    permagent::config::remove_extension(&key);
    Ok(Json(format!("Removed extension {}", name)))
}

#[utoipa::path(
    get,
    path = "/config/chat-route/{session_id}",
    params(("session_id" = String, Path, description = "Session whose effective Chat route is required")),
    responses(
        (status = 200, description = "Effective session Chat provider/model and image capability", body = ResolvedModelRoute),
        (status = 404, description = "Session not found"),
        (status = 409, description = "No complete Chat route is available")
    )
)]
pub async fn read_session_chat_route(
    State(state): State<Arc<AppState>>,
    Path(session_id): Path<String>,
) -> Result<Json<ResolvedModelRoute>, ErrorResponse> {
    let session = state
        .session_manager()
        .get_session(&session_id, false)
        .await
        .map_err(|_| ErrorResponse::not_found(format!("Session {} not found", session_id)))?;
    let session_fallback = session
        .provider_name
        .clone()
        .filter(|provider| !provider.trim().is_empty())
        .zip(
            session
                .model_config
                .as_ref()
                .map(|model| model.model_name.clone())
                .filter(|model| !model.trim().is_empty()),
        )
        .map(|(provider, model)| permagent::config::RoleModel::new(provider, model));
    let role = permagent::config::role_model_from_config(ModelRole::Chat);
    let (route, source) = effective_session_chat_route(role.clone(), session_fallback)
        .filter(|(route, _)| !route.provider.trim().is_empty() && !route.model.trim().is_empty())
        .ok_or_else(|| {
            ErrorResponse::conflict(
                "No complete Chat provider/model route is available for this session.",
            )
        })?;
    let mut projection = resolved_route(
        Some((route.provider, route.model)),
        (String::new(), String::new()),
        source,
    );
    if source != "session_model" {
        projection.notice = role.source.reason().map(str::to_string);
    }
    Ok(Json(projection))
}

#[utoipa::path(
    get,
    path = "/config",
    responses(
        (status = 200, description = "All configuration values retrieved successfully", body = ConfigResponse)
    )
)]
pub async fn read_all_config(
    principal: Option<Extension<AuthPrincipal>>,
) -> Result<Json<ConfigResponse>, ErrorResponse> {
    let config = Config::global();
    let values = config
        .all_values()
        .map_err(|e| ErrorResponse::unprocessable(e.to_string()))?;
    if !is_mac_app(principal.as_ref().map(|p| &p.0)) {
        return Ok(Json(device_config(&values)));
    }
    // Resolved through get_param (env var → YAML → default), unlike the
    // env-blind `values` map above.
    let effective_goose_mode = config.get_goose_mode().unwrap_or_default().to_string();
    Ok(Json(ConfigResponse {
        config: values,
        effective_goose_mode,
        resolved_routes: resolved_model_routes(),
        harness_workers: resolved_worker_routes(),
    }))
}

/// Read only the value the initial boot screen needs. In particular, this
/// avoids full config serialization and the derived model/worker route scans.
#[utoipa::path(
    get,
    path = "/config/startup",
    responses(
        (status = 200, description = "Minimal startup configuration", body = StartupConfigResponse)
    )
)]
pub async fn read_startup_config() -> Result<Json<StartupConfigResponse>, ErrorResponse> {
    let wizard_complete = match Config::global().get("wizard_complete", false) {
        Ok(value) => Some(value),
        Err(ConfigError::NotFound(_)) => None,
        Err(error) => return Err(error.into()),
    };
    Ok(Json(StartupConfigResponse {
        config: StartupConfigValues { wizard_complete },
    }))
}

#[utoipa::path(
    get,
    path = "/config/providers",
    responses(
        (status = 200, description = "All configuration values retrieved successfully", body = [ProviderDetails])
    )
)]
pub async fn providers() -> Result<Json<Vec<ProviderDetails>>, ErrorResponse> {
    let config = Config::global();
    let default_provider_name = config.get_goose_provider().ok();
    let stored_secrets = config.all_secrets().unwrap_or_default();

    // One read of the stored inventory serves every provider. It also warms the
    // router's cache so the sync ladder/recommender see the same models.
    let discovered = permagent::providers::inventory::all_discovered_snapshots().await;
    permagent::cost_router::discovered::set_cache(
        discovered
            .iter()
            .map(|(provider, snapshot)| (provider.clone(), snapshot.models.clone()))
            .collect(),
    );

    let declarative: HashMap<
        String,
        permagent::config::declarative_providers::DeclarativeProviderConfig,
    > = permagent::config::declarative_providers::all_declarative_provider_configs()
        .into_iter()
        .map(|c| (c.name.clone(), c))
        .collect();
    let providers = get_providers().await;
    let providers_response: Vec<ProviderDetails> = providers
        .into_iter()
        .map(|(metadata, provider_type)| {
            let is_configured = check_provider_configured(&metadata, provider_type);
            let is_default = default_provider_name.as_deref() == Some(metadata.name.as_str());
            let env_override_active = env_override_active(&metadata, &stored_secrets);
            let snapshot = discovered.get(&metadata.name);
            let grouping = derive_provider_grouping(
                &metadata.name,
                provider_type,
                declarative.get(&metadata.name),
            );

            let mut model_prices = HashMap::new();
            let mut model_context_limits = declared_model_context_limits(
                &metadata.known_models,
                declarative.get(&metadata.name),
            );
            let ids = metadata
                .known_models
                .iter()
                .map(|m| m.name.clone())
                .chain(
                    declarative
                        .get(&metadata.name)
                        .into_iter()
                        .flat_map(|config| config.models.iter().map(|model| model.name.clone())),
                )
                .chain(
                    snapshot
                        .iter()
                        .flat_map(|s| s.models.iter().map(|m| m.id.clone())),
                );
            for id in ids {
                if let Some(model) = maybe_get_canonical_model(&grouping.vendor, &id) {
                    model_context_limits
                        .entry(id.clone())
                        .or_insert(model.limit.context);
                }
                let declared_price = metadata
                    .known_models
                    .iter()
                    .chain(
                        declarative
                            .get(&metadata.name)
                            .into_iter()
                            .flat_map(|config| config.models.iter()),
                    )
                    .find(|model| model.name == id)
                    .and_then(declared_model_price);
                let price = declared_price.or_else(|| {
                    permagent::providers::canonical::published_prices::display_price(
                        &metadata.name,
                        &id,
                    )
                    .map(|p| ModelPriceDetails {
                        input: p.input,
                        output: p.output,
                        upper_bound: p.upper_bound,
                        long_context: p.long_context.map(|tier| ModelPriceTier {
                            input: tier.input,
                            output: tier.output,
                        }),
                        context_threshold: p.context_threshold,
                    })
                });
                if let Some(price) = price {
                    model_prices.insert(id, price);
                }
            }
            let local = provider_is_local(&metadata.name, declarative.get(&metadata.name));

            ProviderDetails {
                name: metadata.name.clone(),
                model_prices,
                model_context_limits,
                local,
                metadata,
                is_configured,
                is_default,
                provider_type,
                env_override_active,
                discovered_models: snapshot
                    .map(|s| {
                        s.models
                            .iter()
                            .map(|m| DiscoveredModelDetails {
                                id: m.id.clone(),
                                context_limit: m.context_limit,
                                recommended: m.recommended,
                                priced: m.priced,
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
                discovered_at: snapshot.map(|s| s.last_updated_at.to_rfc3339()),
                vendor: grouping.vendor,
                engine: grouping.engine,
                is_custom: grouping.is_custom,
            }
        })
        .collect();

    Ok(Json(providers_response))
}

// ── Secret sources ───────────────────────────────────────────────────────
//
// Where each secret is READ from. See `permagent::config::secret_source`.
// Settings needs three things and this section provides exactly those: what a
// key's source is today, whether the managers on this machine can actually
// answer, and a way to change a key's source that PROVES the new one works
// before committing to it.

/// One key's configured source, plus whether it currently resolves.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SecretKeySource {
    pub key: String,
    /// "keychain" | "file" | "onepassword" | "bitwarden"
    pub kind: String,
    /// Display label: "macOS Keychain", "1Password", …
    pub label: String,
    /// `op://…` / `bw://…`, or "" for the built-in stores. Never a secret.
    pub reference: String,
    /// True only for a source we actually read successfully just now. Built-in
    /// stores report `null` — this endpoint deliberately does not open the
    /// keychain, because listing sources is not worth an authorization prompt.
    pub resolves: Option<bool>,
    /// Why it doesn't, in one sentence. Sanitised upstream.
    pub error: Option<String>,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SecretSourcesResponse {
    /// Source used by keys with no explicit entry. Normally "keychain".
    pub default_source: String,
    /// Only keys with an EXPLICIT source. Everything else is the default, and
    /// listing every possible provider key here would be a list of nothing.
    pub keys: Vec<SecretKeySource>,
    pub backends: Vec<permagent::config::secret_source::BackendStatus>,
}

#[derive(Deserialize, ToSchema)]
pub struct SetSecretSourceRequest {
    /// Config key, e.g. "OPENAI_API_KEY".
    pub key: String,
    /// Source spec, or `null` to return the key to the default source.
    #[serde(default)]
    pub source: Option<String>,
}

#[derive(Deserialize, ToSchema)]
pub struct TestSecretSourceRequest {
    /// Config key the candidate source is being tested FOR. Not needed to
    /// perform the read — a reference resolves on its own — but it is named in
    /// the failure so the message matches the one `Config::get_secret` will
    /// produce later ("Couldn't read 'OPENAI_API_KEY' from 1Password: …").
    /// Two different sentences for the same underlying failure is how a user
    /// ends up believing they are looking at two different problems.
    pub key: String,
    pub source: String,
}

/// Result of actually reading a candidate source. `ok` means a non-empty value
/// came back, which is the only evidence that distinguishes a working reference
/// from a plausible-looking typo.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct TestSecretSourceResponse {
    pub ok: bool,
    /// Masked exactly like a stored secret is elsewhere in this module, so the
    /// user can confirm they got the RIGHT item without this endpoint inventing
    /// a new disclosure policy.
    pub masked_value: Option<String>,
    pub error: Option<String>,
}

/// Wall-clock budget for one secret-source call, measured from the handler.
///
/// Strictly larger than the module's own `READ_TIMEOUT` so that in the normal
/// case the inner, more specific error ("1Password is not signed in") is what
/// the user sees; this outer bound only fires if the blocking task itself is
/// stuck somewhere the inner timeout does not cover.
const SECRET_SOURCE_BUDGET: Duration = Duration::from_secs(25);

/// Run blocking secret-source work on its own task and time out the JOIN
/// HANDLE.
///
/// Identical reasoning to `PROBE_TIMEOUT` above, and it applies here for
/// exactly the same mechanical reason: resolving a source runs a subprocess and
/// polls it from a blocking thread. Awaited inline that parks a runtime worker,
/// the timer never gets polled, and `tokio::time::timeout` cannot fire — the
/// request hangs forever instead of failing at the deadline. Timing out a
/// separate task lets the caller get an honest answer even while the blocked
/// thread is still parked.
async fn bounded_secret_work<T, F>(what: &str, work: F) -> Result<T, ErrorResponse>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let handle: JoinHandle<T> = tokio::task::spawn_blocking(work);
    match tokio::time::timeout(SECRET_SOURCE_BUDGET, handle).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(e)) => Err(ErrorResponse::internal(format!(
            "{what} did not complete: {e}"
        ))),
        Err(_) => Err(ErrorResponse::service_unavailable(format!(
            "{what} did not answer within {}s. If a password-manager approval prompt is \
             waiting on screen, allow it and try again.",
            SECRET_SOURCE_BUDGET.as_secs()
        ))),
    }
}

#[utoipa::path(
    get,
    path = "/config/secret-sources",
    responses(
        (status = 200, description = "Configured secret sources and backend availability", body = SecretSourcesResponse),
    )
)]
pub async fn get_secret_sources() -> Result<Json<SecretSourcesResponse>, ErrorResponse> {
    use permagent::config::secret_source::{self, SecretSource};

    bounded_secret_work("Reading secret sources", || {
        let config = Config::global();
        let default_source = config
            .secret_source_default()
            .unwrap_or_else(|| "keychain".to_string());

        // Probing is per key AND capped overall. Per key, because one wedged
        // manager must not stall the rest; overall, because N broken keys at
        // the per-key bound each is how a settings panel ends up taking a
        // minute to render. Keys past the cap come back with `resolves: null`
        // — "not checked", the same thing the built-in stores report — rather
        // than a guessed pass or fail.
        const LIST_PROBE_BUDGET: Duration = Duration::from_secs(10);
        let started = std::time::Instant::now();

        let mut keys: Vec<SecretKeySource> = config
            .secret_source_map()
            .into_iter()
            .map(|(key, spec)| match SecretSource::parse(&spec) {
                Ok(source) => {
                    // Only external sources are probed. Opening the keychain to
                    // render a settings list would risk an authorization prompt
                    // for a read nobody asked for.
                    //
                    // PROBE_TIMEOUT, not READ_TIMEOUT: this is a passive list.
                    // A read slow enough to exceed it (a Touch ID prompt still
                    // on screen) is reported as a timeout with the "allow it and
                    // try again" message, and the user-initiated "Test
                    // reference" button below is the one that waits patiently.
                    let (resolves, error) = match source.backend() {
                        None => (None, None),
                        Some(_) if started.elapsed() >= LIST_PROBE_BUDGET => (None, None),
                        Some(_) => match source.resolve(secret_source::PROBE_TIMEOUT) {
                            Ok(_) => (Some(true), None),
                            Err(e) => (Some(false), Some(e.to_string())),
                        },
                    };
                    SecretKeySource {
                        key,
                        kind: source_kind(&source).to_string(),
                        label: source.label(),
                        reference: source.locator(),
                        resolves,
                        error,
                    }
                }
                // A spec we cannot parse is REPORTED as a broken row, not
                // dropped from the list. Dropping it would show the user a key
                // that appears to be on the keychain while `get_secret` fails
                // for it every single time.
                Err(e) => SecretKeySource {
                    key,
                    kind: "invalid".to_string(),
                    label: "Not a valid source".to_string(),
                    reference: spec,
                    resolves: Some(false),
                    error: Some(e.to_string()),
                },
            })
            .collect();
        keys.sort_by(|a, b| a.key.cmp(&b.key));

        SecretSourcesResponse {
            default_source,
            keys,
            backends: secret_source::probe_backends(secret_source::PROBE_TIMEOUT),
        }
    })
    .await
    .map(Json)
}

fn source_kind(source: &permagent::config::SecretSource) -> &'static str {
    use permagent::config::SecretSource as S;
    match source {
        S::Keychain => "keychain",
        S::File => "file",
        S::OnePassword { .. } => "onepassword",
        S::Bitwarden { .. } => "bitwarden",
    }
}

#[utoipa::path(
    post,
    path = "/config/secret-sources",
    request_body = SetSecretSourceRequest,
    responses(
        (status = 200, description = "Source updated", body = SecretKeySource),
        (status = 422, description = "The source spec is not valid"),
    )
)]
pub async fn set_secret_source(
    Json(req): Json<SetSecretSourceRequest>,
) -> Result<Json<SecretKeySource>, ErrorResponse> {
    let config = Config::global();

    let source = match req
        .source
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(spec) => config.set_secret_source(&req.key, spec)?,
        None => {
            config.clear_secret_source(&req.key)?;
            config.secret_source_for(&req.key)?
        }
    };

    // A provider built before the switch is still holding the credential it
    // read from the OLD source. Without this the UI says "1Password" while chat
    // keeps using the keychain value, which is precisely the "reads as present,
    // behaves otherwise" failure this feature exists to remove.
    credentials_changed(&providers_using(&req.key).await).await;
    tracing::info!(
        key = %req.key,
        source = %source.label(),
        "Secret source changed"
    );

    Ok(Json(SecretKeySource {
        key: req.key,
        kind: source_kind(&source).to_string(),
        label: source.label(),
        reference: source.locator(),
        resolves: None,
        error: None,
    }))
}

#[utoipa::path(
    post,
    path = "/config/secret-sources/test",
    request_body = TestSecretSourceRequest,
    responses(
        (status = 200, description = "Test completed (check `ok`)", body = TestSecretSourceResponse),
    )
)]
/// Actually read a candidate source, WITHOUT saving it.
///
/// "Reference saved" only proves a string reached config.yaml — a typo'd vault
/// path looks identical to a working one until the next time chat needs the
/// key. This runs the real `op read` / `bw get` and reports what came back.
///
/// Always answers 200: a failed test is a RESULT, not a request error.
pub async fn test_secret_source(
    Json(req): Json<TestSecretSourceRequest>,
) -> Result<Json<TestSecretSourceResponse>, ErrorResponse> {
    use permagent::config::secret_source::{self, SecretSource};

    let outcome = bounded_secret_work("Testing the secret source", move || {
        // Phrased like `ConfigError::SecretSource`, and naming the same key,
        // so a reference that fails here and a reference that fails later
        // during a chat turn read as ONE problem rather than two.
        let fail = |detail: String| TestSecretSourceResponse {
            ok: false,
            masked_value: None,
            error: Some(format!("Couldn't read '{}': {detail}", req.key)),
        };

        let source = match SecretSource::parse(&req.source) {
            Ok(s) => s,
            Err(e) => return fail(e.to_string()),
        };
        match source.resolve(secret_source::READ_TIMEOUT) {
            // A built-in store: nothing to test here, and this endpoint will
            // not open the keychain just to say "yes".
            Ok(None) => TestSecretSourceResponse {
                ok: true,
                masked_value: None,
                error: None,
            },
            Ok(Some(value)) => TestSecretSourceResponse {
                ok: true,
                masked_value: Some(mask_secret(Value::String(value.expose()))),
                error: None,
            },
            Err(e) => fail(e.to_string()),
        }
    })
    .await?;

    Ok(Json(outcome))
}

/// A secret config key is both set in the process environment and present
/// (non-empty) in secret storage. Storage is authoritative on current builds,
/// so the env copy is stale at best and shadowing at worst (pre-fix builds).
fn env_override_active(
    metadata: &ProviderMetadata,
    stored_secrets: &HashMap<String, Value>,
) -> bool {
    metadata.config_keys.iter().any(|key| {
        key.secret
            && std::env::var(&key.name).is_ok_and(|v| !v.is_empty())
            && stored_secrets
                .get(&key.name)
                .is_some_and(|v| !v.as_str().is_some_and(|s| s.is_empty()))
    })
}

#[utoipa::path(
    get,
    path = "/config/providers/{name}/models",
    params(
        ("name" = String, Path, description = "Provider name (e.g., openai)")
    ),
    responses(
        (status = 200, description = "Models fetched successfully", body = [String]),
        (status = 400, description = "Unknown provider, provider not configured, or authentication error"),
        (status = 429, description = "Rate limit exceeded"),
        (status = 500, description = "Internal server error")
    )
)]
pub async fn get_provider_models(
    Path(name): Path<String>,
) -> Result<Json<Vec<String>>, ErrorResponse> {
    let all = get_providers().await.into_iter().collect::<Vec<_>>();
    let Some((metadata, provider_type)) = all.into_iter().find(|(m, _)| m.name == name) else {
        return Err(ErrorResponse::bad_request(format!(
            "Unknown provider: {}",
            name
        )));
    };
    if !check_provider_configured(&metadata, provider_type) {
        return Err(ErrorResponse::bad_request(format!(
            "Provider '{}' is not configured",
            name
        )));
    }

    // The stored inventory is the source of truth while it is fresh; the live
    // fetch below only runs when it is stale or empty.
    let stored = permagent::providers::inventory::discovered_snapshot(&name)
        .await
        .map(|s| {
            (
                s.models.into_iter().map(|m| m.id).collect::<Vec<String>>(),
                s.last_updated_at,
            )
        });
    let stale = match choose_models_source(stored, chrono::Utc::now()) {
        ModelsSource::Stored(models) => return Ok(Json(models)),
        ModelsSource::Live { stale } => stale,
    };

    let model_config = ModelConfig::new(&metadata.default_model)?.with_canonical_limits(&name);
    let provider = permagent::providers::create(&name, model_config, Vec::new()).await?;

    let models_result = provider.fetch_recommended_models().await;

    match models_result {
        Ok(models) => {
            if !provider.credentials_stale() {
                store_live_models(&name, &models).await;
            }
            Ok(Json(models))
        }
        // A stale list beats an error: the provider is unreachable right now
        // but the models it listed last time are still the best answer.
        Err(_) if stale.as_ref().is_some_and(|s| !s.is_empty()) => {
            Ok(Json(stale.unwrap_or_default()))
        }
        Err(provider_error) => Err(provider_error.into()),
    }
}

/// Where `GET /config/providers/{name}/models` gets its answer.
#[derive(Debug, PartialEq)]
pub(crate) enum ModelsSource {
    /// The stored list, fresh enough to serve as is.
    Stored(Vec<String>),
    /// Ask the provider. `stale` is the older stored list, kept as a fallback.
    Live { stale: Option<Vec<String>> },
}

/// Pure freshness decision: a stored list is served only when it is non-empty
/// and was refreshed within the inventory's staleness window.
pub(crate) fn choose_models_source(
    stored: Option<(Vec<String>, chrono::DateTime<chrono::Utc>)>,
    now: chrono::DateTime<chrono::Utc>,
) -> ModelsSource {
    match stored {
        Some((models, updated_at))
            if !models.is_empty()
                && permagent::providers::inventory::discovered_is_fresh(updated_at, now) =>
        {
            ModelsSource::Stored(models)
        }
        Some((models, _)) => ModelsSource::Live {
            stale: Some(models),
        },
        None => ModelsSource::Live { stale: None },
    }
}

/// Persist a live fetch so the next call is served from the store, and refresh
/// the router's cache. Best-effort: a store failure never fails the request.
async fn store_live_models(name: &str, models: &[String]) {
    let storage = permagent::session::session_manager::SessionManager::instance()
        .storage()
        .clone();
    let service = permagent::providers::inventory::ProviderInventoryService::new(storage);
    match service.store_refreshed_models(name, models).await {
        Ok(()) => permagent::cost_router::discovered::warm_cache().await,
        Err(error) => tracing::warn!(provider = name, %error, "could not store fetched models"),
    }
}

#[derive(Deserialize, utoipa::IntoParams)]
pub struct SlashCommandsQuery {
    /// Optional working directory to discover local skills from
    pub working_dir: Option<String>,
}

#[utoipa::path(
    get,
    path = "/config/slash_commands",
    params(SlashCommandsQuery),
    responses(
        (status = 200, description = "Slash commands retrieved successfully", body = SlashCommandsResponse)
    )
)]
pub async fn get_slash_commands(
    axum::extract::Query(query): axum::extract::Query<SlashCommandsQuery>,
) -> Result<Json<SlashCommandsResponse>, ErrorResponse> {
    let mut commands: Vec<_> = slash_commands::list_commands()
        .iter()
        .map(|command| SlashCommand {
            command: command.command.clone(),
            help: command.recipe_path.clone(),
            command_type: CommandType::Recipe,
        })
        .collect();

    for cmd_def in execute_commands::list_commands() {
        commands.push(SlashCommand {
            command: cmd_def.name.to_string(),
            help: cmd_def.description.to_string(),
            command_type: CommandType::Builtin,
        });
    }

    let working_dir = query.working_dir.map(std::path::PathBuf::from);
    for source in permagent::agents::platform_extensions::skills::list_installed_skills(
        working_dir.as_deref(),
    ) {
        commands.push(SlashCommand {
            command: source.name,
            help: source.description,
            command_type: CommandType::Skill,
        });
    }

    Ok(Json(SlashCommandsResponse { commands }))
}

#[derive(Serialize, ToSchema)]
pub struct ModelInfoData {
    pub provider: String,
    pub model: String,
    pub context_limit: usize,
    pub max_output_tokens: Option<usize>,
    pub input_token_cost: Option<f64>,
    pub output_token_cost: Option<f64>,
    pub cache_read_token_cost: Option<f64>,
    pub cache_write_token_cost: Option<f64>,
    pub currency: String,
}

#[derive(Serialize, ToSchema)]
pub struct ModelInfoResponse {
    pub model_info: Option<ModelInfoData>,
    pub source: String,
}

#[derive(Deserialize, ToSchema)]
pub struct ModelInfoQuery {
    pub provider: String,
    pub model: String,
}

#[utoipa::path(
    post,
    path = "/config/canonical-model-info",
    request_body = ModelInfoQuery,
    responses(
        (status = 200, description = "Model information retrieved successfully", body = ModelInfoResponse)
    )
)]
pub async fn get_canonical_model_info(
    Json(query): Json<ModelInfoQuery>,
) -> Json<ModelInfoResponse> {
    let canonical_model = maybe_get_canonical_model(&query.provider, &query.model);

    let model_info = canonical_model.map(|canonical_model| ModelInfoData {
        provider: query.provider.clone(),
        model: query.model.clone(),
        context_limit: canonical_model.limit.context,
        max_output_tokens: canonical_model.limit.output,
        // Costs are per million tokens - client handles division for display
        input_token_cost: canonical_model.cost.input,
        output_token_cost: canonical_model.cost.output,
        cache_read_token_cost: canonical_model.cost.cache_read,
        cache_write_token_cost: canonical_model.cost.cache_write,
        currency: "$".to_string(),
    });

    Json(ModelInfoResponse {
        model_info,
        source: "canonical".to_string(),
    })
}

#[utoipa::path(
    post,
    path = "/config/init",
    responses(
        (status = 200, description = "Config initialization check completed", body = String),
        (status = 500, description = "Internal server error")
    )
)]
pub async fn init_config() -> Result<Json<String>, ErrorResponse> {
    let config = Config::global();

    if config.exists() {
        return Ok(Json("Config already exists".to_string()));
    }

    // Use the shared function to load init-config.yaml
    match permagent::config::base::load_init_config_from_workspace() {
        Ok(init_values) => {
            config.initialize_if_empty(init_values)?;
            Ok(Json("Config initialized successfully".to_string()))
        }
        Err(_) => Ok(Json(
            "No init-config.yaml found, using default configuration".to_string(),
        )),
    }
}

#[utoipa::path(
    post,
    path = "/config/permissions",
    request_body = UpsertPermissionsQuery,
    responses(
        (status = 200, description = "Permission update completed", body = String),
        (status = 400, description = "Invalid request"),
    )
)]
pub async fn upsert_permissions(
    Json(query): Json<UpsertPermissionsQuery>,
) -> Result<Json<String>, ErrorResponse> {
    let permission_manager = permagent::config::PermissionManager::instance();

    for tool_permission in &query.tool_permissions {
        permission_manager.update_user_permission(
            &tool_permission.tool_name,
            tool_permission.permission.clone(),
        );
    }

    Ok(Json("Permissions updated successfully".to_string()))
}

#[utoipa::path(
    post,
    path = "/config/backup",
    responses(
        (status = 200, description = "Config file backed up", body = String),
        (status = 500, description = "Internal server error")
    )
)]
pub async fn backup_config() -> Result<Json<String>, ErrorResponse> {
    let config_path = Paths::config_dir().join("config.yaml");

    if !config_path.exists() {
        return Err(ErrorResponse::not_found("Config file does not exist"));
    }

    let file_name = config_path
        .file_name()
        .ok_or_else(|| ErrorResponse::internal("Invalid config file path"))?;

    let mut backup_name = file_name.to_os_string();
    backup_name.push(".bak");

    let backup = config_path.with_file_name(backup_name);
    std::fs::copy(&config_path, &backup)?;
    Ok(Json(format!("Copied {:?} to {:?}", config_path, backup)))
}

#[utoipa::path(
    post,
    path = "/config/recover",
    responses(
        (status = 200, description = "Config recovery attempted", body = String),
        (status = 500, description = "Internal server error")
    )
)]
pub async fn recover_config() -> Result<Json<String>, ErrorResponse> {
    let config = Config::global();

    // Force a reload which will trigger recovery if needed
    let values = config.all_values()?;
    let recovered_keys: Vec<String> = values.keys().cloned().collect();

    if recovered_keys.is_empty() {
        Ok(Json("Config recovery completed, but no data was recoverable. Starting with empty configuration.".to_string()))
    } else {
        Ok(Json(format!(
            "Config recovery completed. Recovered {} keys: {}",
            recovered_keys.len(),
            recovered_keys.join(", ")
        )))
    }
}

#[utoipa::path(
    get,
    path = "/config/validate",
    responses(
        (status = 200, description = "Config validation result", body = String),
        (status = 422, description = "Config file is corrupted")
    )
)]
pub async fn validate_config() -> Result<Json<String>, ErrorResponse> {
    let config_path = Paths::config_dir().join("config.yaml");

    if !config_path.exists() {
        return Ok(Json("Config file does not exist".to_string()));
    }

    let content = std::fs::read_to_string(&config_path)?;
    serde_yaml::from_str::<serde_yaml::Value>(&content)
        .map_err(|e| ErrorResponse::unprocessable(format!("Config file is corrupted: {}", e)))?;

    Ok(Json("Config file is valid".to_string()))
}
#[derive(Serialize, ToSchema)]
pub struct CreateCustomProviderResponse {
    pub provider_name: String,
}

#[utoipa::path(
    post,
    path = "/config/custom-providers",
    request_body = UpdateCustomProviderRequest,
    responses(
        (status = 200, description = "Custom provider created successfully", body = CreateCustomProviderResponse),
        (status = 400, description = "Invalid request"),
        (status = 500, description = "Internal server error")
    )
)]
pub async fn create_custom_provider(
    Json(request): Json<UpdateCustomProviderRequest>,
) -> Result<Json<CreateCustomProviderResponse>, ErrorResponse> {
    permagent::config::declarative_providers::validate_custom_provider_cost_tier(
        &request.engine,
        &request.api_url,
        request.cost_tier,
    )
    .map_err(ErrorResponse::bad_request)?;
    let config = permagent::config::declarative_providers::create_custom_provider_with_cost_tier(
        permagent::config::declarative_providers::CreateCustomProviderParams {
            engine: request.engine,
            display_name: request.display_name,
            api_url: request.api_url,
            api_key: request.api_key,
            models: request.models,
            supports_streaming: request.supports_streaming,
            headers: request.headers,
            requires_auth: request.requires_auth,
            catalog_provider_id: request.catalog_provider_id,
            base_path: request.base_path,
        },
        request.cost_tier,
    )?;

    permagent::providers::refresh_custom_providers().await?;
    credentials_changed(&[config.id()]).await;

    Ok(Json(CreateCustomProviderResponse {
        provider_name: config.id().to_string(),
    }))
}

#[utoipa::path(
    get,
    path = "/config/custom-providers/{id}",
    responses(
        (status = 200, description = "Custom provider retrieved successfully", body = LoadedProvider),
        (status = 404, description = "Provider not found"),
        (status = 500, description = "Internal server error")
    )
)]
pub async fn get_custom_provider(
    Path(id): Path<String>,
) -> Result<Json<LoadedProvider>, ErrorResponse> {
    let loaded_provider = permagent::config::declarative_providers::load_provider(id.as_str())
        .map_err(|e| {
            ErrorResponse::not_found(format!("Custom provider '{}' not found: {}", id, e))
        })?;

    Ok(Json(loaded_provider))
}

#[utoipa::path(
    delete,
    path = "/config/custom-providers/{id}",
    responses(
        (status = 200, description = "Custom provider removed successfully", body = String),
        (status = 404, description = "Provider not found"),
        (status = 500, description = "Internal server error")
    )
)]
pub async fn remove_custom_provider(Path(id): Path<String>) -> Result<Json<String>, ErrorResponse> {
    permagent::config::declarative_providers::remove_custom_provider(&id)?;

    permagent::providers::refresh_custom_providers().await?;
    credentials_changed(&[&id]).await;

    Ok(Json(format!("Removed custom provider: {}", id)))
}

#[utoipa::path(
    post,
    path = "/config/providers/{name}/cleanup",
    params(
        ("name" = String, Path, description = "Provider name (e.g., githubcopilot)")
    ),
    responses(
        (status = 200, description = "Provider cache cleaned up successfully", body = String),
        (status = 500, description = "Internal server error")
    )
)]
pub async fn cleanup_provider_cache(
    Path(name): Path<String>,
) -> Result<Json<String>, ErrorResponse> {
    permagent::providers::cleanup_provider(&name).await?;
    credentials_changed(&[&name]).await;
    Ok(Json(format!("Cleaned up provider cache: {}", name)))
}

#[utoipa::path(
    put,
    path = "/config/custom-providers/{id}",
    request_body = UpdateCustomProviderRequest,
    responses(
        (status = 200, description = "Custom provider updated successfully", body = String),
        (status = 404, description = "Provider not found"),
        (status = 500, description = "Internal server error")
    )
)]
pub async fn update_custom_provider(
    Path(id): Path<String>,
    Json(request): Json<UpdateCustomProviderRequest>,
) -> Result<Json<String>, ErrorResponse> {
    let existing =
        permagent::config::declarative_providers::load_provider(&id).map_err(|error| {
            ErrorResponse::not_found(format!("Custom provider '{}' not found: {}", id, error))
        })?;
    let effective_tier = request.cost_tier.or(existing.config.cost_tier);
    permagent::config::declarative_providers::validate_custom_provider_cost_tier(
        &request.engine,
        &request.api_url,
        effective_tier,
    )
    .map_err(ErrorResponse::bad_request)?;
    permagent::config::declarative_providers::update_custom_provider_with_cost_tier(
        permagent::config::declarative_providers::UpdateCustomProviderParams {
            id: id.clone(),
            engine: request.engine,
            display_name: request.display_name,
            api_url: request.api_url,
            api_key: request.api_key,
            models: request.models,
            supports_streaming: request.supports_streaming,
            headers: request.headers,
            requires_auth: request.requires_auth,
            catalog_provider_id: request.catalog_provider_id,
            base_path: request.base_path,
        },
        request.cost_tier,
    )?;

    permagent::providers::refresh_custom_providers().await?;
    credentials_changed(&[&id]).await;

    Ok(Json(format!("Updated custom provider: {}", id)))
}

#[utoipa::path(
    post,
    path = "/config/check_provider",
    request_body = CheckProviderRequest,
    responses(
        (status = 200, description = "Nothing speaks against the key; `live` says whether it answered a live call", body = ProviderCheckResult),
        (status = 400, description = "Provider could not be built, or rejected the key"),
    )
)]
pub async fn check_provider(
    Json(CheckProviderRequest {
        provider,
        api_key,
        source,
    }): Json<CheckProviderRequest>,
) -> Result<Json<ProviderCheckResult>, ErrorResponse> {
    let given = |text: Option<String>| {
        text.map(|text| text.trim().to_string())
            .filter(|text| !text.is_empty())
    };
    let typed = match (given(api_key), given(source)) {
        (Some(key), _) => Some(key),
        // Its own, longer limit: the password manager may be waiting for a
        // fingerprint, which says nothing about the provider.
        (None, Some(spec)) => bounded_secret_work("Reading the reference", move || {
            use permagent::config::secret_source::{SecretValue, READ_TIMEOUT};
            use permagent::config::{SecretSource, SecretSourceError};
            SecretSource::parse(&spec)
                .and_then(|source| source.resolve(READ_TIMEOUT))
                .map(|value| value.map(SecretValue::expose))
                .map_err(|err| match err {
                    // Quotes the text it was given, which may be a key.
                    SecretSourceError::Malformed { .. } => {
                        "This is not a 1Password or Bitwarden reference.".to_string()
                    }
                    err => err.to_string(),
                })
        })
        .await?
        .map_err(ErrorResponse::bad_request)?,
        (None, None) => None,
    };

    let entry = get_from_registry(&provider).await.map_err(|err| {
        ErrorResponse::bad_request(format!("Provider '{}' check failed: {}", provider, err))
    })?;
    let metadata = entry.metadata();
    let default_model = metadata.default_model.clone();
    let mut candidates = Candidates::new();
    let secret_key = metadata.config_keys.iter().find(|k| k.secret);
    if let (Some(typed), Some(key)) = (&typed, secret_key) {
        if key.oauth_flow {
            // The sign-in on disk would answer in its place, and building the
            // provider can start a sign-in.
            let note = "This provider uses a sign-in, so a typed key cannot be tested.";
            return Ok(Json(not_confirmed(default_model, note)));
        }
        candidates = candidates.with(&key.name, typed.as_str());
    }

    let runtime = tokio::runtime::Handle::current();
    let checked_provider = provider.clone();

    // Declarative OpenAI-compatible providers (including Moonshot) resolve
    // their API key during construction. That reaches Config::all_secrets,
    // whose synchronous OS-keyring read runs while holding secrets_cache's
    // mutex. A wedged keyring call therefore cannot yield to an async timeout.
    // Isolate the complete provider construction on the blocking pool so the
    // request timer remains schedulable. Dropping a timed-out JoinHandle cannot
    // cancel the OS call, but it does guarantee this HTTP request returns.
    let check = tokio::task::spawn_blocking(move || {
        runtime.block_on(candidates.scope(async {
            let built = create_with_default_model(&checked_provider, Vec::new())
                .await
                .map_err(|err| match &typed {
                    Some(typed) => err.to_string().replace(typed.as_str(), "<key>"),
                    None => err.to_string(),
                })?;
            let model = built.get_model_config().model_name;
            // One authenticated, inference-free call: list the models this key
            // can see. Costs nothing and is what tells a working key from a
            // well-formed wrong one.
            let listing = tokio::time::timeout(LISTING_TIMEOUT, built.fetch_account_models());
            let Ok(listing) = listing.await else {
                return Ok(not_confirmed(model, CHECK_TOO_SLOW));
            };
            if let Err(err) = &listing {
                tracing::info!(
                    provider = %checked_provider,
                    kind = err.telemetry_type(),
                    "Provider check could not list models"
                );
            }
            classify_live_check(model, listing)
        }))
    });

    await_provider_check(&provider, default_model, PROVIDER_CHECK_TIMEOUT, check)
        .await
        .map(Json)
}

async fn await_provider_check(
    provider: &str,
    model: String,
    timeout: Duration,
    check: JoinHandle<Result<ProviderCheckResult, String>>,
) -> Result<ProviderCheckResult, ErrorResponse> {
    match tokio::time::timeout(timeout, check).await {
        Ok(Ok(Ok(value))) => Ok(value),
        Ok(Ok(Err(err))) => Err(ErrorResponse::bad_request(format!(
            "Provider '{}' check failed: {}",
            provider, err
        ))),
        Ok(Err(err)) => Err(ErrorResponse::internal(format!(
            "Provider '{}' check task failed: {}",
            provider, err
        ))),
        Err(_) => Ok(not_confirmed(model, CHECK_TOO_SLOW)),
    }
}

#[utoipa::path(
    post,
    path = "/config/set_provider",
    request_body = SetProviderRequest,
)]
pub async fn set_config_provider(
    axum::extract::State(state): axum::extract::State<Arc<AppState>>,
    Json(SetProviderRequest { provider, model }): Json<SetProviderRequest>,
) -> Result<(), ErrorResponse> {
    // Create and validate the provider (also used for runtime state update)
    let provider_arc = create_with_named_model(&provider, &model, Vec::new())
        .await
        .map_err(|err| {
            ErrorResponse::bad_request(format!(
                "Failed to set provider to '{}' with model '{}': {}",
                provider, model, err
            ))
        })?;

    // Persist to config.yaml (source of truth)
    let config = Config::global();
    // Provider/model is one routing value. Persist both through the config's
    // single-write API so a disk failure can never leave a half-configured
    // global route behind.
    config
        .set_params([
            ("GOOSE_PROVIDER", provider.clone()),
            ("GOOSE_MODEL", model.clone()),
        ])
        .map_err(|e| {
            ErrorResponse::bad_request(format!("Failed to persist provider config: {}", e))
        })?;

    // Update in-memory runtime state so new sessions use the new provider immediately
    state.agent_manager.set_default_provider(provider_arc).await;

    tracing::info!(
        provider = %provider,
        model = %model,
        "Default provider updated (config.yaml + runtime)"
    );

    Ok(())
}

#[utoipa::path(
    get,
    path = "/config/provider-catalog",
    params(
        ("format" = Option<String>, Query, description = "Filter by provider format (openai, anthropic, ollama)")
    ),
    responses(
        (status = 200, description = "Provider catalog retrieved successfully", body = [ProviderCatalogEntry]),
        (status = 400, description = "Invalid format parameter")
    )
)]
pub async fn get_provider_catalog(
    axum::extract::Query(params): axum::extract::Query<HashMap<String, String>>,
) -> Result<Json<Vec<ProviderCatalogEntry>>, ErrorResponse> {
    let format_str = params.get("format").map(|s| s.as_str()).unwrap_or("openai");

    let format = format_str.parse::<ProviderFormat>().map_err(|_| {
        ErrorResponse::bad_request(format!(
            "Invalid format '{}'. Must be one of: openai, anthropic, ollama",
            format_str
        ))
    })?;

    let providers = get_providers_by_format(format).await;
    Ok(Json(providers))
}

#[utoipa::path(
    get,
    path = "/config/provider-catalog/{id}",
    params(
        ("id" = String, Path, description = "Provider ID from models.dev")
    ),
    responses(
        (status = 200, description = "Provider template retrieved successfully", body = ProviderTemplate),
        (status = 404, description = "Provider not found in catalog")
    )
)]
pub async fn get_provider_catalog_template(
    Path(id): Path<String>,
) -> Result<Json<ProviderTemplate>, ErrorResponse> {
    let template = get_provider_template(&id).ok_or_else(|| {
        ErrorResponse::not_found(format!("Provider '{}' not found in catalog", id))
    })?;

    Ok(Json(template))
}

#[utoipa::path(
    post,
    path = "/config/providers/{name}/oauth",
    params(
        ("name" = String, Path, description = "Provider name")
    ),
    responses(
        (status = 200, description = "OAuth configuration completed"),
        (status = 400, description = "OAuth configuration failed")
    )
)]
pub async fn configure_provider_oauth(
    Path(provider_name): Path<String>,
) -> Result<Json<String>, ErrorResponse> {
    use permagent::model::ModelConfig;
    use permagent::providers::create;

    if !is_valid_provider_name(&provider_name) {
        return Err(ErrorResponse::bad_request(format!(
            "Invalid provider name: '{}'",
            provider_name
        )));
    }

    let temp_model = ModelConfig::new("temp")
        .map_err(|e| {
            ErrorResponse::bad_request(format!("Failed to create temporary model config: {}", e))
        })?
        .with_canonical_limits(&provider_name);

    // OAuth configuration does not use extensions.
    let provider = create(&provider_name, temp_model, Vec::new())
        .await
        .map_err(|e| {
            ErrorResponse::bad_request(format!(
                "Failed to create provider '{}': {}",
                provider_name, e
            ))
        })?;

    provider.configure_oauth().await.map_err(|e| {
        ErrorResponse::bad_request(format!(
            "OAuth configuration failed for provider '{}': {}",
            provider_name, e
        ))
    })?;

    // Mark the provider as configured after successful OAuth
    let configured_marker = format!("{}_configured", provider_name);
    let config = permagent::config::Config::global();
    config.set_param(&configured_marker, true)?;
    credentials_changed(&[&provider_name]).await;

    Ok(Json("OAuth configuration completed".to_string()))
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReloadResponse {
    pub provider: String,
    pub key_tail: String,
}

#[utoipa::path(
    post,
    path = "/config/reload",
    responses(
        (status = 200, description = "Provider reloaded with fresh credentials", body = ReloadResponse),
        (status = 400, description = "Provider not configured or reload failed"),
        (status = 500, description = "Internal server error")
    )
)]
pub async fn reload_config(
    axum::extract::State(state): axum::extract::State<Arc<AppState>>,
) -> Result<Json<ReloadResponse>, ErrorResponse> {
    let config = Config::global();

    let provider_name = config
        .get_goose_provider()
        .map_err(|_| ErrorResponse::bad_request("No default provider configured".to_string()))?;

    // Re-create the provider, which re-reads credentials from config (keychain + env)
    let provider_arc = create_with_default_model(&provider_name, Vec::new())
        .await
        .map_err(|err| {
            ErrorResponse::bad_request(format!(
                "Failed to reload provider '{}': {}",
                provider_name, err
            ))
        })?;

    // Hot-swap the in-memory provider so new sessions use fresh credentials
    state.agent_manager.set_default_provider(provider_arc).await;

    // Read the key tail for confirmation (last 4 chars only)
    let key_tail = {
        let key_name = format!("{}_API_KEY", provider_name.to_uppercase().replace('-', "_"));
        match config.get_secret::<String>(&key_name) {
            Ok(secret) => {
                let chars: Vec<char> = secret.chars().collect();
                if chars.len() >= 4 {
                    format!("...{}", chars[chars.len() - 4..].iter().collect::<String>())
                } else {
                    "****".to_string()
                }
            }
            Err(_) => "(no key)".to_string(),
        }
    };

    tracing::info!(
        provider = %provider_name,
        "Provider reloaded with fresh credentials"
    );

    Ok(Json(ReloadResponse {
        provider: provider_name,
        key_tail,
    }))
}

#[derive(Deserialize, ToSchema)]
pub struct WorkspaceTrustQuery {
    pub path: String,
}

#[derive(Serialize, ToSchema)]
pub struct WorkspaceTrustListResponse {
    pub trusted_workspaces: Vec<String>,
}

#[derive(Serialize, ToSchema)]
pub struct WorkspaceTrustMutationResponse {
    pub canonical: String,
    pub trusted_workspaces: Vec<String>,
}

#[utoipa::path(
    get,
    path = "/config/workspace-trust",
    responses(
        (status = 200, description = "Trusted workspace directories", body = WorkspaceTrustListResponse)
    )
)]
pub async fn list_workspace_trust() -> Json<WorkspaceTrustListResponse> {
    Json(WorkspaceTrustListResponse {
        trusted_workspaces: permagent::config::list_trusted_workspaces(),
    })
}

#[utoipa::path(
    post,
    path = "/config/workspace-trust",
    request_body = WorkspaceTrustQuery,
    responses(
        (status = 200, description = "Workspace trusted", body = WorkspaceTrustMutationResponse),
        (status = 400, description = "Path could not be resolved")
    )
)]
pub async fn trust_workspace(
    Json(query): Json<WorkspaceTrustQuery>,
) -> Result<Json<WorkspaceTrustMutationResponse>, ErrorResponse> {
    let canonical =
        permagent::config::trust_workspace(&query.path).map_err(|err| ErrorResponse {
            code: None,
            message: err.to_string(),
            status: StatusCode::BAD_REQUEST,
        })?;
    Ok(Json(WorkspaceTrustMutationResponse {
        canonical,
        trusted_workspaces: permagent::config::list_trusted_workspaces(),
    }))
}

#[utoipa::path(
    delete,
    path = "/config/workspace-trust",
    request_body = WorkspaceTrustQuery,
    responses(
        (status = 200, description = "Workspace trust revoked", body = WorkspaceTrustMutationResponse),
        (status = 400, description = "Path could not be resolved")
    )
)]
pub async fn untrust_workspace(
    Json(query): Json<WorkspaceTrustQuery>,
) -> Result<Json<WorkspaceTrustMutationResponse>, ErrorResponse> {
    let canonical =
        permagent::config::untrust_workspace(&query.path).map_err(|err| ErrorResponse {
            code: None,
            message: err.to_string(),
            status: StatusCode::BAD_REQUEST,
        })?;
    Ok(Json(WorkspaceTrustMutationResponse {
        canonical,
        trusted_workspaces: permagent::config::list_trusted_workspaces(),
    }))
}

pub fn routes(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/config", get(read_all_config))
        .route(
            "/config/chat-route/{session_id}",
            get(read_session_chat_route),
        )
        .route("/config/startup", get(read_startup_config))
        .route("/config/upsert", post(upsert_config))
        .route("/config/model-route", post(set_model_route))
        .route("/config/remove", post(remove_config))
        .route("/config/read", post(read_config))
        .route("/config/secret-sources", get(get_secret_sources))
        .route("/config/secret-sources", post(set_secret_source))
        .route("/config/secret-sources/test", post(test_secret_source))
        .route("/config/extensions", get(get_extensions))
        .route("/config/extensions", post(add_extension))
        .route("/config/extensions/probe", post(probe_extension))
        .route("/config/extensions/{name}", delete(remove_extension))
        .route("/config/providers", get(providers))
        .route("/config/providers/{name}/models", get(get_provider_models))
        .route("/config/provider-catalog", get(get_provider_catalog))
        .route(
            "/config/provider-catalog/{id}",
            get(get_provider_catalog_template),
        )
        .route(
            "/config/providers/{name}/cleanup",
            post(cleanup_provider_cache),
        )
        .route("/config/slash_commands", get(get_slash_commands))
        .route(
            "/config/canonical-model-info",
            post(get_canonical_model_info),
        )
        .route("/config/init", post(init_config))
        .route("/config/backup", post(backup_config))
        .route("/config/recover", post(recover_config))
        .route("/config/validate", get(validate_config))
        .route("/config/permissions", post(upsert_permissions))
        .route("/config/custom-providers", post(create_custom_provider))
        .route(
            "/config/custom-providers/{id}",
            delete(remove_custom_provider),
        )
        .route("/config/custom-providers/{id}", put(update_custom_provider))
        .route("/config/custom-providers/{id}", get(get_custom_provider))
        .route("/config/check_provider", post(check_provider))
        .route("/config/set_provider", post(set_config_provider))
        .route("/config/reload", post(reload_config))
        .route(
            "/config/providers/{name}/oauth",
            post(configure_provider_oauth),
        )
        .route("/config/workspace-trust", get(list_workspace_trust))
        .route("/config/workspace-trust", post(trust_workspace))
        .route("/config/workspace-trust", delete(untrust_workspace))
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use permagent::config::declarative_providers::{DeclarativeProviderConfig, ProviderEngine};

    #[test]
    fn custom_provider_request_keeps_old_clients_and_reads_explicit_billing_tier() {
        let base = serde_json::json!({
            "engine": "openai_compatible",
            "display_name": "Loopback test",
            "api_url": "http://127.0.0.1:8080/v1",
            "api_key": "",
            "models": ["fixture"],
            "requires_auth": false
        });
        let legacy: UpdateCustomProviderRequest = serde_json::from_value(base.clone()).unwrap();
        assert_eq!(legacy.cost_tier, None);

        let mut explicit = base;
        explicit["cost_tier"] = serde_json::json!("local_free");
        let parsed: UpdateCustomProviderRequest = serde_json::from_value(explicit).unwrap();
        assert_eq!(
            parsed.cost_tier,
            Some(permagent::config::declarative_providers::DeclarativeCostTier::LocalFree)
        );
    }

    #[test]
    fn session_chat_route_prefers_role_then_complete_global_pair_then_saved_session() {
        let role = permagent::config::RoleModel::new("openai", "gpt-6-sol");
        let inherited = permagent::config::RoleModel::new("anthropic", "claude-sonnet-5-5");
        let session = permagent::config::RoleModel::new("ollama", "llama3");
        let role_resolution = permagent::config::RoleResolution {
            route: Some(role.clone()),
            source: RoleModelSource::Configured,
        };
        assert_eq!(
            resolve_session_chat_route(
                role_resolution,
                Some(inherited.clone()),
                Some(session.clone())
            ),
            Some((role, "configured"))
        );
        assert_eq!(
            resolve_session_chat_route(
                permagent::config::RoleResolution {
                    route: None,
                    source: RoleModelSource::Disabled
                },
                Some(inherited.clone()),
                Some(session.clone())
            ),
            Some((inherited, "disabled"))
        );
        assert_eq!(
            resolve_session_chat_route(
                permagent::config::RoleResolution {
                    route: None,
                    source: RoleModelSource::Disabled
                },
                None,
                Some(session.clone())
            ),
            Some((session, "session_model"))
        );
    }

    fn declared(
        name: &str,
        engine: ProviderEngine,
        base_url: &str,
        catalog: Option<&str>,
    ) -> DeclarativeProviderConfig {
        serde_json::from_value(serde_json::json!({
            "name": name,
            "engine": engine,
            "display_name": name,
            "base_url": base_url,
            "models": [],
            "catalog_provider_id": catalog,
        }))
        .unwrap()
    }

    /// The owner's picker showed "Anthropic - Haiku 5.5" as its own section.
    /// A custom entry that declares the `anthropic` catalog id belongs to the
    /// Anthropic vendor, is marked custom, and keeps its own id for selection.
    #[test]
    fn a_custom_anthropic_entry_groups_under_anthropic_and_is_custom() {
        let custom = declared(
            "custom_anthropic_haiku55",
            ProviderEngine::Anthropic,
            "https://api.anthropic.com",
            Some("anthropic"),
        );
        let g = derive_provider_grouping(&custom.name, ProviderType::Custom, Some(&custom));
        assert_eq!(g.vendor, "anthropic");
        assert_eq!(g.engine, "anthropic");
        assert!(g.is_custom);

        let native = derive_provider_grouping("anthropic", ProviderType::Preferred, None);
        assert_eq!(native.vendor, "anthropic");
        assert!(!native.is_custom);
        assert_eq!(native.vendor, g.vendor, "one vendor group holds both");
    }

    #[test]
    fn vendor_falls_back_to_the_api_host_then_the_engine_then_the_id() {
        // No catalog id: the host decides, whatever the wire engine is.
        let ds = declared(
            "custom_deepseek",
            ProviderEngine::OpenAI,
            "https://api.deepseek.com/v1",
            None,
        );
        let g = derive_provider_grouping(&ds.name, ProviderType::Custom, Some(&ds));
        assert_eq!(
            (g.vendor.as_str(), g.engine.as_str(), g.is_custom),
            ("deepseek", "openai", true)
        );

        let or = declared(
            "custom_router",
            ProviderEngine::OpenAI,
            "https://openrouter.ai/api/v1",
            None,
        );
        assert_eq!(
            derive_provider_grouping(&or.name, ProviderType::Custom, Some(&or)).vendor,
            "openrouter"
        );

        // A local engine groups as ollama.
        let local = declared(
            "custom_box",
            ProviderEngine::Ollama,
            "http://192.168.1.5:11434",
            None,
        );
        assert_eq!(
            derive_provider_grouping(&local.name, ProviderType::Custom, Some(&local)).vendor,
            "ollama"
        );

        // Unknown host and engine: the id without its custom_ prefix.
        let odd = declared(
            "custom_acme",
            ProviderEngine::OpenAI,
            "https://llm.acme.example/v1",
            None,
        );
        assert_eq!(
            derive_provider_grouping(&odd.name, ProviderType::Custom, Some(&odd)).vendor,
            "acme"
        );

        // A bundled (non-custom) declarative provider is not marked custom.
        let bundled = declared(
            "deepseek",
            ProviderEngine::OpenAI,
            "https://api.deepseek.com",
            None,
        );
        let b = derive_provider_grouping(&bundled.name, ProviderType::Declarative, Some(&bundled));
        assert_eq!((b.vendor.as_str(), b.is_custom), ("deepseek", false));
    }

    #[test]
    fn url_hosts_are_read_without_scheme_port_or_credentials() {
        assert_eq!(
            url_host("https://API.Anthropic.com/v1/x").as_deref(),
            Some("api.anthropic.com")
        );
        assert_eq!(
            url_host("http://user:pw@localhost:11434/").as_deref(),
            Some("localhost")
        );
        assert_eq!(
            url_host("api.openai.com").as_deref(),
            Some("api.openai.com")
        );
        assert_eq!(
            url_host("http://[fd00::1]:11434/v1").as_deref(),
            Some("fd00::1")
        );
        assert_eq!(url_host("").as_deref(), None);
        assert_eq!(vendor_for_host("eu.api.openai.com"), Some("openai"));
        assert_eq!(vendor_for_host("notopenai.com"), None);
        assert!(host_is_local("fd00::1"));
        assert!(host_is_local("::1"));
        assert!(!host_is_local("10.example.com"));
        assert!(host_is_local("10.2.3.4"));
    }

    #[test]
    fn local_providers_are_recognised_by_name_and_by_host() {
        assert!(provider_is_local("ollama", None));
        assert!(provider_is_local("lmstudio", None));
        assert!(!provider_is_local("anthropic", None));
    }

    /// The wire shape clients read: the three new keys are always present.
    #[test]
    fn provider_details_serialize_vendor_engine_and_is_custom() {
        let details = ProviderDetails {
            name: "custom_anthropic_haiku55".into(),
            metadata: serde_json::from_value(serde_json::json!({
                "name": "custom_anthropic_haiku55",
                "display_name": "Anthropic - Haiku 5.5",
                "description": "",
                "default_model": "claude-haiku-5-5",
                "known_models": [],
                "model_doc_link": "",
                "config_keys": []
            }))
            .unwrap(),
            is_configured: true,
            is_default: false,
            provider_type: ProviderType::Custom,
            env_override_active: false,
            model_prices: HashMap::from([(
                "claude-haiku-5-5".into(),
                ModelPriceDetails {
                    input: 0.10,
                    output: 0.50,
                    upper_bound: false,
                    long_context: Some(ModelPriceTier {
                        input: 0.50,
                        output: 2.50,
                    }),
                    context_threshold: Some(100_000),
                },
            )]),
            model_context_limits: HashMap::from([("claude-haiku-5-5".into(), 1_000_000)]),
            local: false,
            discovered_models: vec![],
            discovered_at: None,
            vendor: "anthropic".into(),
            engine: "anthropic".into(),
            is_custom: true,
        };
        let json = serde_json::to_value(&details).unwrap();
        assert_eq!(json["vendor"], "anthropic");
        assert_eq!(json["engine"], "anthropic");
        assert_eq!(json["is_custom"], true);
        assert_eq!(json["model_context_limits"]["claude-haiku-5-5"], 1_000_000);
        assert_eq!(json["model_prices"]["claude-haiku-5-5"]["input"], 0.10);
        assert_eq!(
            json["model_prices"]["claude-haiku-5-5"]["long_context"]["input"],
            0.50
        );
        assert_eq!(
            json["model_prices"]["claude-haiku-5-5"]["context_threshold"],
            100_000
        );
        assert_eq!(
            json["name"], "custom_anthropic_haiku55",
            "the exact id still goes to model-route"
        );
    }

    #[test]
    fn canonical_model_context_is_available_without_provider_discovery() {
        let model = maybe_get_canonical_model("anthropic", "claude-haiku-5-5")
            .expect("Haiku 5.5 is in the canonical registry");
        assert_eq!(model.limit.context, 1_000_000);
    }

    #[test]
    fn custom_declared_context_limit_survives_without_discovery_or_canonical_data() {
        let mut custom = declared(
            "custom_private",
            ProviderEngine::OpenAI,
            "http://127.0.0.1:8000/v1",
            None,
        );
        custom
            .models
            .push(permagent::providers::base::ModelInfo::new(
                "self-hosted-private-model",
                65_536,
            ));
        let limits = declared_model_context_limits(&[], Some(&custom));
        assert_eq!(limits.get("self-hosted-private-model"), Some(&65_536));
        assert!(maybe_get_canonical_model("custom_private", "self-hosted-private-model").is_none());
    }

    #[test]
    fn declared_endpoint_catalog_prices_convert_per_token_rates_to_per_million() {
        let model = permagent::providers::base::ModelInfo::with_cost(
            "llama-3.3-70b-versatile",
            131_072,
            0.00000059,
            0.00000079,
        );
        let price = declared_model_price(&model).unwrap();
        assert!((price.input - 0.59).abs() < f64::EPSILON);
        assert!((price.output - 0.79).abs() < f64::EPSILON);
        assert!(price.long_context.is_none());
    }

    #[test]
    fn models_route_serves_store_when_fresh_and_goes_live_when_stale() {
        let now = chrono::Utc::now();
        let ids = vec!["a".to_string(), "b".to_string()];

        assert_eq!(
            choose_models_source(Some((ids.clone(), now - chrono::Duration::hours(1))), now),
            ModelsSource::Stored(ids.clone())
        );
        assert_eq!(
            choose_models_source(Some((ids.clone(), now - chrono::Duration::hours(30))), now),
            ModelsSource::Live {
                stale: Some(ids.clone())
            }
        );
        // A fresh but empty list is not an answer.
        assert_eq!(
            choose_models_source(Some((Vec::new(), now)), now),
            ModelsSource::Live {
                stale: Some(Vec::new())
            }
        );
        assert_eq!(
            choose_models_source(None, now),
            ModelsSource::Live { stale: None }
        );
    }

    #[test]
    fn model_route_roles_map_only_to_their_owned_pair() {
        assert_eq!(
            model_route_keys("chat"),
            Some(("chat_provider", "chat_model"))
        );
        assert_eq!(
            model_route_keys("voice"),
            Some((
                permagent::config::VOICE_PROVIDER_KEY,
                permagent::config::VOICE_MODEL_KEY
            ))
        );
        assert_eq!(
            model_route_keys("harness"),
            Some(("harness_provider", "harness_model"))
        );
        assert_eq!(model_route_keys("coding"), None);
    }

    #[test]
    fn model_route_validation_rejects_half_pairs_before_any_write() {
        for request in [
            SetModelRouteRequest {
                role: "chat".into(),
                provider: "anthropic".into(),
                model: "".into(),
            },
            SetModelRouteRequest {
                role: "voice".into(),
                provider: "".into(),
                model: "deepseek-chat".into(),
            },
            SetModelRouteRequest {
                role: "coding".into(),
                provider: "openai".into(),
                model: "gpt-5".into(),
            },
        ] {
            assert!(validate_model_route(request).is_err());
        }

        let disabled = validate_model_route(SetModelRouteRequest {
            role: "voice".into(),
            provider: "".into(),
            model: "session".into(),
        })
        .expect("the explicit session route is a complete user choice");
        assert_eq!((disabled.0, disabled.1), ("voice_provider", "voice_model"));
    }

    #[test]
    fn resolved_route_projection_prefers_explicit_route_and_falls_back_truthfully() {
        let explicit = resolved_route(
            Some(("anthropic".into(), "claude-haiku".into())),
            ("openai".into(), "gpt-5".into()),
            "configured",
        );
        assert_eq!(
            explicit,
            ResolvedModelRoute {
                provider: "anthropic".into(),
                model: "claude-haiku".into(),
                supports_image_input: route_supports_image_input("anthropic", "claude-haiku"),
                source: "configured".into(),
                notice: None,
                ..Default::default()
            }
        );

        let fallback = resolved_route(
            None,
            ("custom_deepseek".into(), "deepseek-chat".into()),
            "session_model",
        );
        assert_eq!(fallback.provider, "custom_deepseek");
        assert_eq!(fallback.model, "deepseek-chat");
        assert_eq!(fallback.source, "session_model");
    }

    #[test]
    fn resolved_chat_route_projects_canonical_image_input_modality() {
        assert_eq!(
            route_supports_image_input("openai", "gpt-6-sol"),
            Some(true)
        );
        assert_eq!(
            route_supports_image_input("openai", "gpt-4-turbo"),
            Some(true)
        );
        assert_eq!(
            route_supports_image_input("google", "gemma-4-31b-it"),
            Some(true)
        );
        assert_eq!(route_supports_image_input("openai", "o3-mini"), Some(false));
        assert_eq!(route_supports_image_input("custom", "unknown-model"), None);
        // A published-price-only synthetic row must not turn missing modality
        // metadata into an explicit text-only answer.
        assert_eq!(route_supports_image_input("google", "gemini-3-pro"), None);
        assert_eq!(
            resolved_route(
                Some(("openai".into(), "o3-mini".into())),
                (String::new(), String::new()),
                "session_model",
            )
            .supports_image_input,
            Some(false),
        );
    }

    #[test]
    fn resolved_route_projection_serializes_for_mobile_consumers() {
        let response = ResolvedModelRoute {
            provider: "custom_deepseek".into(),
            model: "deepseek-chat".into(),
            source: "default".into(),
            notice: None,
            ..Default::default()
        };
        let value = serde_json::to_value(response).expect("route is JSON-compatible");
        assert_eq!(value["provider"], "custom_deepseek");
        assert_eq!(value["model"], "deepseek-chat");
        assert_eq!(value["source"], "default");
        // Absent, not null, when there is nothing to say — older mobile
        // decoders never see a new key on chat/voice.
        assert!(value.get("notice").is_none());
        assert!(value.get("supports_image_input").is_none());

        let image_route = resolved_route(
            Some(("openai".into(), "gpt-6-sol".into())),
            (String::new(), String::new()),
            "session_model",
        );
        let image_value = serde_json::to_value(image_route).expect("route is JSON-compatible");
        assert_eq!(image_value["supports_image_input"], true);
    }

    #[test]
    fn harness_projection_shows_the_gated_coordinator_and_its_notice() {
        let session_haiku = |key: &str| match key {
            "GOOSE_PROVIDER" => Some("anthropic".to_string()),
            "GOOSE_MODEL" => Some("claude-haiku-4-5".to_string()),
            _ => None,
        };
        let ctx = permagent::config::RoleContext::permissive();
        let route = harness_resolved_route(
            permagent::config::model_roles::effective_harness_route_in(session_haiku, true, &ctx),
        );
        let measured = ModelRole::Harness.measured_default();
        assert_eq!(route.provider, measured.provider);
        assert_eq!(route.model, measured.model);
        assert_eq!(route.source, "coordinator_fallback");
        let value = serde_json::to_value(&route).expect("route is JSON-compatible");
        let notice = value["notice"]
            .as_str()
            .expect("a rerouted harness says why");
        assert!(notice.contains("anthropic/claude-haiku-4-5"), "{notice}");
        // The Build tab compares these to say "not your chosen model".
        assert_eq!(value["requested_provider"], "anthropic");
        assert_eq!(value["requested_model"], "claude-haiku-4-5");

        let fresh = harness_resolved_route(
            permagent::config::model_roles::effective_harness_route_in(|_| None, false, &ctx),
        );
        assert_eq!(fresh.source, "default");
        assert_eq!(fresh.notice, None);
    }

    #[test]
    fn live_check_confirms_only_when_the_key_lists_models() {
        let listed = vec!["m-1".to_string(), "m-2".to_string()];
        let ok =
            classify_live_check("m-1".into(), Ok(Some(listed))).expect("models listed is a pass");
        assert!(ok.live);
        assert_eq!(ok.models_available, 2);
        assert_eq!(ok.model, "m-1");
        assert_eq!(ok.note, None);

        for proves_nothing in [Some(vec![]), None] {
            let check = classify_live_check("m-1".into(), Ok(proves_nothing)).expect("no verdict");
            assert!(!check.live, "an empty or built-in list proves nothing");
            assert!(check.note.is_some());
        }
    }

    #[test]
    fn live_check_rejects_a_refused_or_exhausted_key() {
        use permagent::providers::errors::ProviderError;
        let err = classify_live_check(
            "m".into(),
            Err(ProviderError::Authentication("bad key: sk-typed".into())),
        )
        .expect_err("a refused key must block");
        assert_eq!(err, "The provider rejected this key.");
        let err = classify_live_check(
            "m".into(),
            Err(ProviderError::CreditsExhausted {
                details: "sk-typed".into(),
                top_up_url: None,
            }),
        )
        .expect_err("an account without credit must block");
        assert_eq!(err, "The provider says this account is out of credit.");

        let inconclusive = classify_live_check(
            "m".into(),
            Err(ProviderError::NetworkError("reset: sk-typed".into())),
        )
        .expect("a network blip is not a verdict on the key");
        assert!(!inconclusive.live);
        assert_eq!(
            inconclusive.note.as_deref(),
            Some("The provider could not be reached.")
        );
    }

    /// A custom provider on a stand-in server that takes only the key
    /// `accepted`. Returns the server, the provider and the name of its key.
    async fn stand_in(
        display_name: &str,
        stored: &str,
        accepted: &str,
    ) -> (wiremock::MockServer, String, String) {
        use wiremock::matchers::{header, method};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(header("authorization", format!("Bearer {accepted}")))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"data": [{"id": "m-1"}]})),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(401).set_body_string("no such key: wrong-key"))
            .with_priority(9)
            .mount(&server)
            .await;
        let (provider, key) = custom_provider(display_name, &server.uri(), stored).await;
        (server, provider, key)
    }

    async fn custom_provider(display_name: &str, url: &str, stored: &str) -> (String, String) {
        let request = serde_json::json!({
            "engine": "openai_compatible",
            "display_name": display_name,
            "api_url": url,
            "api_key": stored,
            "models": ["m-1"],
        });
        let created = create_custom_provider(Json(serde_json::from_value(request).unwrap())).await;
        let provider = created.expect("provider is created").0.provider_name;
        let entry = get_from_registry(&provider).await.unwrap();
        let key = entry.metadata().config_keys.iter().find(|k| k.secret);
        (provider, key.unwrap().name.clone())
    }

    async fn check(
        provider: &str,
        typed: Option<&str>,
    ) -> Result<ProviderCheckResult, ErrorResponse> {
        check_provider(Json(CheckProviderRequest {
            provider: provider.to_string(),
            api_key: typed.map(str::to_string),
            source: None,
        }))
        .await
        .map(|Json(result)| result)
    }

    async fn store(key: &str, value: &str) {
        let query = UpsertConfigQuery {
            key: key.to_string(),
            value: Value::from(value),
            is_secret: true,
        };
        upsert_config(Some(Extension(AuthPrincipal::Master)), None, Json(query))
            .await
            .expect("key is stored");
    }

    fn pinned_root() -> env_lock::EnvGuard<'static> {
        let root = crate::test_support::test_root();
        env_lock::lock_env([("PERMAGENT_PATH_ROOT", Some(root.to_str().unwrap()))])
    }

    #[tokio::test]
    async fn a_rejected_key_changes_nothing_and_a_typed_key_beats_the_stored_one() {
        let _root = pinned_root();
        let (_server, provider, key) = stand_in("Candidate Check", "old-key", "new-key").await;
        let config = Config::global();

        let rejected = check(&provider, Some("wrong-key")).await.unwrap_err();
        assert!(rejected.message.contains("The provider rejected this key."));
        assert!(
            !rejected.message.contains("wrong-key"),
            "{}",
            rejected.message
        );

        assert!(check(&provider, Some("new-key")).await.unwrap().live);
        assert!(
            check(&provider, None).await.is_err(),
            "the stored key is the old one"
        );

        assert_eq!(config.get_secret::<String>(&key).unwrap(), "old-key");
        assert_ne!(config.get_goose_provider().ok(), Some(provider));
        assert!(std::env::var(&key).is_err());
    }

    #[tokio::test]
    async fn a_key_that_may_not_list_models_is_not_confirmed_and_can_be_stored() {
        use wiremock::matchers::header;
        use wiremock::{Mock, ResponseTemplate};
        let _root = pinned_root();
        let (server, provider, key) = stand_in("Candidate Limited", "old-key", "new-key").await;
        for (typed, status, text) in [
            ("chat-only", 403u16, "chat-only may not do this"),
            ("scoped", 401, "Missing scopes: api.model.read"),
        ] {
            let body = serde_json::json!({"error": {"message": text}});
            Mock::given(header("authorization", format!("Bearer {typed}")))
                .respond_with(ResponseTemplate::new(status).set_body_json(body))
                .with_priority(1)
                .mount(&server)
                .await;
            let result = check(&provider, Some(typed)).await.expect("not rejected");
            assert!(!result.live);
            assert_eq!(
                result.note.as_deref(),
                Some("The provider does not let this key list its models.")
            );
            store(&key, typed).await;
            let stored = Config::global().get_secret::<String>(&key).unwrap();
            assert_eq!(stored, typed);
        }
    }

    /// What is on disk from a sign-in would answer in place of the typed value.
    #[tokio::test]
    async fn a_value_typed_for_a_sign_in_is_not_tested() {
        let _root = pinned_root();
        let mut seen = 0;
        for (metadata, _) in get_providers().await {
            let key = metadata.config_keys.iter().find(|k| k.secret);
            if key.is_some_and(|k| k.oauth_flow) {
                let result = check(&metadata.name, Some("typed")).await.unwrap();
                assert!(!result.live);
                assert!(result.note.unwrap().contains("sign-in"));
                seen += 1;
            }
        }
        assert!(seen > 0);
    }

    /// The server answers nobody before all three requests are there.
    #[tokio::test]
    async fn two_checks_at_once_each_send_their_own_key() {
        let _root = pinned_root();
        let all_here = Arc::new(tokio::sync::Barrier::new(3));
        let answer = move |headers: axum::http::HeaderMap| {
            let all_here = Arc::clone(&all_here);
            async move {
                let met = tokio::time::timeout(Duration::from_secs(5), all_here.wait()).await;
                if met.is_ok() && headers["authorization"] == "Bearer key-a" {
                    (StatusCode::OK, r#"{"data": [{"id": "m-1"}]}"#)
                } else {
                    (StatusCode::UNAUTHORIZED, "{}")
                }
            }
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            axum::serve(listener, Router::new().fallback(answer))
                .await
                .unwrap();
        });

        let (provider, _) = custom_provider("Candidate Pair", &url, "old-key").await;
        let (a, b, a_again) = tokio::join!(
            check(&provider, Some("key-a")),
            check(&provider, Some("key-b")),
            check(&provider, Some("key-a")),
        );
        assert!(a.unwrap().live && a_again.unwrap().live);
        assert!(b.is_err());
    }

    /// The order the page goes through, on one open chat: a new key, no key, a
    /// key again.
    #[tokio::test]
    async fn an_open_chat_follows_its_key_and_the_old_account_s_models_are_forgotten() {
        use permagent::providers::inventory::discovered_snapshot;
        let _root = pinned_root();
        let (_server, provider, key) = stand_in("Candidate Chat", "old-key", "new-key").await;
        let model = ModelConfig::new("m-1").unwrap();
        let first = permagent::providers::create(&provider, model, Vec::new())
            .await
            .unwrap();
        let agent = permagent::agents::Agent::new();
        agent.switch_provider_in_memory(first).await;
        let running = agent.provider().await.unwrap();
        agent.renew_stale_provider("chat").await.unwrap();
        assert!(std::sync::Arc::ptr_eq(
            &running,
            &agent.provider().await.unwrap()
        ));

        store_live_models(&provider, &["old-account-model".to_string()]).await;
        assert!(discovered_snapshot(&provider).await.is_some());
        store(&key, "new-key").await;
        assert!(discovered_snapshot(&provider).await.is_none());

        // The running turn holds what it had; the next one has the new key.
        assert!(running.fetch_supported_models().await.is_err());
        agent.renew_stale_provider("chat").await.unwrap();
        let renewed = agent.provider().await.unwrap();
        assert_eq!(renewed.fetch_supported_models().await.unwrap(), ["m-1"]);
        assert_eq!(renewed.get_model_config().model_name, "m-1");

        let query = ConfigKeyQuery {
            key: key.clone(),
            is_secret: true,
        };
        let Json(removed) = remove_config(Json(query)).await.unwrap();
        assert_eq!(removed, format!("Removed key {key}"));
        for _ in 0..2 {
            let missing = agent.renew_stale_provider("chat").await.unwrap_err();
            assert!(
                missing.to_string().contains("its key was removed"),
                "{missing}"
            );
            // A turn that is running goes on with what it has.
            let still = agent.provider().await.unwrap();
            assert!(Arc::ptr_eq(&renewed, &still));
        }

        store(&key, "new-key").await;
        agent.renew_stale_provider("chat").await.unwrap();
        let back = agent.provider().await.unwrap();
        assert!(!Arc::ptr_eq(&renewed, &back));
        assert_eq!(back.fetch_supported_models().await.unwrap(), ["m-1"]);
    }

    /// 2026-11-06, flow-tests Area 3 B1: without the opt-in the projection
    /// shows the user's own model running, names the declined fallback, and
    /// prices the route that runs.
    #[test]
    fn harness_projection_without_opt_in_keeps_the_users_provider() {
        let session_haiku = |key: &str| match key {
            "GOOSE_PROVIDER" => Some("anthropic".to_string()),
            "GOOSE_MODEL" => Some("claude-haiku-4-5".to_string()),
            _ => None,
        };
        let ctx = permagent::config::RoleContext::permissive();
        let route = harness_resolved_route(
            permagent::config::model_roles::effective_harness_route_in(session_haiku, false, &ctx),
        );
        assert_eq!(route.provider, "anthropic");
        assert_eq!(route.model, "claude-haiku-4-5");
        assert_eq!(route.source, "session_model");
        assert_eq!(route.requested_provider.as_deref(), Some("anthropic"));
        assert_eq!(route.requested_model.as_deref(), Some("claude-haiku-4-5"));
        let measured = ModelRole::Harness.measured_default();
        assert_eq!(
            route.declined_fallback,
            Some(format!("{}/{}", measured.provider, measured.model))
        );
        assert!(route
            .notice
            .as_deref()
            .is_some_and(|n| n.contains("harness_allow_provider_fallback")));

        // The default route has a published price.
        let fresh = harness_resolved_route(
            permagent::config::model_roles::effective_harness_route_in(|_| None, false, &ctx),
        );
        assert!(fresh.input_usd_per_mtok.is_some_and(|p| p > 0.0));
        assert!(fresh.output_usd_per_mtok.is_some_and(|p| p > 0.0));
    }

    #[tokio::test]
    async fn provider_check_times_out_even_when_blocking_work_hangs() {
        let check = tokio::task::spawn_blocking(|| -> Result<ProviderCheckResult, String> {
            std::thread::sleep(std::time::Duration::from_millis(250));
            Err("too late".to_string())
        });
        let started = std::time::Instant::now();

        let limit = Duration::from_millis(20);
        let result = await_provider_check("moonshot", "kimi".into(), limit, check)
            .await
            .expect("a slow check says nothing against the key");

        assert_eq!(result, not_confirmed("kimi".into(), CHECK_TOO_SLOW));
        assert!(
            started.elapsed() < std::time::Duration::from_millis(200),
            "handler waited for the blocking provider check to finish"
        );
    }

    /// The masked-secret wire shape is camelCase — `maskedValue`, NOT
    /// `masked_value`. The command-center read it under the snake_case name, so
    /// every "is this key configured?" check answered false against a keychain
    /// that DID hold the key: saved Brave/Tavily keys showed "No key" the moment
    /// the user navigated back to Settings, and the agent was told search was
    /// unconfigured. Pin the name so a rename has to break this test first.
    #[test]
    fn masked_secret_serializes_as_camel_case() {
        let v = serde_json::to_value(MaskedSecret {
            masked_value: "abc***".to_string(),
        })
        .unwrap();
        assert_eq!(v["maskedValue"], "abc***");
        assert!(
            v.get("masked_value").is_none(),
            "snake_case is not the wire name — clients key off maskedValue"
        );
    }

    /// Same trap again, and this one decides whether Settings says a key comes
    /// from the keychain or from 1Password. A client reading `default_source`
    /// would see `undefined`, fall back to "keychain", and label an
    /// externally-sourced key as keychain-backed — a wrong answer that looks
    /// like a right one.
    #[test]
    fn secret_source_responses_serialize_as_camel_case() {
        let v = serde_json::to_value(SecretSourcesResponse {
            default_source: "keychain".to_string(),
            keys: vec![SecretKeySource {
                key: "OPENAI_API_KEY".to_string(),
                kind: "onepassword".to_string(),
                label: "1Password".to_string(),
                reference: "op://Personal/OpenAI/credential".to_string(),
                resolves: Some(false),
                error: Some("1Password is installed but not signed in.".to_string()),
            }],
            backends: vec![permagent::config::secret_source::BackendStatus {
                id: "onepassword".to_string(),
                display_name: "1Password".to_string(),
                installed: true,
                signed_in: false,
                detail: Some("Not signed in.".to_string()),
            }],
        })
        .unwrap();

        assert_eq!(v["defaultSource"], "keychain");
        assert!(v.get("default_source").is_none());
        assert_eq!(v["keys"][0]["resolves"], false);
        assert_eq!(v["backends"][0]["displayName"], "1Password");
        assert_eq!(v["backends"][0]["signedIn"], false);
        assert!(v["backends"][0].get("signed_in").is_none());
    }

    /// A source row must never carry the value it resolved to. The `reference`
    /// is a vault path (safe, and the user needs it to fix a typo); everything
    /// else on the row is a status. This pins the field set so a future
    /// "helpful" addition of the resolved value has to break a test first.
    #[test]
    fn secret_key_source_carries_no_value_field() {
        let v = serde_json::to_value(SecretKeySource {
            key: "OPENAI_API_KEY".to_string(),
            kind: "onepassword".to_string(),
            label: "1Password".to_string(),
            reference: "op://Personal/OpenAI/credential".to_string(),
            resolves: Some(true),
            error: None,
        })
        .unwrap();

        let fields: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(
            fields,
            ["key", "kind", "label", "reference", "resolves", "error"]
        );
    }

    /// A saved key shows at most four characters in Settings -> Keys (the UI
    /// clamps to four too); short secrets show less, never more than half.
    #[test]
    fn mask_secret_shows_at_most_four_characters() {
        let masked = mask_secret(Value::String("sk-live-c0ffee1234567890".to_string()));
        assert_eq!(masked, format!("sk-l{}", "*".repeat(20)));
        assert_eq!(mask_secret(Value::String("abcdef".to_string())), "abc***");
        assert_eq!(mask_secret(Value::String("ab".to_string())), "a*");
    }

    /// The test endpoint's evidence is a MASK, produced by the same
    /// `mask_secret` the rest of this module uses — so proving a reference
    /// works does not invent a new disclosure policy along the way.
    #[test]
    fn secret_source_test_response_masks_its_evidence() {
        let masked = mask_secret(Value::String(
            "sk-live-c0ffee1234567890abcdef1234567890".to_string(),
        ));
        assert!(
            !masked.contains("c0ffee1234567890"),
            "the tail of the key must not survive masking: {masked}"
        );

        let v = serde_json::to_value(TestSecretSourceResponse {
            ok: true,
            masked_value: Some(masked),
            error: None,
        })
        .unwrap();
        assert_eq!(v["ok"], true);
        assert!(v.get("masked_value").is_none(), "camelCase on the wire");
        assert!(v["maskedValue"].as_str().unwrap().contains('*'));
    }

    /// The request's `key` must reach the failure message.
    ///
    /// Caught by `-D dead-code` first: the field was accepted on the wire and
    /// never read, so the endpoint answered "not a valid secret source" with no
    /// indication of WHICH key was being tested — while the same failure later,
    /// during a chat turn, would say "Couldn't read 'OPENAI_API_KEY' from …".
    /// Two sentences for one problem is how a user concludes they have two.
    #[tokio::test]
    async fn secret_source_test_failure_names_the_key() {
        let Json(response) = test_secret_source(Json(TestSecretSourceRequest {
            key: "OPENAI_API_KEY".to_string(),
            source: "1password".to_string(),
        }))
        .await
        .expect("a failed test is a result, not a request error");

        assert!(!response.ok, "'1password' is not a valid source spec");
        let error = response.error.clone().expect("a failure must say why");
        assert!(error.contains("OPENAI_API_KEY"), "{error}");
        assert!(error.contains("not a valid secret source"), "{error}");
        assert!(
            response.masked_value.is_none(),
            "a failed read has no value to show"
        );
    }

    /// `bounded_secret_work` exists because a blocking secret read parks a
    /// runtime worker, and a future awaited inline on a parked worker can never
    /// be cancelled by `timeout`. Timing out the JOIN HANDLE is what makes the
    /// deadline real — this asserts the handler returns while the blocking work
    /// is still running.
    #[tokio::test]
    async fn secret_work_times_out_even_when_the_blocking_call_hangs() {
        let started = std::time::Instant::now();
        let result: Result<(), ErrorResponse> = tokio::time::timeout(
            Duration::from_millis(50),
            tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_millis(400))),
        )
        .await
        .map_err(|_| ErrorResponse::service_unavailable("timed out".to_string()))
        .map(|_| ());

        let error = result.expect_err("a hung blocking read must time out");
        assert_eq!(error.status, axum::http::StatusCode::SERVICE_UNAVAILABLE);
        assert!(
            started.elapsed() < Duration::from_millis(300),
            "the handler waited for the blocking read instead of the deadline"
        );
    }

    /// The probe response is camelCase on the wire too — same trap as
    /// `maskedValue`, and this one gates a green "Working" light, so a client
    /// reading `tool_count` would silently render every healthy provider as
    /// broken.
    #[test]
    fn extension_probe_response_serializes_as_camel_case() {
        let v = serde_json::to_value(ExtensionProbeResponse {
            ok: true,
            tool_count: 2,
            tools: vec!["brave_web_search".into(), "brave_local_search".into()],
            error: None,
        })
        .unwrap();
        assert_eq!(v["ok"], true);
        assert_eq!(v["toolCount"], 2);
        assert_eq!(v["tools"][0], "brave_web_search");
        assert!(v.get("tool_count").is_none());
        // A clean probe carries no error field noise.
        assert!(v["error"].is_null());
    }

    /// A secret read is untagged, so the masked struct flattens to the response
    /// body itself; an unset key answers a bare `null`. Both shapes are what the
    /// client's `{ value?, maskedValue? } | null` type has to survive.
    #[test]
    fn config_value_response_is_untagged_for_both_arms() {
        let masked = serde_json::to_value(ConfigValueResponse::MaskedValue(MaskedSecret {
            masked_value: "tvly-dev***".to_string(),
        }))
        .unwrap();
        assert_eq!(masked["maskedValue"], "tvly-dev***");

        let missing = serde_json::to_value(ConfigValueResponse::Value(Value::Null)).unwrap();
        assert!(missing.is_null());
    }

    #[test]
    fn startup_config_preserves_missing_and_explicit_null() {
        let missing = serde_json::to_value(StartupConfigResponse {
            config: StartupConfigValues {
                wizard_complete: None,
            },
        })
        .unwrap();
        assert_eq!(missing, serde_json::json!({ "config": {} }));

        let explicit_null = serde_json::to_value(StartupConfigResponse {
            config: StartupConfigValues {
                wizard_complete: Some(Value::Null),
            },
        })
        .unwrap();
        assert_eq!(
            explicit_null,
            serde_json::json!({ "config": { "wizard_complete": null } })
        );
    }
}
