use super::base::{ConfigKey, ModelInfo};
use super::canonical::{current_registry, map_provider_name, map_to_canonical_model};
use crate::config::declarative_providers::{DeclarativeProviderConfig, ProviderEngine};
use crate::config::Config;
use crate::session::session_manager::SessionStorage;
use anyhow::Result;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{Pool, Row, Sqlite, Transaction};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use tokio::sync::RwLock;

/// How old a stored model list may get before it is worth listing again. Also
/// the daemon's `model_discovery` loop cadence.
pub const STALE_AFTER_HOURS: i64 = 24;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderInventoryEntry {
    pub provider_id: String,
    pub provider_name: String,
    pub configured: bool,
    pub supports_refresh: bool,
    pub refreshing: bool,
    pub models: Vec<InventoryModel>,
    pub last_updated_at: Option<DateTime<Utc>>,
    pub last_refresh_attempt_at: Option<DateTime<Utc>>,
    pub last_refresh_error: Option<String>,
    pub model_selection_hint: Option<String>,
}

/// Families whose latest model should be surfaced in the compact picker.
/// Each entry is matched against the `family` field of enriched models.
const RECOMMENDED_FAMILIES: &[&str] = &[
    "claude-opus",
    "claude-sonnet",
    "gpt",
    "gpt-mini",
    "glm",
    "gemini-pro",
    "gemini-flash",
    "gemma",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InventoryModel {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub family: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_limit: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<bool>,
    /// Whether this model should appear in the compact recommended picker.
    pub recommended: bool,
}

#[derive(Debug, Clone)]
pub struct InventoryIdentity {
    pub provider_id: String,
    pub provider_family: String,
    pub inventory_key: String,
}

#[derive(Debug, Clone, Default)]
pub struct InventoryIdentityInput {
    pub provider_id: String,
    pub provider_family: String,
    pub public_inputs: BTreeMap<String, String>,
    pub secret_inputs: BTreeMap<String, String>,
}

impl InventoryIdentityInput {
    pub fn new(
        provider_id: impl Into<String>,
        provider_family: impl Into<String>,
    ) -> InventoryIdentityInput {
        InventoryIdentityInput {
            provider_id: provider_id.into(),
            provider_family: provider_family.into(),
            public_inputs: BTreeMap::new(),
            secret_inputs: BTreeMap::new(),
        }
    }

    pub fn with_public(
        mut self,
        key: impl Into<String>,
        value: impl Into<String>,
    ) -> InventoryIdentityInput {
        self.public_inputs.insert(key.into(), value.into());
        self
    }

    pub fn with_secret(
        mut self,
        key: impl Into<String>,
        value: impl Into<String>,
    ) -> InventoryIdentityInput {
        self.secret_inputs.insert(key.into(), value.into());
        self
    }

    pub fn into_identity(self) -> Result<InventoryIdentity> {
        let InventoryIdentityInput {
            provider_id,
            provider_family,
            public_inputs,
            secret_inputs,
        } = self;
        let payload = serde_json::json!({
            "provider_family": provider_family,
            "public_inputs": public_inputs,
            "secret_inputs": secret_inputs,
        });
        let digest = Sha256::digest(serde_json::to_vec(&payload)?);
        Ok(InventoryIdentity {
            provider_id,
            provider_family,
            inventory_key: hex::encode(digest),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefreshSkipReason {
    UnknownProvider,
    NotConfigured,
    DoesNotSupportRefresh,
    AlreadyRefreshing,
}

#[derive(Debug, Clone)]
pub struct RefreshSkip {
    pub provider_id: String,
    pub reason: RefreshSkipReason,
}

#[derive(Debug, Clone, Default)]
pub struct RefreshPlan {
    pub started: Vec<String>,
    pub skipped: Vec<RefreshSkip>,
}

#[derive(Clone)]
pub struct ProviderInventoryService {
    storage: Arc<SessionStorage>,
    refreshing_keys: Arc<RwLock<HashSet<String>>>,
}

#[derive(Debug, Clone)]
struct InventorySnapshot {
    models: Vec<InventoryModel>,
    last_updated_at: Option<DateTime<Utc>>,
    last_refresh_attempt_at: Option<DateTime<Utc>>,
    last_refresh_error: Option<String>,
}

#[derive(Debug, Clone)]
struct ProviderDescriptor {
    provider_id: String,
    provider_name: String,
    identity: InventoryIdentity,
    configured: bool,
    supports_refresh: bool,
    static_models: Vec<ModelInfo>,
    model_selection_hint: Option<String>,
}

impl ProviderInventoryService {
    pub fn new(storage: Arc<SessionStorage>) -> ProviderInventoryService {
        ProviderInventoryService {
            storage,
            refreshing_keys: Arc::new(RwLock::new(HashSet::new())),
        }
    }

    pub async fn entry_for_provider(
        &self,
        provider_id: &str,
    ) -> Result<Option<ProviderInventoryEntry>> {
        let Some(descriptor) = self.describe_provider(provider_id).await? else {
            return Ok(None);
        };
        let snapshot = self.read_snapshot(&descriptor.identity).await?;
        let refreshing = self
            .refreshing_keys
            .read()
            .await
            .contains(&descriptor.identity.inventory_key);
        let models = inventory_models_from_snapshot(
            snapshot.as_ref(),
            &descriptor.identity.provider_family,
            &descriptor.static_models,
        );

        Ok(Some(ProviderInventoryEntry {
            provider_id: descriptor.provider_id,
            provider_name: descriptor.provider_name,
            configured: descriptor.configured,
            supports_refresh: descriptor.supports_refresh,
            refreshing,
            models,
            last_updated_at: snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.last_updated_at),
            last_refresh_attempt_at: snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.last_refresh_attempt_at),
            last_refresh_error: snapshot.and_then(|snapshot| snapshot.last_refresh_error),
            model_selection_hint: descriptor.model_selection_hint,
        }))
    }

    pub async fn entries(&self, provider_ids: &[String]) -> Result<Vec<ProviderInventoryEntry>> {
        let ids = self.resolve_provider_ids(provider_ids).await;
        let mut entries = Vec::with_capacity(ids.len());
        for provider_id in ids {
            if let Some(entry) = self.entry_for_provider(&provider_id).await? {
                entries.push(entry);
            }
        }
        Ok(entries)
    }

    pub async fn plan_refresh(&self, provider_ids: &[String]) -> Result<RefreshPlan> {
        let ids = self.resolve_provider_ids(provider_ids).await;
        let mut plan = RefreshPlan::default();

        for provider_id in ids {
            let Some(descriptor) = self.describe_provider(&provider_id).await? else {
                plan.skipped.push(RefreshSkip {
                    provider_id,
                    reason: RefreshSkipReason::UnknownProvider,
                });
                continue;
            };

            if !descriptor.supports_refresh {
                plan.skipped.push(RefreshSkip {
                    provider_id: descriptor.provider_id,
                    reason: RefreshSkipReason::DoesNotSupportRefresh,
                });
                continue;
            }

            if !descriptor.configured {
                plan.skipped.push(RefreshSkip {
                    provider_id: descriptor.provider_id,
                    reason: RefreshSkipReason::NotConfigured,
                });
                continue;
            }

            let mut refreshing_keys = self.refreshing_keys.write().await;
            if refreshing_keys.contains(&descriptor.identity.inventory_key) {
                plan.skipped.push(RefreshSkip {
                    provider_id: descriptor.provider_id,
                    reason: RefreshSkipReason::AlreadyRefreshing,
                });
                continue;
            }

            refreshing_keys.insert(descriptor.identity.inventory_key.clone());
            drop(refreshing_keys);

            self.mark_refresh_started(&descriptor.identity).await?;
            plan.started.push(descriptor.provider_id);
        }

        Ok(plan)
    }

    pub async fn store_refreshed_models(
        &self,
        provider_id: &str,
        model_ids: &[String],
    ) -> Result<()> {
        let descriptor = self.require_provider(provider_id).await?;
        let models =
            enrich_model_ids_with_canonical(&descriptor.identity.provider_family, model_ids);
        let now = Utc::now();
        let pool = self.storage.pool().await?;
        let mut tx = pool.begin().await?;

        sqlx::query(
            r#"
            INSERT INTO provider_inventory_entries (
                inventory_key,
                provider_id,
                provider_family,
                last_updated_at,
                last_refresh_attempt_at,
                last_refresh_error,
                updated_at
            ) VALUES (?, ?, ?, ?, ?, NULL, CURRENT_TIMESTAMP)
            ON CONFLICT(inventory_key) DO UPDATE SET
                provider_id = excluded.provider_id,
                provider_family = excluded.provider_family,
                last_updated_at = excluded.last_updated_at,
                last_refresh_attempt_at = excluded.last_refresh_attempt_at,
                last_refresh_error = NULL,
                updated_at = CURRENT_TIMESTAMP
            "#,
        )
        .bind(&descriptor.identity.inventory_key)
        .bind(&descriptor.identity.provider_id)
        .bind(&descriptor.identity.provider_family)
        .bind(now.to_rfc3339())
        .bind(now.to_rfc3339())
        .execute(&mut *tx)
        .await?;

        sqlx::query("DELETE FROM provider_inventory_models WHERE inventory_key = ?")
            .bind(&descriptor.identity.inventory_key)
            .execute(&mut *tx)
            .await?;

        for (ordinal, model) in models.iter().enumerate() {
            sqlx::query(
                r#"
                INSERT INTO provider_inventory_models (
                    inventory_key,
                    ordinal,
                    model_id,
                    name,
                    family,
                    context_limit,
                    reasoning,
                    recommended
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?)
                "#,
            )
            .bind(&descriptor.identity.inventory_key)
            .bind(i64::try_from(ordinal)?)
            .bind(&model.id)
            .bind(&model.name)
            .bind(&model.family)
            .bind(model.context_limit.map(i64::try_from).transpose()?)
            .bind(model.reasoning)
            .bind(model.recommended)
            .execute(&mut *tx)
            .await?;
        }

        tx.commit().await?;
        self.refreshing_keys
            .write()
            .await
            .remove(&descriptor.identity.inventory_key);
        Ok(())
    }

    pub async fn store_refresh_error(
        &self,
        provider_id: &str,
        error: impl Into<String>,
    ) -> Result<()> {
        let descriptor = self.require_provider(provider_id).await?;
        let error = error.into();
        let existing = self.read_snapshot(&descriptor.identity).await?;

        sqlx::query(
            r#"
            INSERT INTO provider_inventory_entries (
                inventory_key,
                provider_id,
                provider_family,
                last_updated_at,
                last_refresh_attempt_at,
                last_refresh_error,
                updated_at
            ) VALUES (?, ?, ?, ?, ?, ?, CURRENT_TIMESTAMP)
            ON CONFLICT(inventory_key) DO UPDATE SET
                provider_id = excluded.provider_id,
                provider_family = excluded.provider_family,
                last_updated_at = excluded.last_updated_at,
                last_refresh_attempt_at = excluded.last_refresh_attempt_at,
                last_refresh_error = excluded.last_refresh_error,
                updated_at = CURRENT_TIMESTAMP
            "#,
        )
        .bind(&descriptor.identity.inventory_key)
        .bind(&descriptor.identity.provider_id)
        .bind(&descriptor.identity.provider_family)
        .bind(existing.and_then(|snapshot| snapshot.last_updated_at.map(|time| time.to_rfc3339())))
        .bind(Utc::now().to_rfc3339())
        .bind(error)
        .execute(self.storage.pool().await?)
        .await?;

        self.refreshing_keys
            .write()
            .await
            .remove(&descriptor.identity.inventory_key);
        Ok(())
    }

    pub fn is_stale(entry: &ProviderInventoryEntry) -> bool {
        let Some(last_updated_at) = entry.last_updated_at else {
            return false;
        };
        entry.supports_refresh && Utc::now() - last_updated_at > Duration::hours(STALE_AFTER_HOURS)
    }

    async fn describe_provider(&self, provider_id: &str) -> Result<Option<ProviderDescriptor>> {
        let entry = match crate::providers::get_from_registry(provider_id).await {
            Ok(entry) => entry,
            Err(_) => return Ok(None),
        };
        let metadata = entry.metadata().clone();
        let identity = crate::providers::inventory_identity(provider_id)
            .await
            .unwrap_or_else(|_| fallback_inventory_identity(provider_id))
            .into_identity()?;

        Ok(Some(ProviderDescriptor {
            provider_id: metadata.name.clone(),
            provider_name: metadata.display_name.clone(),
            identity,
            configured: entry.inventory_configured(),
            supports_refresh: entry.supports_inventory_refresh(),
            static_models: metadata.known_models,
            model_selection_hint: metadata.model_selection_hint,
        }))
    }

    async fn require_provider(&self, provider_id: &str) -> Result<ProviderDescriptor> {
        self.describe_provider(provider_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("Unknown provider: {}", provider_id))
    }

    async fn mark_refresh_started(&self, identity: &InventoryIdentity) -> Result<()> {
        let existing = self.read_snapshot(identity).await?;

        sqlx::query(
            r#"
            INSERT INTO provider_inventory_entries (
                inventory_key,
                provider_id,
                provider_family,
                last_updated_at,
                last_refresh_attempt_at,
                last_refresh_error,
                updated_at
            ) VALUES (?, ?, ?, ?, ?, NULL, CURRENT_TIMESTAMP)
            ON CONFLICT(inventory_key) DO UPDATE SET
                provider_id = excluded.provider_id,
                provider_family = excluded.provider_family,
                last_updated_at = excluded.last_updated_at,
                last_refresh_attempt_at = excluded.last_refresh_attempt_at,
                last_refresh_error = NULL,
                updated_at = CURRENT_TIMESTAMP
            "#,
        )
        .bind(&identity.inventory_key)
        .bind(&identity.provider_id)
        .bind(&identity.provider_family)
        .bind(existing.and_then(|snapshot| snapshot.last_updated_at.map(|time| time.to_rfc3339())))
        .bind(Utc::now().to_rfc3339())
        .execute(self.storage.pool().await?)
        .await?;

        Ok(())
    }

    async fn read_snapshot(
        &self,
        identity: &InventoryIdentity,
    ) -> Result<Option<InventorySnapshot>> {
        let pool = self.storage.pool().await?;
        let entry = sqlx::query(
            r#"
            SELECT last_updated_at, last_refresh_attempt_at, last_refresh_error
            FROM provider_inventory_entries
            WHERE inventory_key = ?
            "#,
        )
        .bind(&identity.inventory_key)
        .fetch_optional(pool)
        .await?;

        let Some(entry) = entry else {
            return Ok(None);
        };

        let last_updated_at = parse_optional_datetime(entry.try_get("last_updated_at")?)?;
        let last_refresh_attempt_at =
            parse_optional_datetime(entry.try_get("last_refresh_attempt_at")?)?;
        let last_refresh_error = entry.try_get("last_refresh_error")?;

        let rows = sqlx::query(
            r#"
            SELECT model_id, name, family, context_limit, reasoning, recommended
            FROM provider_inventory_models
            WHERE inventory_key = ?
            ORDER BY ordinal
            "#,
        )
        .bind(&identity.inventory_key)
        .fetch_all(pool)
        .await?;

        let models = rows
            .into_iter()
            .map(|row| {
                Ok(InventoryModel {
                    id: row.try_get("model_id")?,
                    name: row.try_get("name")?,
                    family: row.try_get("family")?,
                    context_limit: row
                        .try_get::<Option<i64>, _>("context_limit")?
                        .map(usize::try_from)
                        .transpose()?,
                    reasoning: row.try_get("reasoning")?,
                    recommended: row
                        .try_get::<Option<bool>, _>("recommended")?
                        .unwrap_or(false),
                })
            })
            .collect::<Result<Vec<_>, anyhow::Error>>()?;

        Ok(Some(InventorySnapshot {
            models,
            last_updated_at,
            last_refresh_attempt_at,
            last_refresh_error,
        }))
    }

    async fn resolve_provider_ids(&self, provider_ids: &[String]) -> Vec<String> {
        let mut ids = if provider_ids.is_empty() {
            crate::providers::providers()
                .await
                .into_iter()
                .map(|(metadata, _)| metadata.name)
                .collect::<Vec<_>>()
        } else {
            provider_ids.to_vec()
        };
        ids.sort();
        ids.dedup();
        ids
    }
}

pub fn default_inventory_identity(
    provider_id: &str,
    provider_family: &str,
    config_keys: &[ConfigKey],
    config: &Config,
) -> InventoryIdentityInput {
    let mut identity = InventoryIdentityInput::new(provider_id, provider_family);

    for key in config_keys {
        if key.secret {
            if let Some(value) = config_secret_value(config, &key.name) {
                identity.secret_inputs.insert(key.name.clone(), value);
            }
        } else if let Some(value) = config_param_value(config, &key.name) {
            identity.public_inputs.insert(key.name.clone(), value);
        }
    }

    identity
}

pub fn default_inventory_configured(config_keys: &[ConfigKey], config: &Config) -> bool {
    config_keys.iter().all(|key| {
        if !key.required {
            return true;
        }
        if key.default.is_some() {
            return true;
        }
        if key.secret {
            config.get_secret::<serde_json::Value>(&key.name).is_ok()
        } else {
            config.get_param::<serde_json::Value>(&key.name).is_ok()
        }
    })
}

/// Routing-only: whether `config_keys` read as configured purely through
/// compiled defaults. False when a required key has no default (its presence is
/// what [`default_inventory_configured`] checks) or when any evidence key (the
/// primary keys, or every key when none is primary) is explicitly set in the
/// environment, the config file or the secret store. Settings never reads this;
/// it only stops the routing inventory from treating a default as evidence.
pub fn default_configured_only_by_defaults(config_keys: &[ConfigKey], config: &Config) -> bool {
    if config_keys
        .iter()
        .any(|key| key.required && key.default.is_none())
    {
        return false;
    }
    let primary: Vec<&ConfigKey> = config_keys.iter().filter(|key| key.primary).collect();
    let evidence = if primary.is_empty() {
        config_keys.iter().collect()
    } else {
        primary
    };
    !evidence
        .iter()
        .any(|key| config_key_is_explicitly_set(key, config))
}

/// Whether `key` has a value of its own in the environment, the config file or
/// the secret store. A compiled default is not one.
pub fn config_key_is_explicitly_set(key: &ConfigKey, config: &Config) -> bool {
    if key.secret {
        config.get_secret::<serde_json::Value>(&key.name).is_ok()
    } else {
        config.get_param::<serde_json::Value>(&key.name).is_ok()
    }
}

pub fn declarative_inventory_identity(
    config: &DeclarativeProviderConfig,
) -> Result<InventoryIdentityInput> {
    let global = Config::global();
    let mut identity = InventoryIdentityInput::new(
        config.name.clone(),
        config
            .catalog_provider_id
            .clone()
            .unwrap_or_else(|| match config.engine {
                ProviderEngine::OpenAI => "openai".to_string(),
                ProviderEngine::Anthropic => "anthropic".to_string(),
                ProviderEngine::Ollama => "ollama".to_string(),
            }),
    );

    identity
        .public_inputs
        .insert("base_url".to_string(), config.base_url.clone());

    if let Some(base_path) = &config.base_path {
        identity
            .public_inputs
            .insert("base_path".to_string(), base_path.clone());
    }
    if let Some(catalog_provider_id) = &config.catalog_provider_id {
        identity.public_inputs.insert(
            "catalog_provider_id".to_string(),
            catalog_provider_id.clone(),
        );
    }
    if let Some(dynamic_models) = config.dynamic_models {
        identity
            .public_inputs
            .insert("dynamic_models".to_string(), dynamic_models.to_string());
    }
    identity.public_inputs.insert(
        "skip_canonical_filtering".to_string(),
        config.skip_canonical_filtering.to_string(),
    );
    if !config.models.is_empty() {
        identity.public_inputs.insert(
            "models".to_string(),
            serde_json::to_string(
                &config
                    .models
                    .iter()
                    .map(|model| &model.name)
                    .collect::<Vec<_>>(),
            )?,
        );
    }
    if let Some(headers) = &config.headers {
        identity
            .public_inputs
            .insert("headers".to_string(), serialize_string_map(headers)?);
    }
    if config.requires_auth && !config.api_key_env.is_empty() {
        if let Some(value) = config_secret_value(global, &config.api_key_env) {
            identity
                .secret_inputs
                .insert(config.api_key_env.clone(), value);
        }
    }

    Ok(identity)
}

pub fn config_param_value(config: &Config, key: &str) -> Option<String> {
    config
        .get_param::<serde_json::Value>(key)
        .ok()
        .and_then(|value| normalize_json_value(&value))
}

pub fn config_secret_value(config: &Config, key: &str) -> Option<String> {
    config
        .get_secret::<serde_json::Value>(key)
        .ok()
        .and_then(|value| normalize_json_value(&value))
}

pub fn serialize_string_map(map: &HashMap<String, String>) -> Result<String> {
    let ordered = map
        .iter()
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect::<BTreeMap<_, _>>();
    Ok(serde_json::to_string(&ordered)?)
}

fn parse_optional_datetime(value: Option<String>) -> Result<Option<DateTime<Utc>>> {
    value
        .map(|value| value.parse::<DateTime<Utc>>())
        .transpose()
        .map_err(Into::into)
}

fn normalize_json_value(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::Null => None,
        serde_json::Value::String(value) if value.is_empty() => None,
        serde_json::Value::String(value) => Some(value.clone()),
        other => serde_json::to_string(other).ok(),
    }
}

fn fallback_inventory_identity(provider_id: &str) -> InventoryIdentityInput {
    InventoryIdentityInput::new(
        provider_id.to_string(),
        map_provider_name(provider_id).to_string(),
    )
}

fn enrich_model_ids_with_canonical(
    provider_family: &str,
    model_ids: &[String],
) -> Vec<InventoryModel> {
    let mut models: Vec<InventoryModel> = Vec::new();
    let mut seen_names: HashSet<String> = HashSet::new();

    for id in model_ids {
        let model = enriched_model(provider_family, id, None);
        if !seen_names.insert(model.name.clone()) {
            continue;
        }
        models.push(model);
    }

    // For databricks, prefer goose- prefixed model_ids when there are duplicates.
    // Re-scan: if a later model_id with "goose-" prefix maps to the same display name,
    // swap it in.
    if provider_family == "databricks" {
        let mut name_to_idx: HashMap<String, usize> = HashMap::new();
        for (idx, model) in models.iter().enumerate() {
            name_to_idx.insert(model.name.clone(), idx);
        }
        for id in model_ids {
            if !id.starts_with("goose-") {
                continue;
            }
            let candidate = enriched_model(provider_family, id, None);
            if let Some(&idx) = name_to_idx.get(&candidate.name) {
                if !models[idx].id.starts_with("goose-") {
                    models[idx].id = candidate.id;
                }
            }
        }
    }

    // Mark the latest model per recommended family.
    let mut seen_recommended_families: HashSet<String> = HashSet::new();
    for model in &mut models {
        if let Some(family) = &model.family {
            if RECOMMENDED_FAMILIES.contains(&family.as_str())
                && seen_recommended_families.insert(family.clone())
            {
                model.recommended = true;
            }
        }
    }

    models
}

fn configured_models_to_inventory(
    provider_family: &str,
    models: &[ModelInfo],
) -> Vec<InventoryModel> {
    let mut result: Vec<InventoryModel> = Vec::new();
    let mut seen_names: HashSet<String> = HashSet::new();
    for model in models {
        let enriched = enriched_model(provider_family, &model.name, Some(model.context_limit));
        if seen_names.insert(enriched.name.clone()) {
            result.push(enriched);
        }
    }

    let mut seen_recommended_families: HashSet<String> = HashSet::new();
    for model in &mut result {
        if let Some(family) = &model.family {
            if RECOMMENDED_FAMILIES.contains(&family.as_str())
                && seen_recommended_families.insert(family.clone())
            {
                model.recommended = true;
            }
        }
    }

    result
}

fn inventory_models_from_snapshot(
    snapshot: Option<&InventorySnapshot>,
    provider_family: &str,
    configured_models: &[ModelInfo],
) -> Vec<InventoryModel> {
    match snapshot {
        Some(snapshot) if !snapshot.models.is_empty() || snapshot.last_updated_at.is_some() => {
            snapshot.models.clone()
        }
        _ => configured_models_to_inventory(provider_family, configured_models),
    }
}

fn enriched_model(
    provider_family: &str,
    model_id: &str,
    fallback_context_limit: Option<usize>,
) -> InventoryModel {
    // `current()`, not `bundled()`: a model only the refreshed price table knows
    // still gets its canonical name, family and limits.
    let registry = current_registry().ok();
    let canonical = registry.as_ref().and_then(|registry| {
        let canonical_id = map_to_canonical_model(provider_family, model_id, registry)?;
        let (provider, model) = canonical_id.split_once('/')?;
        registry.get(provider, model).cloned()
    });

    InventoryModel {
        id: model_id.to_string(),
        name: canonical
            .as_ref()
            .map(|model| model.name.clone())
            .unwrap_or_else(|| model_id.to_string()),
        family: canonical.as_ref().and_then(|model| model.family.clone()),
        context_limit: canonical
            .as_ref()
            .map(|model| model.limit.context)
            .or(fallback_context_limit),
        reasoning: canonical.as_ref().and_then(|model| model.reasoning),
        recommended: false,
    }
}

pub async fn create_tables(pool: &Pool<Sqlite>) -> Result<()> {
    sqlx::query(
        r#"
        CREATE TABLE IF NOT EXISTS provider_inventory_entries (
            inventory_key TEXT PRIMARY KEY,
            provider_id TEXT NOT NULL,
            provider_family TEXT NOT NULL,
            last_updated_at TEXT,
            last_refresh_attempt_at TEXT,
            last_refresh_error TEXT,
            created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
            updated_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP
        )
        "#,
    )
    .execute(pool)
    .await?;

    sqlx::query(
        r#"
        CREATE TABLE IF NOT EXISTS provider_inventory_models (
            inventory_key TEXT NOT NULL REFERENCES provider_inventory_entries(inventory_key) ON DELETE CASCADE,
            ordinal INTEGER NOT NULL,
            model_id TEXT NOT NULL,
            name TEXT NOT NULL,
            family TEXT,
            context_limit INTEGER,
            reasoning BOOLEAN,
            recommended BOOLEAN,
            PRIMARY KEY (inventory_key, ordinal)
        )
        "#,
    )
    .execute(pool)
    .await?;

    sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_provider_inventory_provider_id ON provider_inventory_entries(provider_id)",
    )
    .execute(pool)
    .await?;

    crate::session::spectral_schema::apply_provider_inventory_model_columns(pool).await?;
    Ok(())
}

pub async fn create_tables_in_tx(tx: &mut Transaction<'_, Sqlite>) -> Result<()> {
    sqlx::query(
        r#"
        CREATE TABLE IF NOT EXISTS provider_inventory_entries (
            inventory_key TEXT PRIMARY KEY,
            provider_id TEXT NOT NULL,
            provider_family TEXT NOT NULL,
            last_updated_at TEXT,
            last_refresh_attempt_at TEXT,
            last_refresh_error TEXT,
            created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
            updated_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP
        )
        "#,
    )
    .execute(&mut **tx)
    .await?;

    sqlx::query(
        r#"
        CREATE TABLE IF NOT EXISTS provider_inventory_models (
            inventory_key TEXT NOT NULL REFERENCES provider_inventory_entries(inventory_key) ON DELETE CASCADE,
            ordinal INTEGER NOT NULL,
            model_id TEXT NOT NULL,
            name TEXT NOT NULL,
            family TEXT,
            context_limit INTEGER,
            reasoning BOOLEAN,
            recommended BOOLEAN,
            PRIMARY KEY (inventory_key, ordinal)
        )
        "#,
    )
    .execute(&mut **tx)
    .await?;

    sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_provider_inventory_provider_id ON provider_inventory_entries(provider_id)",
    )
    .execute(&mut **tx)
    .await?;

    Ok(())
}

