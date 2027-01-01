use super::base::{
    endpoint_locality, normalize_endpoint, AdapterAuth, AdapterContract, AdapterLocality,
    BillingClass, ModelInfo, Provider, ProviderDef, ProviderMetadata, ProviderType,
};
use super::credentials::CredentialStamp;
use super::inventory::InventoryIdentityInput;
use super::sovereign_guard::SovereignGuardProvider;
use crate::config::declarative_providers::{DeclarativeCostTier, EnvVarConfig, ProviderEngine};
use crate::config::{DeclarativeProviderConfig, ExtensionConfig};
use crate::model::ModelConfig;
use anyhow::Result;
use futures::future::BoxFuture;
use std::collections::HashMap;
use std::sync::Arc;

pub type ProviderConstructor = Arc<
    dyn Fn(ModelConfig, Vec<ExtensionConfig>) -> BoxFuture<'static, Result<Arc<dyn Provider>>>
        + Send
        + Sync,
>;

pub type ProviderCleanup = Arc<dyn Fn() -> BoxFuture<'static, Result<()>> + Send + Sync>;

pub type ProviderInventoryIdentityResolver =
    Arc<dyn Fn() -> Result<InventoryIdentityInput> + Send + Sync>;

pub type ProviderInventoryConfiguredResolver = Arc<dyn Fn() -> bool + Send + Sync>;

/// Whether an adapter's static catalogue describes its active endpoint (see
/// `ProviderDef::catalogue_describes_endpoint`).
pub type ProviderCatalogueScopeResolver = Arc<dyn Fn() -> bool + Send + Sync>;

/// Resolves an adapter's non-secret billing/locality/auth/endpoint contract at
/// call time (it may read config such as a host setting).
pub type ProviderAdapterContractResolver = Arc<dyn Fn() -> AdapterContract + Send + Sync>;

#[derive(Clone)]
pub struct ProviderEntry {
    metadata: ProviderMetadata,
    pub(crate) constructor: ProviderConstructor,
    pub(crate) inventory_identity: ProviderInventoryIdentityResolver,
    pub(crate) inventory_configured: ProviderInventoryConfiguredResolver,
    pub(crate) catalogue_describes_endpoint: ProviderCatalogueScopeResolver,
    pub(crate) configured_only_by_defaults: ProviderInventoryConfiguredResolver,
    pub(crate) adapter_contract: ProviderAdapterContractResolver,
    pub(crate) cleanup: Option<ProviderCleanup>,
    provider_type: ProviderType,
    supports_inventory_refresh: bool,
    direct_deepseek_thinking_defaults: bool,
}

impl ProviderEntry {
    pub fn metadata(&self) -> &ProviderMetadata {
        &self.metadata
    }

    pub fn provider_type(&self) -> ProviderType {
        self.provider_type
    }

    pub fn supports_inventory_refresh(&self) -> bool {
        self.supports_inventory_refresh
    }

    pub fn inventory_identity(&self) -> Result<InventoryIdentityInput> {
        (self.inventory_identity)()
    }

    pub fn inventory_configured(&self) -> bool {
        (self.inventory_configured)()
    }

    pub fn catalogue_describes_endpoint(&self) -> bool {
        (self.catalogue_describes_endpoint)()
    }

    /// Routing-only: see `ProviderDef::configured_only_by_defaults`. Settings
    /// and the model picker read `inventory_configured`, never this.
    pub fn configured_only_by_defaults(&self) -> bool {
        (self.configured_only_by_defaults)()
    }

    /// The adapter-declared billing/locality/auth/endpoint facts. Never read
    /// from a provider or model name.
    pub fn adapter_contract(&self) -> AdapterContract {
        (self.adapter_contract)()
    }

    fn normalize_model_config(&self, mut model: ModelConfig) -> ModelConfig {
        let requested_output = model.max_tokens;
        model = model.with_canonical_limits(&self.metadata.name);
        let catalog_output = model.max_tokens;
        // Catalog output is a vendor capacity, not this application's default
        // spend authorization. Keep explicit choices; materialize our finite
        // reasoning/nonthinking default for restored configs without a cap.
        model.max_tokens = requested_output;

        if model.context_limit.is_none() {
            if let Some(info) = self
                .metadata
                .known_models
                .iter()
                .find(|m| m.name == model.model_name && m.context_limit > 0)
            {
                model.context_limit = Some(info.context_limit);
            }
        }

        // DeepSeek's documented Flash aliases default to thinking at the
        // direct API. A missing catalog row must not reduce them to the
        // nonthinking 4096-token fallback. This flag is endpoint-qualified at
        // registration; a model name or custom provider id alone is not proof.
        // https://api-docs.deepseek.com/quick_start/pricing/
        // https://api-docs.deepseek.com/api/create-chat-completion/
        if self.direct_deepseek_thinking_defaults
            && model.reasoning.is_none()
            && matches!(
                model.model_name.as_str(),
                "deepseek-flash" | "deepseek-v4-flash" | "deepseek-v4-flash-vision-exp"
            )
        {
            model.reasoning = Some(true);
        }
        let mut model = model.with_explicit_output_default();
        if requested_output.is_none() {
            if let Some(limit) = catalog_output.filter(|limit| *limit > 0) {
                model.max_tokens = model.max_tokens.map(|cap| cap.min(limit));
            }
        }
        model
    }