// ── Read-only discovered-model API ───────────────────────────────────────────
//
// The routes, the cost router and the eval all want "what models did the
// provider's API say it serves", WITHOUT constructing a provider or knowing the
// secret-derived `inventory_key`. These functions read the stored rows by
// `provider_id` and take the most recently refreshed entry per provider. They
// never write and never fail: a missing/empty table (or an unreadable pool)
// reads as "nothing discovered".

/// One model the provider's own API reported, as stored by a successful refresh.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiscoveredModel {
    pub id: String,
    pub context_limit: Option<usize>,
    pub recommended: bool,
    /// True when `providers::canonical` can price this model (the same lookup
    /// the cost ledger and the cheap ladder bill against).
    pub priced: bool,
    /// When this provider's inventory entry was first stored. Per-entry, not
    /// per-model: the store replaces the whole model list on each refresh.
    pub first_seen: Option<DateTime<Utc>>,
    /// When the entry was last refreshed successfully.
    pub last_seen: Option<DateTime<Utc>>,
}

/// A provider's stored discovery result plus when it was last refreshed.
#[derive(Debug, Clone, PartialEq)]
pub struct DiscoveredSnapshot {
    pub models: Vec<DiscoveredModel>,
    pub last_updated_at: DateTime<Utc>,
}

/// Whether a stored refresh at `updated_at` is still fresh at `now`
/// (inside the same window `is_stale` uses).
pub fn discovered_is_fresh(updated_at: DateTime<Utc>, now: DateTime<Utc>) -> bool {
    now - updated_at <= Duration::hours(STALE_AFTER_HOURS)
}

fn parse_created_at(value: Option<String>) -> Option<DateTime<Utc>> {
    let value = value?;
    if let Ok(parsed) = DateTime::parse_from_rfc3339(&value) {
        return Some(parsed.with_timezone(&Utc));
    }
    chrono::NaiveDateTime::parse_from_str(&value, "%Y-%m-%d %H:%M:%S")
        .ok()
        .map(|naive| naive.and_utc())
}

/// Read every provider's latest successful discovery from `pool`.
pub async fn all_discovered_snapshots_in(
    pool: &Pool<Sqlite>,
) -> BTreeMap<String, DiscoveredSnapshot> {
    read_discovered_snapshots(pool).await.unwrap_or_default()
}

async fn read_discovered_snapshots(
    pool: &Pool<Sqlite>,
) -> Result<BTreeMap<String, DiscoveredSnapshot>> {
    let entries = sqlx::query(
        r#"
        SELECT inventory_key, provider_id, last_updated_at,
               CAST(created_at AS TEXT) AS created_at
        FROM provider_inventory_entries
        WHERE last_updated_at IS NOT NULL
        "#,
    )
    .fetch_all(pool)
    .await?;

    // (updated_at, first_seen, inventory_key) of the newest entry per provider.
    #[allow(clippy::type_complexity)]
    let mut latest: BTreeMap<String, (DateTime<Utc>, Option<DateTime<Utc>>, String)> =
        BTreeMap::new();
    for row in entries {
        let provider_id: String = row.try_get("provider_id")?;
        let key: String = row.try_get("inventory_key")?;
        let Some(updated) = parse_optional_datetime(row.try_get("last_updated_at")?)? else {
            continue;
        };
        let created = parse_created_at(row.try_get("created_at")?);
        let newer = latest
            .get(&provider_id)
            .map(|(existing, _, _)| updated > *existing)
            .unwrap_or(true);
        if newer {
            latest.insert(provider_id, (updated, created, key));
        }
    }

    let mut out = BTreeMap::new();
    for (provider_id, (updated, created, key)) in latest {
        let rows = sqlx::query(
            r#"
            SELECT model_id, context_limit, recommended
            FROM provider_inventory_models
            WHERE inventory_key = ?
            ORDER BY ordinal
            "#,
        )
        .bind(&key)
        .fetch_all(pool)
        .await?;
        let mut models = Vec::with_capacity(rows.len());
        for row in rows {
            let id: String = row.try_get("model_id")?;
            let priced =
                super::canonical::published_prices::display_price(&provider_id, &id).is_some();
            models.push(DiscoveredModel {
                priced,
                context_limit: row
                    .try_get::<Option<i64>, _>("context_limit")?
                    .and_then(|v| usize::try_from(v).ok()),
                recommended: row
                    .try_get::<Option<bool>, _>("recommended")?
                    .unwrap_or(false),
                id,
                first_seen: created,
                last_seen: Some(updated),
            });
        }
        out.insert(
            provider_id,
            DiscoveredSnapshot {
                models,
                last_updated_at: updated,
            },
        );
    }
    Ok(out)
}