    pub async fn create_with_default_model(
        &self,
        extensions: Vec<ExtensionConfig>,
    ) -> Result<Arc<dyn Provider>> {
        let default_model = &self.metadata.default_model;
        let model_config = self.normalize_model_config(ModelConfig::new(default_model.as_str())?);
        self.construct_and_wrap(model_config, extensions).await
    }

    pub async fn create(
        &self,
        model: ModelConfig,
        extensions: Vec<ExtensionConfig>,
    ) -> Result<Arc<dyn Provider>> {
        let model = self.normalize_model_config(model);
        self.construct_and_wrap(model, extensions).await
    }

    /// Single choke point: every `Arc<dyn Provider>` the factory mints,
    /// whichever of the two public constructors above was called, passes
    /// through here. Two decorators are installed, in order:
    ///
    /// 1. [`crate::providers::sovereign_guard::SovereignGuardProvider`] —
    ///    always, the data-boundary choke point.
    /// 2. [`crate::providers::cassette::CassetteProvider`] (Lane R1, harness
    ///    improvement loop) — only when `PERMAGENT_PROVIDER_CASSETTE` is set.
    ///    Unset (the default), this branch is never even reached and the
    ///    factory's behavior is byte-for-byte what it was before this lane.
    ///    In `replay:<dir>` mode the real provider is never constructed at
    ///    all (no credentials required, no network, no spend) — the
    ///    cassette IS the provider, built straight from
    ///    `<dir>/cassette.jsonl`. In `record:<dir>` mode the real provider is
    ///    constructed and sovereignty-guarded exactly as it always was, and
    ///    the cassette wraps that, purely observing (recording never changes
    ///    what the caller sees).
    async fn construct_and_wrap(
        &self,
        model: ModelConfig,
        extensions: Vec<ExtensionConfig>,
    ) -> Result<Arc<dyn Provider>> {
        // The ONE place the env var is read. Everything below is a pure
        // function of the parsed mode, so the wiring can be tested without
        // mutating the process environment — which in a parallel test binary
        // would leak a cassette into every OTHER test constructing a
        // provider at the same moment.
        let cassette = match crate::providers::cassette::CassetteMode::from_env() {
            Some(parsed) => Some(parsed.map_err(|reason| anyhow::anyhow!(reason))?),
            None => None,
        };
        self.construct_and_wrap_with_cassette(model, extensions, cassette)
            .await
    }

    async fn construct_and_wrap_with_cassette(
        &self,
        model: ModelConfig,
        extensions: Vec<ExtensionConfig>,
        cassette: Option<crate::providers::cassette::CassetteMode>,
    ) -> Result<Arc<dyn Provider>> {
        let stamp = Some(CredentialStamp::take(&self.metadata.name));
        match cassette {
            Some(crate::providers::cassette::CassetteMode::Replay(dir)) => {
                crate::providers::cassette::CassetteProvider::for_replay(
                    self.metadata.name.clone(),
                    model,
                    dir,
                )
            }
            Some(crate::providers::cassette::CassetteMode::Record(dir)) => {
                let provider = (self.constructor)(model, extensions).await?;
                let guarded = SovereignGuardProvider::wrap_stamped(provider, stamp);
                crate::providers::cassette::CassetteProvider::wrap_for_record(guarded, dir)
            }
            None => {
                let provider = (self.constructor)(model, extensions).await?;
                // Single sovereignty choke point: every provider the factory
                // mints is wrapped so all inference egress passes through the
                // data boundary.
                Ok(SovereignGuardProvider::wrap_stamped(provider, stamp))
            }
        }
    }
}

/// Pure: the adapter contract of a declarative provider, from what its JSON
/// declares and the endpoint its `base_url` resolves to.
///
/// - Billing is the declared `cost_tier` (so `ollama_cloud` is metered and a
///   provider declared `local_free` is self-hosted). With no declared tier an
///   Ollama-engine provider on a loopback endpoint is self-hosted; on any other
///   endpoint billing is `Unknown` (never free); every other engine is metered,
///   matching the runtime's `PaidApi` default.
/// - Locality is read from the resolved endpoint (loopback is local), never
///   from the provider's name.
/// - Auth is a key only when the provider requires one; otherwise keyless.
pub fn declarative_adapter_contract(
    cost_tier: Option<DeclarativeCostTier>,
    engine_is_ollama: bool,
    resolved_base_url: Option<&str>,
    needs_api_key: bool,
) -> AdapterContract {
    let endpoint = resolved_base_url.and_then(|u| normalize_endpoint(u, None));
    let locality = endpoint_locality(endpoint.as_deref());
    let billing = match cost_tier {
        Some(DeclarativeCostTier::LocalFree) => BillingClass::SelfHosted,
        Some(DeclarativeCostTier::Subscription) => BillingClass::Subscription,
        Some(DeclarativeCostTier::PaidApi) => BillingClass::MeteredApi,
        None if engine_is_ollama => {
            if locality == AdapterLocality::Local {
                BillingClass::SelfHosted
            } else {
                BillingClass::Unknown
            }
        }
        None => BillingClass::MeteredApi,
    };
    AdapterContract {
        billing,
        locality,
        auth: if needs_api_key {
            AdapterAuth::ApiKey
        } else {
            AdapterAuth::Keyless
        },
        is_cli: false,
        endpoint,
    }
}

#[derive(Default)]
pub struct ProviderRegistry {
    pub(crate) entries: HashMap<String, ProviderEntry>,
}

impl ProviderRegistry {
    pub fn new() -> Self {
        Self {
            entries: HashMap::new(),
        }
    }

    pub fn register<F>(&mut self, preferred: bool)
    where
        F: ProviderDef + 'static,
    {
        let metadata = F::metadata();
        let name = metadata.name.clone();

        self.entries.insert(
            name,
            ProviderEntry {
                metadata,
                constructor: Arc::new(|model, extensions| {
                    Box::pin(async move {
                        let provider = F::from_env(model, extensions).await?;
                        Ok(Arc::new(provider) as Arc<dyn Provider>)
                    })
                }),
                inventory_identity: Arc::new(F::inventory_identity),
                inventory_configured: Arc::new(F::inventory_configured),
                catalogue_describes_endpoint: Arc::new(F::catalogue_describes_endpoint),
                configured_only_by_defaults: Arc::new(F::configured_only_by_defaults),
                adapter_contract: Arc::new(F::adapter_contract),
                cleanup: None,
                provider_type: if preferred {
                    ProviderType::Preferred
                } else {
                    ProviderType::Builtin
                },
                supports_inventory_refresh: F::supports_inventory_refresh(),
                direct_deepseek_thinking_defaults: false,
            },
        );
    }