/// The latest stored discovery for one provider (with its refresh time), or
/// `None` when nothing was ever stored or the store is unreadable.
pub async fn discovered_snapshot_in(
    pool: &Pool<Sqlite>,
    provider: &str,
) -> Option<DiscoveredSnapshot> {
    all_discovered_snapshots_in(pool).await.remove(provider)
}

/// `discovered_models` over the process's session database.
pub async fn discovered_models(provider: &str) -> Vec<DiscoveredModel> {
    discovered_snapshot(provider)
        .await
        .map(|s| s.models)
        .unwrap_or_default()
}

/// Every provider's discovered models, keyed by provider id.
pub async fn all_discovered() -> BTreeMap<String, Vec<DiscoveredModel>> {
    all_discovered_snapshots()
        .await
        .into_iter()
        .map(|(provider, snapshot)| (provider, snapshot.models))
        .collect()
}

/// The latest stored discovery for one provider, from the session database.
pub async fn discovered_snapshot(provider: &str) -> Option<DiscoveredSnapshot> {
    all_discovered_snapshots().await.remove(provider)
}

/// Forget the stored model lists of one provider. They were listed for an
/// account, and that account may be another one now.
pub async fn forget_models_in(pool: &Pool<Sqlite>, provider: &str) -> Result<()> {
    let mut tx = pool.begin().await?;
    sqlx::query(
        "DELETE FROM provider_inventory_models WHERE inventory_key IN \
         (SELECT inventory_key FROM provider_inventory_entries WHERE provider_id = ?)",
    )
    .bind(provider)
    .execute(&mut *tx)
    .await?;
    sqlx::query("DELETE FROM provider_inventory_entries WHERE provider_id = ?")
        .bind(provider)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

/// Every provider's latest stored discovery, from the session database.
pub async fn all_discovered_snapshots() -> BTreeMap<String, DiscoveredSnapshot> {
    let manager = crate::session::session_manager::SessionManager::instance();
    match manager.storage().pool_clone().await {
        Ok(pool) => all_discovered_snapshots_in(&pool).await,
        Err(_) => BTreeMap::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inventory_identity_hash_changes_with_secret_inputs() {
        let left = InventoryIdentityInput::new("openai", "openai")
            .with_public("host", "https://api.openai.com")
            .with_secret("api_key", "secret-a")
            .into_identity()
            .unwrap();
        let right = InventoryIdentityInput::new("openai", "openai")
            .with_public("host", "https://api.openai.com")
            .with_secret("api_key", "secret-b")
            .into_identity()
            .unwrap();

        assert_ne!(left.inventory_key, right.inventory_key);
    }

    #[test]
    fn configured_models_use_canonical_enrichment() {
        let models =
            configured_models_to_inventory("anthropic", &[ModelInfo::new("claude-sonnet-4-5", 0)]);

        assert_eq!(models.len(), 1);
        assert!(models[0].name.contains("Claude"));
    }

    #[test]
    fn inventory_uses_configured_models_before_first_successful_refresh() {
        let configured_models = [ModelInfo::new("claude-sonnet-4-5", 0)];
        let snapshot = InventorySnapshot {
            models: vec![],
            last_updated_at: None,
            last_refresh_attempt_at: Some(Utc::now()),
            last_refresh_error: Some("auth failed".to_string()),
        };

        let models =
            inventory_models_from_snapshot(Some(&snapshot), "anthropic", &configured_models);

        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "claude-sonnet-4-5");
    }

    #[test]
    fn inventory_preserves_empty_models_after_successful_refresh() {
        let configured_models = [ModelInfo::new("claude-sonnet-4-5", 0)];
        let snapshot = InventorySnapshot {
            models: vec![],
            last_updated_at: Some(Utc::now()),
            last_refresh_attempt_at: Some(Utc::now()),
            last_refresh_error: None,
        };

        let models =
            inventory_models_from_snapshot(Some(&snapshot), "anthropic", &configured_models);

        assert!(models.is_empty());
    }

    async fn temp_pool() -> Pool<Sqlite> {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        create_tables(&pool).await.unwrap();
        pool
    }

    async fn insert_entry(pool: &Pool<Sqlite>, key: &str, provider: &str, updated: &str) {
        sqlx::query(
            "INSERT INTO provider_inventory_entries (inventory_key, provider_id, provider_family, last_updated_at) VALUES (?, ?, ?, ?)",
        )
        .bind(key)
        .bind(provider)
        .bind(provider)
        .bind(updated)
        .execute(pool)
        .await
        .unwrap();
    }

    async fn insert_model(pool: &Pool<Sqlite>, key: &str, ordinal: i64, id: &str) {
        sqlx::query(
            "INSERT INTO provider_inventory_models (inventory_key, ordinal, model_id, name, recommended) VALUES (?, ?, ?, ?, 0)",
        )
        .bind(key)
        .bind(ordinal)
        .bind(id)
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn discovered_read_tolerates_empty_store() {
        let pool = temp_pool().await;
        assert!(all_discovered_snapshots_in(&pool).await.is_empty());
        assert!(discovered_snapshot_in(&pool, "nobody").await.is_none());
    }

    #[tokio::test]
    async fn forgetting_models_takes_every_list_of_that_provider_only() {
        let pool = temp_pool().await;
        for (key, provider) in [("a1", "alpha"), ("a2", "alpha"), ("b1", "beta")] {
            insert_entry(&pool, key, provider, "2026-01-01T00:00:00+00:00").await;
            insert_model(&pool, key, 0, "some-model").await;
        }

        forget_models_in(&pool, "alpha").await.unwrap();

        let left = all_discovered_snapshots_in(&pool).await;
        assert_eq!(left.keys().collect::<Vec<_>>(), ["beta"]);
        let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM provider_inventory_models")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(rows, 1);
    }

    #[tokio::test]
    async fn discovered_read_tolerates_missing_tables() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        assert!(all_discovered_snapshots_in(&pool).await.is_empty());
    }

    #[tokio::test]
    async fn discovered_read_takes_newest_entry_per_provider() {
        let pool = temp_pool().await;
        insert_entry(&pool, "old", "alpha", "2026-01-01T00:00:00+00:00").await;
        insert_model(&pool, "old", 0, "stale-model").await;
        insert_entry(&pool, "new", "alpha", "2026-02-01T00:00:00+00:00").await;
        insert_model(&pool, "new", 0, "fresh-a").await;
        insert_model(&pool, "new", 1, "fresh-b").await;
        insert_entry(&pool, "beta-key", "beta", "2026-01-15T00:00:00+00:00").await;
        insert_model(&pool, "beta-key", 0, "beta-one").await;

        let all = all_discovered_snapshots_in(&pool).await;
        assert_eq!(all.len(), 2);
        let alpha = &all["alpha"];
        let ids: Vec<&str> = alpha.models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, vec!["fresh-a", "fresh-b"]);
        assert_eq!(
            alpha.last_updated_at,
            DateTime::parse_from_rfc3339("2026-02-01T00:00:00+00:00")
                .unwrap()
                .with_timezone(&Utc)
        );
        assert!(alpha.models.iter().all(|m| m.first_seen.is_some()));
        // An invented id has no price.
        assert!(alpha.models.iter().all(|m| !m.priced));
    }

    /// A temporary config of its own: nothing global is read or written.
    fn q4_config() -> (tempfile::TempDir, Config) {
        let dir = tempfile::tempdir().unwrap();
        let config = Config::new_with_file_secrets(
            dir.path().join("config.yaml"),
            dir.path().join("secrets.yaml"),
        )
        .unwrap();
        (dir, config)
    }

    #[test]
    fn a_defaulted_required_key_alone_is_configuration_only_by_default() {
        let (_dir, config) = q4_config();
        let keys = [ConfigKey::new(
            "PERMAGENT_Q4_TEST_HOST",
            true,
            false,
            Some("http://127.0.0.1:1"),
            true,
        )];
        assert!(
            default_inventory_configured(&keys, &config),
            "Settings keeps offering it: the default satisfies the required key"
        );
        assert!(default_configured_only_by_defaults(&keys, &config));

        config
            .set_param("PERMAGENT_Q4_TEST_HOST", "http://127.0.0.1:2")
            .unwrap();
        assert!(
            !default_configured_only_by_defaults(&keys, &config),
            "an explicitly set endpoint is configuration evidence"
        );
    }

    #[test]
    fn a_required_key_without_a_default_is_never_configuration_only_by_default() {
        let (_dir, config) = q4_config();
        let keys = [ConfigKey::new(
            "PERMAGENT_Q4_TEST_KEY",
            true,
            true,
            None,
            true,
        )];
        assert!(!default_inventory_configured(&keys, &config));
        assert!(!default_configured_only_by_defaults(&keys, &config));
    }

    #[test]
    fn discovered_freshness_window() {
        let now = Utc::now();
        assert!(discovered_is_fresh(now - Duration::hours(23), now));
        assert!(!discovered_is_fresh(now - Duration::hours(25), now));
    }
}