    pub fn register_with_name<P, F, G>(
        &mut self,
        config: &DeclarativeProviderConfig,
        provider_type: ProviderType,
        supports_inventory_refresh: bool,
        constructor: F,
        inventory_identity: G,
    ) where
        P: ProviderDef + 'static,
        F: Fn(ModelConfig) -> Result<P::Provider> + Send + Sync + 'static,
        G: Fn() -> Result<InventoryIdentityInput> + Send + Sync + 'static,
    {
        let base_metadata = P::metadata();
        let description = config
            .description
            .clone()
            .unwrap_or_else(|| format!("Custom {} provider", config.display_name));
        let default_model = config
            .models
            .first()
            .map(|m| m.name.clone())
            .unwrap_or_default();
        let known_models: Vec<ModelInfo> = config
            .models
            .iter()
            .map(|m| ModelInfo {
                name: m.name.clone(),
                context_limit: m.context_limit,
                input_token_cost: m.input_token_cost,
                output_token_cost: m.output_token_cost,
                currency: m.currency.clone(),
                supports_cache_control: Some(m.supports_cache_control.unwrap_or(false)),
            })
            .collect();

        let mut config_keys = base_metadata.config_keys.clone();

        if !config.requires_auth {
            // It reads none of the secrets of the provider it is modelled on.
            config_keys.retain(|key| !key.secret);
        } else if let Some(api_key_index) = config_keys.iter().position(|key| key.secret) {
            if !config.api_key_env.is_empty() {
                // The provider's own `requires_auth` decides this, for BOTH
                // Custom and Declarative. Hard-wiring Custom to "optional"
                // made a user-added provider that genuinely needs a key
                // advertise `required: false` on it — which reads as
                // "configured" to any caller that walks `config_keys`, and as
                // "this field is optional" to onboarding and Settings.
                let api_key_required = config.requires_auth;
                config_keys[api_key_index] = super::base::ConfigKey::new(
                    &config.api_key_env,
                    api_key_required,
                    true,
                    None,
                    true,
                );
            }
        }

        if let Some(ref env_vars) = config.env_vars {
            for ev in env_vars {
                // Default primary to `required` so required fields show prominently in the UI
                let primary = ev.primary.unwrap_or(ev.required);
                config_keys.push(super::base::ConfigKey::new(
                    &ev.name,
                    ev.required,
                    ev.secret,
                    ev.default.as_deref(),
                    primary,
                ));
            }
        }

        let custom_metadata = ProviderMetadata {
            name: config.name.clone(),
            display_name: config.display_name.clone(),
            description,
            default_model,
            known_models,
            model_doc_link: base_metadata.model_doc_link,
            config_keys,
            setup_steps: vec![],
            model_selection_hint: None,
        };
        let inventory_config_keys = custom_metadata.config_keys.clone();
        let contract_cost_tier = config.cost_tier;
        let contract_is_ollama = matches!(config.engine, ProviderEngine::Ollama);
        let contract_base_url = config.base_url.clone();
        // Non-secret placeholders only: resolving the endpoint must never read
        // a secret.
        let contract_env_vars: Vec<EnvVarConfig> = config
            .env_vars
            .clone()
            .unwrap_or_default()
            .into_iter()
            .filter(|e| !e.secret)
            .collect();
        let contract_needs_key = config.requires_auth && !config.api_key_env.trim().is_empty();
        // Routing-only (see `ProviderDef::configured_only_by_defaults`): a
        // bundled provider that needs no key is configured by its defaults
        // alone unless one of its own variables is explicitly set. A user's
        // provider file is itself explicit configuration.
        let declarative_default_only =
            provider_type == ProviderType::Declarative && !contract_needs_key;
        let default_evidence_keys: Vec<super::base::ConfigKey> = config
            .env_vars
            .iter()
            .flatten()
            .map(|ev| {
                super::base::ConfigKey::new(
                    &ev.name,
                    ev.required,
                    ev.secret,
                    ev.default.as_deref(),
                    ev.primary.unwrap_or(ev.required),
                )
            })
            .collect();

        self.entries.insert(
            config.name.clone(),
            ProviderEntry {
                metadata: custom_metadata,
                constructor: Arc::new(move |model, _extensions| {
                    let result = constructor(model);
                    Box::pin(async move {
                        let provider = result?;
                        Ok(Arc::new(provider) as Arc<dyn Provider>)
                    })
                }),
                inventory_identity: Arc::new(inventory_identity),
                // A declarative provider's model list is written for its own
                // configured base URL, so it always describes that endpoint.
                catalogue_describes_endpoint: Arc::new(|| true),
                configured_only_by_defaults: Arc::new(move || {
                    declarative_default_only
                        && !default_evidence_keys.iter().any(|key| {
                            super::inventory::config_key_is_explicitly_set(
                                key,
                                crate::config::Config::global(),
                            )
                        })
                }),
                inventory_configured: Arc::new(move || {
                    super::inventory::default_inventory_configured(
                        &inventory_config_keys,
                        crate::config::Config::global(),
                    )
                }),
                adapter_contract: Arc::new(move || {
                    let resolved = crate::config::declarative_providers::expand_env_vars(
                        &contract_base_url,
                        &contract_env_vars,
                    )
                    .ok();
                    declarative_adapter_contract(
                        contract_cost_tier,
                        contract_is_ollama,
                        resolved.as_deref(),
                        contract_needs_key,
                    )
                }),
                cleanup: None,
                provider_type,
                supports_inventory_refresh,
                // Only literal first-party OpenAI-format endpoints qualify.
                // Unresolved environment URLs and lookalike hosts do not.
                direct_deepseek_thinking_defaults: matches!(
                    config.engine,
                    crate::config::declarative_providers::ProviderEngine::OpenAI
                ) && matches!(
                    config.base_url.as_str(),
                    "https://api.deepseek.com"
                        | "https://api.deepseek.com/"
                        | "https://api.deepseek.com/v1"
                        | "https://api.deepseek.com/v1/"
                        | "https://api.deepseek.com/chat/completions"
                        | "https://api.deepseek.com/v1/chat/completions"
                ),
            },
        );
    }

    pub fn set_cleanup(&mut self, name: &str, cleanup: ProviderCleanup) {
        if let Some(entry) = self.entries.get_mut(name) {
            entry.cleanup = Some(cleanup);
        }
    }

    pub fn with_providers<F>(mut self, setup: F) -> Self
    where
        F: FnOnce(&mut Self),
    {
        setup(&mut self);
        self
    }

    pub async fn create(
        &self,
        name: &str,
        model: ModelConfig,
        extensions: Vec<ExtensionConfig>,
    ) -> Result<Arc<dyn Provider>> {
        let entry = self
            .entries
            .get(name)
            .ok_or_else(|| anyhow::anyhow!("Unknown provider: {}", name))?;

        entry.create(model, extensions).await
    }

    pub fn all_metadata_with_types(&self) -> Vec<(ProviderMetadata, ProviderType)> {
        self.entries
            .values()
            .map(|e| (e.metadata.clone(), e.provider_type))
            .collect()
    }

    pub fn remove_custom_providers(&mut self) {
        self.entries.retain(|name, _| !name.starts_with("custom_"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::declarative_providers::register_declarative_provider;
    use crate::providers::base::ConfigKey;

    fn declarative_config(name: &str, requires_auth: bool) -> DeclarativeProviderConfig {
        serde_json::from_value(serde_json::json!({
            "name": name,
            "engine": "openai",
            "display_name": name,
            "api_key_env": "ACME_TEST_API_KEY",
            "base_url": "https://example.invalid",
            "models": [{ "name": "acme-1", "context_limit": 128000 }],
            "requires_auth": requires_auth,
        }))
        .expect("declarative provider fixture")
    }

    fn output_cap_entry(endpoint: &str) -> ProviderEntry {
        let mut config = declarative_config("custom_deepseek", false);
        config.base_url = endpoint.to_string();
        let mut registry = ProviderRegistry::new();
        register_declarative_provider(&mut registry, config, ProviderType::Custom);
        registry.entries.remove("custom_deepseek").unwrap()
    }

    fn restored_flash_config() -> ModelConfig {
        // The production session's persisted shape before factory enrichment.
        serde_json::from_value(serde_json::json!({
            "model_name": "deepseek-v4-flash", "context_limit": 128000,
            "max_tokens": null, "temperature": null,
            "toolshim": false, "toolshim_model": null
        }))
        .unwrap()
    }

    #[test]
    fn henry_output_cap_restored_flash_matches_reservation_and_wire() {
        use crate::cost_router::reservation::plan_reservation_bound_for_prompt;
        use crate::providers::formats::openai::create_request;
        use crate::providers::utils::ImageFormat;
        use crate::session::CostTier;

        let entry = output_cap_entry("https://api.deepseek.com");
        for explicit in [None, Some(1024)] {
            let mut raw = restored_flash_config();
            raw.max_tokens = explicit;
            let config = entry.normalize_model_config(raw);
            assert_eq!(config.reasoning, Some(true));
            assert_eq!(config.context_limit, Some(128000));
            assert_eq!(config.max_tokens, Some(explicit.unwrap_or(32768)));
            let bound = plan_reservation_bound_for_prompt(
                "custom_deepseek",
                &config.model_name,
                CostTier::PaidApi,
                &config,
                2,
                Some(44288),
            )
            .unwrap()
            .unwrap();
            let payload =
                create_request(&config, "fixture", &[], &[], &ImageFormat::OpenAi, true).unwrap();
            assert_eq!(
                payload["max_tokens"].as_u64(),
                Some(bound.output_tokens as u64)
            );
            assert!(bound.amount_usd.is_finite() && bound.amount_usd > 0.0);
            if explicit.is_none() {
                assert_eq!(bound.input_tokens, 70_528);
                assert_eq!(bound.output_tokens, 32_768);
                assert!((bound.amount_usd - 0.12096).abs() < 1e-10);
            }
        }
    }

    #[test]
    fn henry_output_cap_thinking_default_requires_exact_endpoint_and_alias() {
        for endpoint in [
            "https://example.invalid",
            "https://api.deepseek.com.evil.invalid",
            "http://api.deepseek.com",
            "${DEEPSEEK_HOST}",
        ] {
            let entry = output_cap_entry(endpoint);
            assert!(!entry.direct_deepseek_thinking_defaults, "{endpoint}");
            let config = entry.normalize_model_config(restored_flash_config());
            // The known catalog row independently establishes reasoning.
            assert_eq!(config.reasoning, Some(true), "{endpoint}");
            assert_eq!(config.max_tokens, Some(32768), "{endpoint}");
            // Remove catalog identity to exercise only the endpoint fallback.
            let mut entry = output_cap_entry(endpoint);
            entry.metadata.name = "uncatalogued_fixture".into();
            let mut unknown = restored_flash_config();
            unknown.model_name = "uncatalogued_fixture_model".into();
            let unknown = entry.normalize_model_config(unknown);
            assert_eq!(unknown.reasoning, None);
            assert_eq!(unknown.max_tokens, Some(4096));
        }
        let entry = output_cap_entry("https://api.deepseek.com/v1");
        assert!(entry.direct_deepseek_thinking_defaults);
        let mut raw = restored_flash_config();
        raw.model_name = "deepseek-v4-flash-other".to_string();
        assert_eq!(entry.normalize_model_config(raw).max_tokens, Some(4096));
        let mut raw = restored_flash_config();
        raw.reasoning = Some(false);
        let normalized = entry.normalize_model_config(raw);
        assert_eq!(normalized.reasoning, Some(false));
        assert_eq!(normalized.max_tokens, Some(4096));
    }

    #[test]
    fn henry_output_cap_preserves_reasoning_context_and_invalid_explicit_values() {
        use crate::cost_router::reservation::plan_reservation_bound_for_prompt;
        use crate::session::CostTier;
        let entry = output_cap_entry("https://example.invalid");
        let mut raw = restored_flash_config();
        raw.reasoning = Some(true);
        assert_eq!(
            entry.normalize_model_config(raw.clone()).max_tokens,
            Some(32768)
        );
        raw.context_limit = Some(8192);
        let normalized = entry.normalize_model_config(raw);
        assert_eq!(normalized.context_limit, Some(8192));
        assert_eq!(normalized.max_tokens, Some(8192));
        let mut smaller_catalog = restored_flash_config();
        smaller_catalog.model_name = "deepseek-chat".into();
        let normalized = entry.normalize_model_config(smaller_catalog);
        assert!(
            normalized.max_tokens.unwrap() <= 8192,
            "application default must still respect a smaller catalog capacity"
        );
        for cap in [0, -1, 128001] {
            let mut raw = restored_flash_config();
            raw.max_tokens = Some(cap);
            let normalized = entry.normalize_model_config(raw);
            assert_eq!(normalized.max_tokens, Some(cap));
            assert!(plan_reservation_bound_for_prompt(
                "custom_deepseek",
                &normalized.model_name,
                CostTier::PaidApi,
                &normalized,
                2,
                Some(10),
            )
            .is_err());
        }
        // The accounting entry point itself must still fail closed if a
        // caller bypasses factory normalization.
        let raw = restored_flash_config();
        assert!(plan_reservation_bound_for_prompt(
            "custom_deepseek",
            &raw.model_name,
            CostTier::PaidApi,
            &raw,
            2,
            Some(10),
        )
        .is_err());
    }

    fn api_key_of(registry: &ProviderRegistry, name: &str) -> Option<ConfigKey> {
        registry
            .all_metadata_with_types()
            .into_iter()
            .find(|(m, _)| m.name == name)
            .and_then(|(m, _)| {
                m.config_keys
                    .into_iter()
                    .find(|k| k.name == "ACME_TEST_API_KEY")
            })
    }

    /// `api_key_required` used to be `provider_type == Declarative`, so a
    /// user-added (`Custom`) provider that genuinely needs a key advertised
    /// `required: false` on it. Anything walking `config_keys` — the old
    /// Council check, onboarding, the Settings "is this field required?"
    /// prompt — then read an unconfigured provider as configured. The flag
    /// must come from the provider's own `requires_auth`.
    #[test]
    fn custom_provider_api_key_is_required_when_requires_auth() {
        for provider_type in [ProviderType::Custom, ProviderType::Declarative] {
            let mut registry = ProviderRegistry::new();
            register_declarative_provider(
                &mut registry,
                declarative_config("acme_auth", true),
                provider_type,
            );
            let key = api_key_of(&registry, "acme_auth")
                .expect("the api key must survive registration when requires_auth");
            assert!(
                key.required,
                "{provider_type:?} provider with requires_auth must mark its api key required"
            );
            assert!(key.secret && key.primary);
        }
    }

    /// Routing-only backstop: a bundled keyless provider is configured by its
    /// defaults alone until one of its own variables is set; a user's provider
    /// file is explicit configuration; a keyed provider never is. None of this
    /// changes `inventory_configured`, which Settings and the model picker read.
    #[test]
    fn a_bundled_keyless_provider_is_configured_only_by_defaults_for_routing() {
        let keyless = |name: &str| -> DeclarativeProviderConfig {
            serde_json::from_value(serde_json::json!({
                "name": name,
                "engine": "openai",
                "display_name": name,
                "api_key_env": "",
                "base_url": "${PERMAGENT_Q4_UNSET_HOST}/v1/chat/completions",
                "env_vars": [{
                    "name": "PERMAGENT_Q4_UNSET_HOST",
                    "required": false,
                    "secret": false,
                    "primary": true,
                    "default": "http://127.0.0.1:1"
                }],
                "models": [{ "name": "local-1", "context_limit": 4096 }],
                "requires_auth": false,
            }))
            .expect("keyless declarative fixture")
        };
        let mut registry = ProviderRegistry::new();
        register_declarative_provider(
            &mut registry,
            keyless("q4_bundled"),
            ProviderType::Declarative,
        );
        register_declarative_provider(&mut registry, keyless("q4_user"), ProviderType::Custom);
        register_declarative_provider(
            &mut registry,
            declarative_config("q4_keyed", true),
            ProviderType::Declarative,
        );
        let bundled = &registry.entries["q4_bundled"];
        assert!(bundled.configured_only_by_defaults());
        assert!(bundled.inventory_configured(), "Settings still offers it");
        assert!(!registry.entries["q4_user"].configured_only_by_defaults());
        assert!(!registry.entries["q4_keyed"].configured_only_by_defaults());
    }

    // ── Lane R1: the cassette choke point ───────────────────────────────
    //
    // `providers::create` / `create_with_named_model` / `create_with_default
    // _model` (init.rs) are the ONLY ways the CLI and the daemon mint a
    // provider (`goose-cli/src/session/builder.rs`, `session/mod.rs`,
    // `goal_engine.rs`), and every one of them funnels into
    // `ProviderEntry::create*` -> `construct_and_wrap`. These tests pin that
    // funnel by calling the mode-taking half directly, so they never set
    // `PERMAGENT_PROVIDER_CASSETTE` in a parallel test binary where another
    // test could be constructing a provider at the same moment.

    use crate::providers::base::MessageStream;
    use crate::providers::cassette::CassetteMode;
    use crate::providers::errors::ProviderError;
    use rmcp::model::Tool;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct NeverCalledInner;

    #[async_trait::async_trait]
    impl Provider for NeverCalledInner {
        fn get_name(&self) -> &str {
            "never-called-inner"
        }

        fn get_model_config(&self) -> ModelConfig {
            ModelConfig::new_or_fail("inner-model")
        }

        async fn stream(
            &self,
            _model_config: &ModelConfig,
            _session_id: &str,
            _system: &str,
            _messages: &[crate::conversation::message::Message],
            _tools: &[Tool],
        ) -> std::result::Result<MessageStream, ProviderError> {
            panic!("a replayed provider must never reach a real provider's stream()");
        }
    }

    /// Builds an entry whose constructor counts how many times the factory
    /// asked for a REAL provider.
    fn counting_entry(calls: Arc<AtomicUsize>) -> ProviderEntry {
        ProviderEntry {
            metadata: ProviderMetadata {
                name: "cassette_fixture".to_string(),
                display_name: "Cassette Fixture".to_string(),
                description: String::new(),
                default_model: "inner-model".to_string(),
                known_models: vec![],
                model_doc_link: String::new(),
                config_keys: vec![],
                setup_steps: vec![],
                model_selection_hint: None,
            },
            constructor: Arc::new(move |_model, _extensions| {
                let calls = Arc::clone(&calls);
                Box::pin(async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(Arc::new(NeverCalledInner) as Arc<dyn Provider>)
                })
            }),
            inventory_identity: Arc::new(|| -> Result<InventoryIdentityInput> {
                anyhow::bail!("inventory identity is not used by the cassette tests")
            }),
            inventory_configured: Arc::new(|| true),
            catalogue_describes_endpoint: Arc::new(|| true),
            configured_only_by_defaults: Arc::new(|| false),
            adapter_contract: Arc::new(AdapterContract::default),
            cleanup: None,
            provider_type: ProviderType::Builtin,
            supports_inventory_refresh: false,
            direct_deepseek_thinking_defaults: false,
        }
    }

    /// No cassette: byte-for-byte the pre-Lane-R1 behavior — the real
    /// constructor runs and the sovereignty guard is the only decorator.
    #[tokio::test]
    async fn no_cassette_constructs_the_real_provider_exactly_as_before() {
        let calls = Arc::new(AtomicUsize::new(0));
        let entry = counting_entry(Arc::clone(&calls));
        let provider = entry
            .construct_and_wrap_with_cassette(ModelConfig::new_or_fail("inner-model"), vec![], None)
            .await
            .expect("the unwrapped path must still construct");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            provider.get_name(),
            "never-called-inner",
            "the sovereignty guard delegates get_name to the real provider"
        );
    }

    /// `replay:<dir>` never constructs a real provider at all — no
    /// credentials, no network, no spend. This is the property the whole
    /// lane rests on, and it is a property of the FACTORY, not of the
    /// cassette module: a cassette that only worked when a caller
    /// hand-installed it would never be reached by a real `permagent` run.
    #[tokio::test]
    async fn replay_mode_never_constructs_the_real_provider() {
        let dir = std::env::temp_dir().join(format!(
            "registry-cassette-replay-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        // One recorded turn, written through the real record decorator, so
        // replay has something honest to load.
        let seeded = crate::providers::cassette::CassetteProvider::wrap_for_record(
            Arc::new(NeverCalledSeed) as Arc<dyn Provider>,
            dir.clone(),
        )
        .expect("seeding the cassette must succeed");
        seeded
            .complete(
                &ModelConfig::new_or_fail("inner-model"),
                "seed",
                "sys",
                &[crate::conversation::message::Message::user().with_text("hi")],
                &[],
            )
            .await
            .expect("the seed turn must record");

        let calls = Arc::new(AtomicUsize::new(0));
        let entry = counting_entry(Arc::clone(&calls));
        let provider = entry
            .construct_and_wrap_with_cassette(
                ModelConfig::new_or_fail("inner-model"),
                vec![],
                Some(CassetteMode::Replay(dir.clone())),
            )
            .await
            .expect("replay must construct from the seeded cassette");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "replay must never ask the factory for a real provider"
        );
        assert_eq!(
            provider.get_name(),
            "cassette_fixture",
            "a replayed provider keeps the registry entry's identity"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A replay pointed at a directory with no cassette must fail loudly at
    /// construction rather than mint a provider that fabricates answers.
    #[tokio::test]
    async fn replay_mode_with_no_cassette_file_refuses_to_construct() {
        let dir = std::env::temp_dir().join(format!(
            "registry-cassette-missing-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let calls = Arc::new(AtomicUsize::new(0));
        let entry = counting_entry(Arc::clone(&calls));
        // `expect_err` would need `Debug` on the Ok type, and `Arc<dyn Provider>`
        // has none — match instead.
        let constructed = entry
            .construct_and_wrap_with_cassette(
                ModelConfig::new_or_fail("inner-model"),
                vec![],
                Some(CassetteMode::Replay(dir)),
            )
            .await;
        let err = match constructed {
            Ok(_) => panic!("an absent cassette must refuse, never fall back to a live provider"),
            Err(e) => e,
        };
        assert!(err.to_string().contains("no recorded turns"), "got: {err}");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "a failed replay must not silently fall back to constructing the real provider"
        );
    }

    /// `record:<dir>` is the opposite contract: the real provider IS
    /// constructed and IS sovereignty-guarded exactly as without the
    /// cassette — recording observes a live run, it does not replace one.
    #[tokio::test]
    async fn record_mode_still_constructs_and_guards_the_real_provider() {
        let dir = std::env::temp_dir().join(format!(
            "registry-cassette-record-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let calls = Arc::new(AtomicUsize::new(0));
        let entry = counting_entry(Arc::clone(&calls));
        let provider = entry
            .construct_and_wrap_with_cassette(
                ModelConfig::new_or_fail("inner-model"),
                vec![],
                Some(CassetteMode::Record(dir.clone())),
            )
            .await
            .expect("record mode must construct");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "record mode constructs the real provider exactly once"
        );
        assert_eq!(
            provider.get_name(),
            "never-called-inner",
            "the record decorator is transparent about whose traffic it is recording"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A provider that answers one canned turn, used only to put a line in a
    /// cassette file. Separate from [`NeverCalledInner`] because that one
    /// panics on `stream()` by design.
    struct NeverCalledSeed;

    #[async_trait::async_trait]
    impl Provider for NeverCalledSeed {
        fn get_name(&self) -> &str {
            "cassette-seed"
        }

        fn get_model_config(&self) -> ModelConfig {
            ModelConfig::new_or_fail("inner-model")
        }

        async fn stream(
            &self,
            _model_config: &ModelConfig,
            _session_id: &str,
            _system: &str,
            _messages: &[crate::conversation::message::Message],
            _tools: &[Tool],
        ) -> std::result::Result<MessageStream, ProviderError> {
            Ok(crate::providers::base::stream_from_single_message(
                crate::conversation::message::Message::assistant().with_text("seed"),
                crate::providers::base::ProviderUsage::new(
                    "inner-model".to_string(),
                    crate::providers::base::Usage::default(),
                ),
            ))
        }
    }

    /// The other half of the branch: a provider that needs no auth drops the
    /// key entirely rather than carrying a field nobody can fill.
    #[test]
    fn provider_without_requires_auth_drops_its_api_key() {
        let mut registry = ProviderRegistry::new();
        register_declarative_provider(
            &mut registry,
            declarative_config("acme_open", false),
            ProviderType::Custom,
        );
        assert!(api_key_of(&registry, "acme_open").is_none());
        // Nor a second secret, such as OpenAI's extra headers.
        let keys = &registry.entries["acme_open"].metadata.config_keys;
        assert!(keys.iter().all(|key| !key.secret));
    }

    // ── G3b: the adapter contract is declared, never guessed from a name ──

    #[test]
    fn declarative_contract_bills_from_the_declared_tier_not_the_name() {
        // A paid hosted API whose name resembles a local runtime.
        let cloud = declarative_adapter_contract(
            Some(DeclarativeCostTier::PaidApi),
            false,
            Some("https://ollama.com/v1/chat/completions"),
            true,
        );
        assert_eq!(cloud.billing, BillingClass::MeteredApi);
        assert_eq!(cloud.locality, AdapterLocality::Remote);
        assert_eq!(cloud.auth, AdapterAuth::ApiKey);
        assert_eq!(cloud.endpoint.as_deref(), Some("https://ollama.com:443"));

        let lmstudio = declarative_adapter_contract(
            Some(DeclarativeCostTier::LocalFree),
            false,
            Some("http://localhost:1234/v1/chat/completions"),
            false,
        );
        assert_eq!(lmstudio.billing, BillingClass::SelfHosted);
        assert_eq!(lmstudio.locality, AdapterLocality::Local);
        assert_eq!(lmstudio.auth, AdapterAuth::Keyless);
    }

    #[test]
    fn loopback_is_not_proof_of_free_usage() {
        // Declared paid + loopback endpoint: local execution, still metered.
        let proxy = declarative_adapter_contract(
            Some(DeclarativeCostTier::PaidApi),
            false,
            Some("http://127.0.0.1:8080/v1/chat/completions"),
            false,
        );
        assert_eq!(proxy.locality, AdapterLocality::Local);
        assert_eq!(proxy.billing, BillingClass::MeteredApi);
    }

    #[test]
    fn undeclared_ollama_engine_is_self_hosted_only_on_loopback() {
        let local = declarative_adapter_contract(None, true, Some("http://localhost:11434"), false);
        assert_eq!(local.billing, BillingClass::SelfHosted);
        let remote = declarative_adapter_contract(
            None,
            true,
            Some("http://gpu.example.invalid:11434"),
            false,
        );
        assert_eq!(remote.billing, BillingClass::Unknown);
        assert_eq!(remote.locality, AdapterLocality::Remote);
        let unresolved = declarative_adapter_contract(None, true, None, false);
        assert_eq!(unresolved.billing, BillingClass::Unknown);
        assert_eq!(unresolved.locality, AdapterLocality::Unknown);
    }

    #[test]
    fn undeclared_non_ollama_engine_fails_closed_as_metered() {
        let c =
            declarative_adapter_contract(None, false, Some("https://api.example.invalid"), true);
        assert_eq!(c.billing, BillingClass::MeteredApi);
        assert_eq!(c.locality, AdapterLocality::Remote);
    }
}
