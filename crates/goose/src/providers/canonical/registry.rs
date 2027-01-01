//! The canonical model table, and which copy of it prices a call.
//!
//! Two copies can exist. The BUNDLED one is compiled in from
//! `data/canonical_models.json`, a models.dev scrape that is only as fresh as
//! the last time someone ran `build_canonical_models`. The CACHED one is what
//! the daemon's weekly refresh writes to
//! `~/.permagent/pricing/`. [`current`] supplies refreshed pricing and
//! model-card metadata when the cache validates and is not older than the
//! bundled data; otherwise it supplies the bundled snapshot. A bad cache costs
//! freshness, never correctness and never a panic.

use super::{convert::MODELS_DEV_API_URL, CanonicalModel};
use crate::config::paths::Paths;
use anyhow::{Context, Result};
use chrono::{DateTime, NaiveDate, Utc};
use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

/// Cached bundled canonical model registry
static BUNDLED_REGISTRY: Lazy<Result<CanonicalModelRegistry>> = Lazy::new(|| {
    const CANONICAL_MODELS_JSON: &str = include_str!("data/canonical_models.json");

    let models: Vec<CanonicalModel> = serde_json::from_str(CANONICAL_MODELS_JSON)
        .context("Failed to parse bundled canonical models JSON")?;

    let mut registry = CanonicalModelRegistry::new();
    for model in models {
        // Extract provider and model from id (format: "provider/model")
        if let Some((provider, model_name)) = model.id.split_once('/') {
            let provider = provider.to_string();
            let model_name = model_name.to_string();
            registry.register(&provider, &model_name, model);
        }
    }

    Ok(registry)
});

#[derive(Debug, Clone)]
pub struct CanonicalModelRegistry {
    // Key: (provider, model) tuple
    models: HashMap<(String, String), CanonicalModel>,
}

impl CanonicalModelRegistry {
    pub fn new() -> Self {
        Self {
            models: HashMap::new(),
        }
    }

    pub fn bundled() -> Result<&'static Self> {
        BUNDLED_REGISTRY
            .as_ref()
            .map_err(|e| anyhow::anyhow!("{}", e))
    }

    pub fn from_file(path: impl AsRef<Path>) -> Result<Self> {
        let content = std::fs::read_to_string(path.as_ref())
            .context("Failed to read canonical models file")?;

        let models: Vec<CanonicalModel> =
            serde_json::from_str(&content).context("Failed to parse canonical models JSON")?;

        let mut registry = Self::new();
        for model in models {
            if let Some((provider, model_name)) = model.id.split_once('/') {
                let provider = provider.to_string();
                let model_name = model_name.to_string();
                registry.register(&provider, &model_name, model);
            }
        }

        Ok(registry)
    }

    pub fn to_file(&self, path: impl AsRef<Path>) -> Result<()> {
        let mut models: Vec<&CanonicalModel> = self.models.values().collect();
        models.sort_by(|a, b| a.id.cmp(&b.id));

        let json = serde_json::to_string_pretty(&models)
            .context("Failed to serialize canonical models")?;

        std::fs::write(path.as_ref(), json).context("Failed to write canonical models file")?;

        Ok(())
    }

    pub fn register(&mut self, provider: &str, model: &str, canonical_model: CanonicalModel) {
        self.models
            .insert((provider.to_string(), model.to_string()), canonical_model);
    }

    pub fn get(&self, provider: &str, model: &str) -> Option<&CanonicalModel> {
        self.models.get(&(provider.to_string(), model.to_string()))
    }

    pub fn get_all_models_for_provider(&self, provider: &str) -> Vec<CanonicalModel> {
        self.models
            .iter()
            .filter(|((p, _), _)| p == provider)
            .map(|(_, model)| model.clone())
            .collect()
    }

    pub fn all_models(&self) -> Vec<&CanonicalModel> {
        self.models.values().collect()
    }

    pub fn count(&self) -> usize {
        self.models.len()
    }
}

impl Default for CanonicalModelRegistry {
    fn default() -> Self {
        Self::new()
    }
}

// ── Runtime refresh: cached copy, validation, staleness ─────────────────────

/// File names inside [`pricing_cache_dir`].
pub const CACHE_MODELS_FILE: &str = "canonical_models.json";
pub const CACHE_FETCHED_AT_FILE: &str = "fetched_at";
/// One-file cache envelope. Keeping model rows and their provenance in the
/// same atomically replaced file prevents a crash from pairing new cards with
/// an old fetched timestamp or source hash.
pub const CACHE_SNAPSHOT_FILE: &str = "canonical_snapshot.json";

/// Provenance and observed deltas for the current aggregated model catalog.
/// These are source claims from models.dev, not provider-certified capabilities
/// and never app authorization, role graduation, or a price guarantee.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogSnapshotManifest {
    pub schema_version: u32,
    pub source_id: String,
    pub source_url: String,
    pub claim_scope: String,
    pub fetched_at: String,
    pub source_sha256: String,
    pub source_hash_basis: String,
    pub source_model_count: usize,
    pub converted_model_count: usize,
    pub skipped_model_count: usize,
    pub stored_model_count: usize,
    pub baseline_model_count: usize,
    pub provider_model_counts: BTreeMap<String, usize>,
    /// Counts of raw source records that supplied a value for each field.
    /// A missing count means unknown/omitted, never false or free.
    pub source_field_coverage: BTreeMap<String, usize>,
    /// Raw upstream identifier to the normalized row key, including aliases
    /// that canonical naming rules may collapse to one row.
    pub raw_source_model_ids_to_canonical_ids: BTreeMap<String, String>,
    pub canonical_id_collisions: BTreeMap<String, Vec<String>>,
    /// Per-raw-card source omissions, preserving unknowns that the legacy
    /// runtime row type may currently deserialize into defaults.
    pub source_unknown_fields_by_raw_model: BTreeMap<String, Vec<String>>,
    pub added_model_ids: Vec<String>,
    pub removed_model_ids: Vec<String>,
    pub changed_fields_by_model: BTreeMap<String, Vec<CatalogFieldChange>>,
    pub alias_handling: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogFieldChange {
    pub field: String,
    pub old_value: Option<serde_json::Value>,
    pub new_value: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedCatalogSnapshot {
    manifest: CatalogSnapshotManifest,
    models: Vec<CanonicalModel>,
}

static SNAPSHOT_WRITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
static SNAPSHOT_TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

fn write_atomic_same_dir(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .context("atomic output has no parent directory")?;
    std::fs::create_dir_all(parent).context("cannot create atomic output directory")?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .context("atomic output has no valid file name")?;

    for _ in 0..32 {
        let sequence = SNAPSHOT_TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let temporary = parent.join(format!(".{name}.{}.{}.tmp", std::process::id(), sequence));
        let file = match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
        {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error).context("cannot create unique staged snapshot file"),
        };
        let write_result = (|| -> Result<()> {
            let mut file = file;
            file.write_all(bytes)
                .context("cannot write staged snapshot file")?;
            file.sync_all()
                .context("cannot sync staged snapshot file")?;
            Ok(())
        })();
        if let Err(error) = write_result {
            let _ = std::fs::remove_file(&temporary);
            return Err(error);
        }
        if let Err(error) = std::fs::rename(&temporary, path) {
            let _ = std::fs::remove_file(&temporary);
            return Err(error).context("cannot atomically replace snapshot file");
        }
        return Ok(());
    }
    anyhow::bail!("could not allocate a unique staged snapshot file")
}

/// A scrape smaller than this is a broken response, not a price list. This is
/// only a floor; coverage is also compared against the last-known-good table.
pub const MIN_ROWS: usize = 1000;

/// Providers whose rows price what this install actually bills, as
/// `(provider id Permagent configures, upstream spellings that count)`. A
/// snapshot with no priced row under any accepted spelling is rejected: the
/// failure it guards is a half-empty scrape replacing a good table and sending
/// those calls to the worst-case rate. The spellings matter because upstream
/// renames providers (Kimi is `moonshotai/` now, not `moonshot/`; a validator
/// that insisted on the old name rejected every live snapshot). These are data
/// sources to sanity-check, not a preference for any of them.
pub const REQUIRED_PROVIDERS: &[(&str, &[&str])] = &[
    ("anthropic", &["anthropic"]),
    ("openai", &["openai"]),
    ("google", &["google"]),
    ("deepseek", &["deepseek"]),
    ("zai", &["zai", "zhipuai"]),
    ("minimax", &["minimax"]),
    ("moonshot", &["moonshot", "moonshotai"]),
    ("x-ai", &["x-ai", "xai"]),
];

/// Pricing older than this is reported as stale (log WARN, and the
/// `age_days` surfaced beside it).
pub const STALE_AFTER_DAYS: i64 = 30;

/// Where the daemon's refresh keeps its copy.
pub fn pricing_cache_dir() -> PathBuf {
    Paths::in_data_dir("pricing")
}

/// Which copy of the table a lookup is reading.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PricingSource {
    Bundled,
    Cached,
}

impl PricingSource {
    pub fn as_str(self) -> &'static str {
        match self {
            PricingSource::Bundled => "bundled",
            PricingSource::Cached => "cached",
        }
    }
}

/// How current the price table in use is.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct PricingStatus {
    pub source: PricingSource,
    /// RFC 3339 time the cached copy was fetched; `None` for the bundled one.
    pub fetched_at: Option<String>,
    /// Newest `last_updated` among the table's rows (`YYYY-MM-DD`). Upstream's
    /// own freshness signal, independent of when WE fetched.
    pub newest_last_updated: Option<String>,
}

impl PricingStatus {
    /// The date the data is as old as: when we fetched it (cached), else the
    /// newest upstream row date (bundled — the closest thing it records to a
    /// snapshot date). A cache fetched today is fresh even if upstream's newest
    /// row is weeks old; fetched time is the better age for it.
    fn basis_date(&self) -> Option<NaiveDate> {
        match self.source {
            PricingSource::Cached => self
                .fetched_at
                .as_deref()
                .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
                .map(|t| t.with_timezone(&Utc).date_naive()),
            PricingSource::Bundled => parse_day(self.newest_last_updated.as_deref()?),
        }
    }

    /// Age of the data in days as of `today`; `None` if no date is recorded.
    pub fn age_days_on(&self, today: NaiveDate) -> Option<i64> {
        self.basis_date().map(|d| (today - d).num_days())
    }

    pub fn age_days(&self) -> Option<i64> {
        self.age_days_on(Utc::now().date_naive())
    }

    /// Stale as of `today`. Unknown age counts as stale: a table that cannot
    /// say how old it is has not earned the benefit of the doubt.
    pub fn is_stale_on(&self, today: NaiveDate) -> bool {
        self.age_days_on(today)
            .is_none_or(|age| age > STALE_AFTER_DAYS)
    }
}

fn parse_day(s: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(s.get(..10)?, "%Y-%m-%d").ok()
}

/// Newest `last_updated` among a registry's rows. ISO dates, so the string
/// maximum is the date maximum.
fn newest_last_updated(registry: &CanonicalModelRegistry) -> Option<String> {
    registry
        .all_models()
        .into_iter()
        .filter_map(|m| m.last_updated.clone())
        .filter(|d| parse_day(d).is_some())
        .max()
}

/// Accept a snapshot only if it is plausibly a whole price list. The refresh
/// and the cache loader both gate on this, so a file that could not have been
/// written by a successful refresh is treated like a corrupt one.
pub fn validate_models<'a>(
    models: impl IntoIterator<Item = &'a CanonicalModel>,
) -> std::result::Result<(), String> {
    let mut rows = 0;
    let mut priced_providers = std::collections::HashSet::new();
    let mut ids = BTreeSet::new();
    for m in models {
        let Some((provider, model)) = m.id.split_once('/') else {
            return Err(format!(
                "model id has no provider/model separator: {}",
                m.id
            ));
        };
        if provider.is_empty() || model.is_empty() {
            return Err(format!("model id is incomplete: {}", m.id));
        }
        if !ids.insert(m.id.as_str()) {
            return Err(format!("duplicate model id: {}", m.id));
        }
        for (field, value) in [
            ("cost.input", m.cost.input),
            ("cost.output", m.cost.output),
            ("cost.cache_read", m.cost.cache_read),
            ("cost.cache_write", m.cost.cache_write),
        ] {
            if value.is_some_and(|v| !v.is_finite() || v < 0.0) {
                return Err(format!("model {} has invalid {field}", m.id));
            }
        }
        rows += 1;
        if m.cost.input.is_some() {
            priced_providers.insert(provider.to_string());
        }
    }
    if rows < MIN_ROWS {
        return Err(format!("only {rows} rows (need at least {MIN_ROWS})"));
    }
    for (provider, spellings) in REQUIRED_PROVIDERS {
        if !spellings.iter().any(|s| priced_providers.contains(*s)) {
            return Err(format!(
                "no priced rows for required provider '{provider}' (looked for {spellings:?})"
            ));
        }
    }
    Ok(())
}

fn registry_from_models(models: Vec<CanonicalModel>) -> CanonicalModelRegistry {
    let mut registry = CanonicalModelRegistry::new();
    for model in models {
        if let Some((provider, model_name)) = model.id.split_once('/') {
            let (provider, model_name) = (provider.to_string(), model_name.to_string());
            registry.register(&provider, &model_name, model);
        }
    }
    registry
}

/// A registry plus where it came from.
struct Loaded {
    registry: Arc<CanonicalModelRegistry>,
    status: PricingStatus,
    catalog_manifest: Option<CatalogSnapshotManifest>,
}

/// Read and validate the cached copy in `dir`. `Err` says why it is unusable.
fn read_snapshot_file(
    dir: &Path,
) -> std::result::Result<(Vec<CanonicalModel>, String, CatalogSnapshotManifest), String> {
    let path = dir.join(CACHE_SNAPSHOT_FILE);
    let text = std::fs::read_to_string(&path)
        .map_err(|e| format!("cannot read {CACHE_SNAPSHOT_FILE}: {e}"))?;
    let snapshot: CachedCatalogSnapshot = serde_json::from_str(&text)
        .map_err(|e| format!("cannot parse {CACHE_SNAPSHOT_FILE}: {e}"))?;
    validate_cached_snapshot(&snapshot)?;
    let fetched_at = snapshot.manifest.fetched_at.clone();
    Ok((snapshot.models, fetched_at, snapshot.manifest))
}

fn validate_cached_snapshot(snapshot: &CachedCatalogSnapshot) -> std::result::Result<(), String> {
    let manifest = &snapshot.manifest;
    if manifest.schema_version != 1 {
        return Err(format!(
            "unsupported catalog snapshot schema {}",
            manifest.schema_version
        ));
    }
    if manifest.source_id != "models.dev" || manifest.source_url != MODELS_DEV_API_URL {
        return Err("catalog snapshot source identity is not recognized".to_string());
    }
    if manifest.claim_scope != "aggregated_metadata_unverified" {
        return Err("catalog snapshot claim scope is not recognized".to_string());
    }
    if manifest.source_sha256.len() != 64
        || !manifest
            .source_sha256
            .bytes()
            .all(|b| b.is_ascii_hexdigit())
    {
        return Err("catalog snapshot source hash is invalid".to_string());
    }
    if !["received_http_bytes", "normalized_json_bytes"]
        .contains(&manifest.source_hash_basis.as_str())
    {
        return Err("catalog snapshot source hash basis is invalid".to_string());
    }
    DateTime::parse_from_rfc3339(&manifest.fetched_at)
        .map_err(|e| format!("catalog snapshot timestamp is invalid: {e}"))?;
    if manifest.stored_model_count != snapshot.models.len() {
        return Err("catalog snapshot row count does not match its manifest".to_string());
    }
    if manifest.source_model_count
        != manifest
            .converted_model_count
            .saturating_add(manifest.skipped_model_count)
    {
        return Err("catalog snapshot source/converted counts are inconsistent".to_string());
    }
    if manifest.stored_model_count > manifest.converted_model_count
        || manifest.raw_source_model_ids_to_canonical_ids.len() != manifest.converted_model_count
        || manifest.source_unknown_fields_by_raw_model.len()
            != manifest.raw_source_model_ids_to_canonical_ids.len()
        || manifest
            .provider_model_counts
            .values()
            .copied()
            .sum::<usize>()
            != manifest.source_model_count
        || manifest
            .source_field_coverage
            .values()
            .any(|count| *count > manifest.source_model_count)
    {
        return Err("catalog snapshot coverage counts are inconsistent".to_string());
    }
    if manifest
        .changed_fields_by_model
        .keys()
        .any(|id| !snapshot.models.iter().any(|model| model.id == *id))
    {
        return Err("catalog snapshot diff references a missing model row".to_string());
    }
    let model_ids: BTreeSet<&str> = snapshot
        .models
        .iter()
        .map(|model| model.id.as_str())
        .collect();
    if manifest
        .raw_source_model_ids_to_canonical_ids
        .values()
        .any(|id| !model_ids.contains(id.as_str()))
    {
        return Err("catalog snapshot source-id map references a missing model row".to_string());
    }
    if manifest
        .source_unknown_fields_by_raw_model
        .keys()
        .any(|raw_id| {
            !manifest
                .raw_source_model_ids_to_canonical_ids
                .contains_key(raw_id)
        })
    {
        return Err(
            "catalog snapshot unknown-field map references an unmapped source id".to_string(),
        );
    }
    let mut source_ids_by_canonical = BTreeMap::<String, Vec<String>>::new();
    for (raw_id, canonical_id) in &manifest.raw_source_model_ids_to_canonical_ids {
        source_ids_by_canonical
            .entry(canonical_id.clone())
            .or_default()
            .push(raw_id.clone());
    }
    let expected_collisions: BTreeMap<String, Vec<String>> = source_ids_by_canonical
        .into_iter()
        .filter(|(_, raw_ids)| raw_ids.len() > 1)
        .collect();
    if manifest.canonical_id_collisions != expected_collisions {
        return Err("catalog snapshot source-id collision map is inconsistent".to_string());
    }
    validate_models(&snapshot.models)?;
    Ok(())
}

fn read_legacy_cache(dir: &Path) -> std::result::Result<(Vec<CanonicalModel>, String), String> {
    // Read legacy caches produced before the provenance envelope was
    // introduced. A successful refresh upgrades them on the next pass.
    let text = std::fs::read_to_string(dir.join(CACHE_MODELS_FILE))
        .map_err(|e| format!("cannot read {CACHE_MODELS_FILE}: {e}"))?;
    let models: Vec<CanonicalModel> = serde_json::from_str(&text)
        .map_err(|e| format!("cannot parse {CACHE_MODELS_FILE}: {e}"))?;
    let fetched_at = std::fs::read_to_string(dir.join(CACHE_FETCHED_AT_FILE))
        .map_err(|e| format!("cannot read {CACHE_FETCHED_AT_FILE}: {e}"))?
        .trim()
        .to_string();
    DateTime::parse_from_rfc3339(&fetched_at)
        .map_err(|e| format!("{CACHE_FETCHED_AT_FILE} is not a timestamp: {e}"))?;
    validate_models(&models)?;
    Ok((models, fetched_at))
}

fn read_cache(
    dir: &Path,
) -> std::result::Result<
    (
        CanonicalModelRegistry,
        String,
        Option<CatalogSnapshotManifest>,
    ),
    String,
> {
    let snapshot_path = dir.join(CACHE_SNAPSHOT_FILE);
    let (models, fetched_at, manifest) = if snapshot_path.exists() {
        match read_snapshot_file(dir) {
            Ok((models, fetched_at, manifest)) => (models, fetched_at, Some(manifest)),
            Err(snapshot_error) => {
                let (models, fetched_at) = read_legacy_cache(dir).map_err(|legacy_error| {
                    format!(
                        "snapshot invalid ({snapshot_error}); legacy cache invalid ({legacy_error})"
                    )
                })?;
                (models, fetched_at, None)
            }
        }
    } else {
        let (models, fetched_at) = read_legacy_cache(dir)?;
        (models, fetched_at, None)
    };
    Ok((registry_from_models(models), fetched_at, manifest))
}

/// Choose between the bundled table and the cache in `dir`.
///
/// The cache wins only when it validates AND its newest row is not older than
/// the bundled table's: after an app update ships a regenerated bundle, a
/// months-old cache must not shadow it. A tie goes to the cache, which was
/// fetched later and so carries any price edit that did not bump `last_updated`.
fn load_from(dir: &Path, bundled: &CanonicalModelRegistry) -> Loaded {
    let bundled_newest = newest_last_updated(bundled);
    let as_bundled = || Loaded {
        registry: Arc::new(bundled.clone()),
        catalog_manifest: None,
        status: PricingStatus {
            source: PricingSource::Bundled,
            fetched_at: None,
            newest_last_updated: bundled_newest.clone(),
        },
    };

    if !dir.join(CACHE_SNAPSHOT_FILE).exists() && !dir.join(CACHE_MODELS_FILE).exists() {
        return as_bundled();
    }
    match read_cache(dir) {
        Ok((cached, fetched_at, catalog_manifest)) => {
            let cached_newest = newest_last_updated(&cached);
            if cached_newest >= bundled_newest {
                Loaded {
                    registry: Arc::new(cached),
                    catalog_manifest,
                    status: PricingStatus {
                        source: PricingSource::Cached,
                        fetched_at: Some(fetched_at),
                        newest_last_updated: cached_newest,
                    },
                }
            } else {
                tracing::info!(
                    "cached pricing (newest row {cached_newest:?}) is older than the bundled \
                     table ({bundled_newest:?}); using the bundled one"
                );
                as_bundled()
            }
        }
        Err(why) => {
            tracing::warn!("ignoring cached pricing in {}: {why}", dir.display());
            as_bundled()
        }
    }
}

static CURRENT: Lazy<RwLock<Option<Arc<Loaded>>>> = Lazy::new(|| {
    RwLock::new(
        CanonicalModelRegistry::bundled()
            .ok()
            .map(|b| Arc::new(load_from(&pricing_cache_dir(), b))),
    )
});

fn current_loaded() -> Option<Arc<Loaded>> {
    CURRENT.read().ok().and_then(|g| g.clone())
}

/// The registry every COST lookup reads: the refreshed copy when usable, else
/// the bundled one. Errors only if the bundled table itself cannot be parsed.
pub fn current() -> Result<Arc<CanonicalModelRegistry>> {
    current_loaded()
        .map(|loaded| loaded.registry.clone())
        .ok_or_else(|| anyhow::anyhow!("canonical registry unavailable"))
}

/// Which copy [`current`] is serving, and how old it is.
pub fn pricing_status() -> Option<PricingStatus> {
    current_loaded().map(|l| l.status.clone())
}

/// Re-read the cache directory and swap the registry [`current`] serves. Called
/// after a refresh writes a new snapshot, so a long-lived daemon prices with it
/// without a restart.
pub fn reload_current() {
    let Ok(bundled) = CanonicalModelRegistry::bundled() else {
        return;
    };
    let loaded = Arc::new(load_from(&pricing_cache_dir(), bundled));
    if let Ok(mut guard) = CURRENT.write() {
        *guard = Some(loaded);
        // The decision inventory embeds canonical prices and model metadata.
        // A refresh must invalidate any snapshot captured from the prior
        // registry before a reader can observe the replacement under the old
        // generation. This is an atomic increment and takes no other locks.
        crate::cost_router::inventory::mark_stale();
    }
}

#[allow(clippy::type_complexity)]
fn source_coverage(
    json: &serde_json::Value,
) -> Result<(usize, BTreeMap<String, usize>, BTreeMap<String, usize>)> {
    let providers = json
        .as_object()
        .context("models.dev document must be an object keyed by provider")?;
    let mut total = 0;
    let mut provider_counts = BTreeMap::new();
    let mut field_counts = BTreeMap::new();
    const FIELDS: &[&str] = &[
        "name",
        "family",
        "attachment",
        "reasoning",
        "tool_call",
        "temperature",
        "knowledge",
        "release_date",
        "last_updated",
        "open_weights",
        "modalities",
        "modalities.input",
        "modalities.output",
        "cost",
        "cost.input",
        "cost.output",
        "cost.cache_read",
        "cost.cache_write",
        "limit",
        "limit.context",
        "limit.output",
    ];
    for (provider_id, value) in providers {
        let Some(models) = value.get("models").and_then(serde_json::Value::as_object) else {
            continue;
        };
        let normalized_provider = super::normalize_provider_name(provider_id).to_string();
        *provider_counts.entry(normalized_provider).or_insert(0) += models.len();
        total += models.len();
        for model in models.values() {
            for field in FIELDS {
                let value = field
                    .split('.')
                    .try_fold(model, |parent, key| parent.get(key));
                if value.is_some_and(|v| !v.is_null()) {
                    *field_counts.entry((*field).to_string()).or_insert(0) += 1;
                }
            }
        }
    }
    if total == 0 {
        anyhow::bail!("models.dev document contains no provider model rows");
    }
    Ok((total, provider_counts, field_counts))
}

fn validate_source_document(json: &serde_json::Value) -> Result<()> {
    let providers = json
        .as_object()
        .context("models.dev document must be an object keyed by provider")?;
    const STRING_FIELDS: &[&str] = &[
        "name",
        "family",
        "knowledge",
        "release_date",
        "last_updated",
    ];
    const BOOL_FIELDS: &[&str] = &[
        "attachment",
        "reasoning",
        "tool_call",
        "temperature",
        "open_weights",
    ];
    const PRICE_FIELDS: &[&str] = &["input", "output", "cache_read", "cache_write"];

    for (provider, provider_data) in providers {
        let Some(models) = provider_data
            .get("models")
            .and_then(serde_json::Value::as_object)
        else {
            continue;
        };
        for (model_id, model) in models {
            let Some(fields) = model.as_object() else {
                continue; // Counted as skipped by the shared converter.
            };
            for field in STRING_FIELDS {
                if fields
                    .get(*field)
                    .is_some_and(|v| !v.is_null() && !v.is_string())
                {
                    anyhow::bail!("invalid {provider}/{model_id}.{field}: expected string");
                }
            }
            for field in BOOL_FIELDS {
                if fields
                    .get(*field)
                    .is_some_and(|v| !v.is_null() && !v.is_boolean())
                {
                    anyhow::bail!("invalid {provider}/{model_id}.{field}: expected boolean");
                }
            }
            if let Some(value) = fields.get("modalities").filter(|v| !v.is_null()) {
                let modalities = value.as_object().with_context(|| {
                    format!("invalid {provider}/{model_id}.modalities: expected object")
                })?;
                for direction in ["input", "output"] {
                    let Some(values) = modalities.get(direction).filter(|v| !v.is_null()) else {
                        continue;
                    };
                    for value in values.as_array().with_context(|| {
                        format!(
                            "invalid {provider}/{model_id}.modalities.{direction}: expected array"
                        )
                    })? {
                        let _modality = value.as_str().with_context(|| {
                            format!("invalid {provider}/{model_id}.modalities.{direction}: expected strings")
                        })?;
                    }
                }
            }
            if let Some(value) = fields.get("cost").filter(|v| !v.is_null()) {
                let cost = value.as_object().with_context(|| {
                    format!("invalid {provider}/{model_id}.cost: expected object")
                })?;
                for field in PRICE_FIELDS {
                    if let Some(value) = cost.get(*field).filter(|v| !v.is_null()) {
                        let amount = value.as_f64().with_context(|| {
                            format!("invalid {provider}/{model_id}.cost.{field}: expected number")
                        })?;
                        if !amount.is_finite() || amount < 0.0 {
                            anyhow::bail!(
                                "invalid {provider}/{model_id}.cost.{field}: expected finite nonnegative value"
                            );
                        }
                    }
                }
            }
            if let Some(value) = fields.get("limit").filter(|v| !v.is_null()) {
                let limit = value.as_object().with_context(|| {
                    format!("invalid {provider}/{model_id}.limit: expected object")
                })?;
                for field in ["context", "output"] {
                    if let Some(value) = limit.get(field).filter(|v| !v.is_null()) {
                        let _count = value.as_u64().with_context(|| {
                            format!("invalid {provider}/{model_id}.limit.{field}: expected nonnegative integer")
                        })?;
                    }
                }
            }
        }
    }
    Ok(())
}

fn flatten_fields(
    value: &serde_json::Value,
    prefix: &str,
    output: &mut BTreeMap<String, serde_json::Value>,
) {
    if let Some(object) = value.as_object().filter(|object| !object.is_empty()) {
        for (key, value) in object {
            let field = if prefix.is_empty() {
                key.clone()
            } else {
                format!("{prefix}.{key}")
            };
            flatten_fields(value, &field, output);
        }
    } else if !prefix.is_empty() {
        output.insert(prefix.to_string(), value.clone());
    }
}

fn changed_fields(old: &CanonicalModel, new: &CanonicalModel) -> Vec<CatalogFieldChange> {
    let old_value = serde_json::to_value(old).unwrap_or_default();
    let new_value = serde_json::to_value(new).unwrap_or_default();
    let mut old = BTreeMap::new();
    let mut new = BTreeMap::new();
    flatten_fields(&old_value, "", &mut old);
    flatten_fields(&new_value, "", &mut new);
    let keys: BTreeSet<String> = old.keys().chain(new.keys()).cloned().collect();
    keys.into_iter()
        .filter(|key| old.get(key) != new.get(key))
        .map(|field| CatalogFieldChange {
            old_value: old.get(&field).cloned(),
            new_value: new.get(&field).cloned(),
            field,
        })
        .collect()
}

#[allow(clippy::type_complexity)]
fn source_model_provenance(
    json: &serde_json::Value,
    models: &[CanonicalModel],
) -> (
    BTreeMap<String, String>,
    BTreeMap<String, Vec<String>>,
    BTreeMap<String, Vec<String>>,
) {
    const FIELDS: &[&str] = &[
        "family",
        "attachment",
        "reasoning",
        "tool_call",
        "temperature",
        "knowledge",
        "release_date",
        "last_updated",
        "modalities.input",
        "modalities.output",
        "open_weights",
        "cost.input",
        "cost.output",
        "cost.cache_read",
        "cost.cache_write",
        "limit.context",
        "limit.output",
    ];
    const MODALITIES: &[&str] = &["text", "image", "audio", "video", "pdf"];
    let known_ids: BTreeSet<&str> = models.iter().map(|model| model.id.as_str()).collect();
    let mut source_to_canonical = BTreeMap::new();
    let mut canonical_to_source = BTreeMap::<String, Vec<String>>::new();
    let mut unknown = BTreeMap::new();
    let Some(providers) = json.as_object() else {
        return (source_to_canonical, canonical_to_source, unknown);
    };
    for (provider_id, provider_data) in providers {
        let Some(source_models) = provider_data
            .get("models")
            .and_then(serde_json::Value::as_object)
        else {
            continue;
        };
        let provider = super::normalize_provider_name(provider_id);
        for (source_model_id, row) in source_models {
            // This is the converter's sole row-skip condition. Skipped rows
            // still count toward source coverage, but must not appear in the
            // converted-row identity map even if they collide canonically.
            if row
                .get("name")
                .and_then(serde_json::Value::as_str)
                .is_none()
            {
                continue;
            }
            let id = super::canonical_name(provider, source_model_id);
            if !known_ids.contains(id.as_str()) {
                continue;
            }
            let raw_id = format!("{provider_id}/{source_model_id}");
            let missing: Vec<String> = FIELDS
                .iter()
                .filter(|field| {
                    let value = field
                        .split('.')
                        .try_fold(row, |parent, key| parent.get(key));
                    let omitted = !value.is_some_and(|value| !value.is_null());
                    let zero_limit = matches!(**field, "limit.context" | "limit.output")
                        && value.and_then(serde_json::Value::as_u64) == Some(0);
                    let unknown_modality = ["modalities.input", "modalities.output"]
                        .contains(field)
                        && value
                            .and_then(serde_json::Value::as_array)
                            .is_some_and(|values| {
                                values
                                    .iter()
                                    .any(|v| v.as_str().is_some_and(|m| !MODALITIES.contains(&m)))
                            });
                    omitted || zero_limit || unknown_modality
                })
                .map(|field| (*field).to_string())
                .collect();
            source_to_canonical.insert(raw_id.clone(), id.clone());
            canonical_to_source
                .entry(id)
                .or_default()
                .push(raw_id.clone());
            unknown.insert(raw_id, missing);
        }
    }
    let collisions = canonical_to_source
        .into_iter()
        .filter_map(|(canonical_id, mut source_ids)| {
            source_ids.sort();
            (source_ids.len() > 1).then_some((canonical_id, source_ids))
        })
        .collect();
    (source_to_canonical, collisions, unknown)
}

#[allow(clippy::too_many_arguments)]
fn build_manifest(
    json: &serde_json::Value,
    models: &[CanonicalModel],
    previous: &[CanonicalModel],
    converted: usize,
    skipped: usize,
    now: DateTime<Utc>,
    source_sha256: String,
    source_hash_basis: String,
) -> Result<CatalogSnapshotManifest> {
    let (source_model_count, provider_model_counts, source_field_coverage) = source_coverage(json)?;
    let (
        raw_source_model_ids_to_canonical_ids,
        canonical_id_collisions,
        source_unknown_fields_by_raw_model,
    ) = source_model_provenance(json, models);
    if skipped > source_model_count / 20 {
        anyhow::bail!(
            "rejected models.dev snapshot: {} of {} source rows lacked usable model metadata (over 5% coverage loss)",
            skipped,
            source_model_count
        );
    }
    let old_by_id: BTreeMap<&str, &CanonicalModel> = previous
        .iter()
        .map(|model| (model.id.as_str(), model))
        .collect();
    let new_by_id: BTreeMap<&str, &CanonicalModel> = models
        .iter()
        .map(|model| (model.id.as_str(), model))
        .collect();
    let added_model_ids = new_by_id
        .keys()
        .filter(|id| !old_by_id.contains_key(**id))
        .map(|id| (*id).to_string())
        .collect();
    let removed_model_ids = old_by_id
        .keys()
        .filter(|id| !new_by_id.contains_key(**id))
        .map(|id| (*id).to_string())
        .collect();
    let changed_fields_by_model = new_by_id
        .iter()
        .filter_map(|(id, model)| {
            let old = old_by_id.get(id)?;
            let fields = changed_fields(old, model);
            (!fields.is_empty()).then(|| ((*id).to_string(), fields))
        })
        .collect();
    Ok(CatalogSnapshotManifest {
        schema_version: 1,
        source_id: "models.dev".to_string(),
        source_url: MODELS_DEV_API_URL.to_string(),
        claim_scope: "aggregated_metadata_unverified".to_string(),
        fetched_at: now.to_rfc3339(),
        source_sha256,
        source_hash_basis,
        source_model_count,
        converted_model_count: converted,
        skipped_model_count: skipped,
        stored_model_count: models.len(),
        baseline_model_count: previous.len(),
        provider_model_counts,
        source_field_coverage,
        raw_source_model_ids_to_canonical_ids,
        canonical_id_collisions,
        source_unknown_fields_by_raw_model,
        added_model_ids,
        removed_model_ids,
        changed_fields_by_model,
        alias_handling: "canonical_name applies provider normalization and version-suffix rules; raw IDs and collisions are retained, with no semantic equivalence asserted".to_string(),
    })
}

fn prior_models(dir: &Path) -> Vec<CanonicalModel> {
    if dir.join(CACHE_SNAPSHOT_FILE).exists() {
        if let Ok((models, _, _)) = read_snapshot_file(dir) {
            return models;
        }
    }
    if let Ok((models, _)) = read_legacy_cache(dir) {
        return models;
    }
    if let Ok(registry) = CanonicalModelRegistry::bundled() {
        return registry.all_models().into_iter().cloned().collect();
    }
    Vec::new()
}

/// Convert a models.dev document, validate it, and install model rows and
/// provenance as one atomically replaced envelope in `dir`. The legacy rows
/// and timestamp files are also refreshed for older readers, but this version
/// treats the envelope as authoritative. Does NOT mutate the active registry.
fn write_snapshot_with_source_hash(
    dir: &Path,
    json: &serde_json::Value,
    now: DateTime<Utc>,
    source_sha256: String,
    source_hash_basis: String,
) -> Result<usize> {
    let _guard = SNAPSHOT_WRITE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    validate_source_document(json)?;
    let conversion = super::convert::registry_from_models_dev(json)?;
    let mut models: Vec<CanonicalModel> = conversion
        .registry
        .all_models()
        .into_iter()
        .cloned()
        .collect();
    models.sort_by(|a, b| a.id.cmp(&b.id));
    validate_models(&models)
        .map_err(|why| anyhow::anyhow!("rejected models.dev snapshot: {why}"))?;
    let previous = prior_models(dir);
    if !previous.is_empty() && models.len() < previous.len().saturating_div(2) {
        anyhow::bail!(
            "rejected models.dev snapshot: {} converted rows is less than half the last-known-good {} rows",
            models.len(),
            previous.len()
        );
    }
    let manifest = build_manifest(
        json,
        &models,
        &previous,
        conversion.converted,
        conversion.skipped,
        now,
        source_sha256,
        source_hash_basis,
    )?;

    std::fs::create_dir_all(dir).context("cannot create the pricing cache directory")?;
    let snapshot = CachedCatalogSnapshot {
        manifest,
        models: models.clone(),
    };
    validate_cached_snapshot(&snapshot)
        .map_err(|why| anyhow::anyhow!("rejected catalog snapshot envelope: {why}"))?;
    let bytes =
        serde_json::to_vec_pretty(&snapshot).context("cannot serialize catalog snapshot")?;
    write_atomic_same_dir(&dir.join(CACHE_SNAPSHOT_FILE), &bytes)
        .context("cannot commit catalog snapshot envelope")?;

    // Keep the pre-envelope layout readable to older binaries. The envelope
    // above remains the single atomic source of truth for this version; a
    // failed compatibility mirror must not discard its already-committed LKG.
    let legacy_result = (|| -> Result<()> {
        let legacy_json =
            serde_json::to_vec_pretty(&models).context("cannot serialize legacy rows")?;
        write_atomic_same_dir(&dir.join(CACHE_MODELS_FILE), &legacy_json)
            .context("cannot replace legacy model rows")?;
        write_atomic_same_dir(
            &dir.join(CACHE_FETCHED_AT_FILE),
            now.to_rfc3339().as_bytes(),
        )
        .context("cannot record legacy fetch time")?;
        Ok(())
    })();
    if let Err(error) = legacy_result {
        tracing::warn!("could not update legacy model cache mirror: {error:#}");
    }
    Ok(models.len())
}

#[cfg(test)]
fn write_snapshot(dir: &Path, json: &serde_json::Value, now: DateTime<Utc>) -> Result<usize> {
    let normalized =
        serde_json::to_vec(json).context("cannot hash normalized models.dev document")?;
    write_snapshot_with_source_hash(
        dir,
        json,
        now,
        hex::encode(Sha256::digest(normalized)),
        "normalized_json_bytes".to_string(),
    )
}

/// Install a fetched models.dev document as the cached price table and start
/// serving it. The caller owns the network fetch (and its sovereignty gate);
/// this owns everything after the bytes arrive.
pub fn install_snapshot(json: &serde_json::Value) -> Result<PricingStatus> {
    let normalized =
        serde_json::to_vec(json).context("cannot hash normalized models.dev document")?;
    install_snapshot_with_hash_basis(
        json,
        hex::encode(Sha256::digest(normalized)),
        "normalized_json_bytes".to_string(),
    )
}

/// Install the models.dev document with a digest of the exact received bytes.
/// The digest records source identity only; it does not make aggregated claims
/// provider-verified.
pub fn install_snapshot_with_source_hash(
    json: &serde_json::Value,
    source_sha256: String,
) -> Result<PricingStatus> {
    install_snapshot_with_hash_basis(json, source_sha256, "received_http_bytes".to_string())
}

fn install_snapshot_with_hash_basis(
    json: &serde_json::Value,
    source_sha256: String,
    source_hash_basis: String,
) -> Result<PricingStatus> {
    write_snapshot_with_source_hash(
        &pricing_cache_dir(),
        json,
        Utc::now(),
        source_sha256,
        source_hash_basis,
    )?;
    reload_current();
    pricing_status().context("canonical registry unavailable after refresh")
}

/// Read the manifest paired atomically with the active cached model rows.
pub fn catalog_snapshot_manifest() -> Option<CatalogSnapshotManifest> {
    current_loaded()?.catalog_manifest.clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    struct RestoreCurrentRegistry(Option<Arc<Loaded>>);

    impl Drop for RestoreCurrentRegistry {
        fn drop(&mut self) {
            if let Ok(mut guard) = CURRENT.write() {
                *guard = self.0.clone();
            }
        }
    }

    /// A models.dev-shaped document with `per_provider` priced models under each
    /// required provider, every row stamped `last_updated`.
    fn doc(per_provider: usize, last_updated: &str) -> Value {
        let mut providers = serde_json::Map::new();
        for (provider, _) in REQUIRED_PROVIDERS {
            let mut models = serde_json::Map::new();
            for i in 0..per_provider {
                models.insert(
                    format!("m{i}"),
                    json!({
                        "name": format!("M{i}"),
                        "last_updated": last_updated,
                        "cost": {"input": 1.0, "output": 2.0},
                    }),
                );
            }
            providers.insert(provider.to_string(), json!({ "models": models }));
        }
        Value::Object(providers)
    }

    /// 8 required providers x 126 = 1008 rows, just over [`MIN_ROWS`].
    const ENOUGH: usize = 126;

    fn registry_of(doc: &Value) -> CanonicalModelRegistry {
        super::super::convert::registry_from_models_dev(doc)
            .unwrap()
            .registry
    }

    fn rows_per_provider_over_bundled_half() -> usize {
        let bundled = CanonicalModelRegistry::bundled().unwrap().count();
        ((bundled / 2 + 1).div_ceil(REQUIRED_PROVIDERS.len())).max(ENOUGH)
    }

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-10-02T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn no_cache_means_the_bundled_table() {
        let dir = tempfile::tempdir().unwrap();
        let bundled = registry_of(&doc(ENOUGH, "2026-08-01"));
        let loaded = load_from(dir.path(), &bundled);
        assert_eq!(loaded.status.source, PricingSource::Bundled);
        assert_eq!(loaded.status.fetched_at, None);
        assert_eq!(loaded.registry.count(), bundled.count());
    }

    #[test]
    fn a_valid_cache_that_is_not_older_is_preferred() {
        let dir = tempfile::tempdir().unwrap();
        let bundled = registry_of(&doc(ENOUGH, "2026-08-01"));
        let rows = rows_per_provider_over_bundled_half();
        write_snapshot(dir.path(), &doc(rows + 1, "2026-09-30"), now()).unwrap();

        let loaded = load_from(dir.path(), &bundled);
        assert_eq!(loaded.status.source, PricingSource::Cached);
        assert_eq!(
            loaded
                .catalog_manifest
                .as_ref()
                .map(|manifest| manifest.source_id.as_str()),
            Some("models.dev")
        );
        assert_eq!(
            loaded.status.newest_last_updated.as_deref(),
            Some("2026-09-30")
        );
        assert_eq!(
            loaded.status.fetched_at.as_deref(),
            Some("2026-10-02T12:00:00+00:00")
        );
        // The cache's extra row is visible: this really is the cached table.
        assert!(loaded
            .registry
            .get("anthropic", &format!("m{rows}"))
            .is_some());
    }

    /// After an app update ships a newer bundle, an old cache must not shadow it.
    #[test]
    fn a_cache_older_than_the_bundle_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        write_snapshot(
            dir.path(),
            &doc(rows_per_provider_over_bundled_half(), "2026-07-01"),
            now(),
        )
        .unwrap();
        let bundled = registry_of(&doc(ENOUGH, "2026-08-24"));

        let loaded = load_from(dir.path(), &bundled);
        assert_eq!(loaded.status.source, PricingSource::Bundled);
        assert!(loaded.catalog_manifest.is_none());
    }

    #[test]
    fn legacy_cache_loads_without_a_manifest_until_upgraded() {
        let dir = tempfile::tempdir().unwrap();
        let rows = rows_per_provider_over_bundled_half();
        registry_of(&doc(rows, "2026-09-30"))
            .to_file(dir.path().join(CACHE_MODELS_FILE))
            .unwrap();
        std::fs::write(dir.path().join(CACHE_FETCHED_AT_FILE), now().to_rfc3339()).unwrap();
        let bundled = registry_of(&doc(ENOUGH, "2026-08-01"));
        let loaded = load_from(dir.path(), &bundled);
        assert_eq!(loaded.status.source, PricingSource::Cached);
        assert!(loaded.catalog_manifest.is_none());
    }

    #[test]
    fn corrupt_envelope_falls_back_to_valid_legacy_last_good_rows() {
        let dir = tempfile::tempdir().unwrap();
        let rows = rows_per_provider_over_bundled_half();
        write_snapshot(dir.path(), &doc(rows, "2026-09-30"), now()).unwrap();
        std::fs::write(dir.path().join(CACHE_SNAPSHOT_FILE), "{ truncated").unwrap();
        let bundled = registry_of(&doc(ENOUGH, "2026-08-01"));
        let loaded = load_from(dir.path(), &bundled);
        assert_eq!(loaded.status.source, PricingSource::Cached);
        assert!(loaded.catalog_manifest.is_none());
        assert_eq!(loaded.registry.count(), rows * REQUIRED_PROVIDERS.len());
    }

    #[test]
    fn a_corrupt_cache_falls_back_without_panicking() {
        let bundled = registry_of(&doc(ENOUGH, "2026-08-01"));

        // Not JSON at all.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(CACHE_MODELS_FILE), "{ truncated").unwrap();
        std::fs::write(dir.path().join(CACHE_FETCHED_AT_FILE), now().to_rfc3339()).unwrap();
        assert_eq!(
            load_from(dir.path(), &bundled).status.source,
            PricingSource::Bundled
        );

        // Valid JSON, but far too few rows to be a price list.
        let dir = tempfile::tempdir().unwrap();
        let tiny = registry_of(&doc(2, "2026-09-30"));
        tiny.to_file(dir.path().join(CACHE_MODELS_FILE)).unwrap();
        std::fs::write(dir.path().join(CACHE_FETCHED_AT_FILE), now().to_rfc3339()).unwrap();
        assert_eq!(
            load_from(dir.path(), &bundled).status.source,
            PricingSource::Bundled
        );

        // A good table with no readable fetch time.
        let dir = tempfile::tempdir().unwrap();
        let legacy = registry_of(&doc(ENOUGH, "2026-09-30"));
        legacy.to_file(dir.path().join(CACHE_MODELS_FILE)).unwrap();
        std::fs::write(dir.path().join(CACHE_FETCHED_AT_FILE), "yesterday-ish").unwrap();
        assert_eq!(
            load_from(dir.path(), &bundled).status.source,
            PricingSource::Bundled
        );
    }

    /// A refresh that fetches garbage must leave the previous good cache alone.
    #[test]
    fn a_rejected_snapshot_does_not_replace_the_cache() {
        let dir = tempfile::tempdir().unwrap();
        write_snapshot(
            dir.path(),
            &doc(rows_per_provider_over_bundled_half(), "2026-09-30"),
            now(),
        )
        .unwrap();
        let before = std::fs::read_to_string(dir.path().join(CACHE_SNAPSHOT_FILE)).unwrap();

        assert!(write_snapshot(dir.path(), &doc(2, "2026-10-01"), now()).is_err());
        assert!(write_snapshot(dir.path(), &json!([1, 2, 3]), now()).is_err());

        let after = std::fs::read_to_string(dir.path().join(CACHE_SNAPSHOT_FILE)).unwrap();
        assert_eq!(before, after);
    }

    #[test]
    fn invalid_provenance_rejection_preserves_last_known_good_envelope() {
        let dir = tempfile::tempdir().unwrap();
        let rows = rows_per_provider_over_bundled_half();
        write_snapshot(dir.path(), &doc(rows, "2026-09-30"), now()).unwrap();
        let before = std::fs::read(dir.path().join(CACHE_SNAPSHOT_FILE)).unwrap();
        let error = write_snapshot_with_source_hash(
            dir.path(),
            &doc(rows, "2026-10-01"),
            now(),
            "not-a-sha256".to_string(),
            "received_http_bytes".to_string(),
        )
        .unwrap_err();
        assert!(error.to_string().contains("source hash is invalid"));
        assert_eq!(
            before,
            std::fs::read(dir.path().join(CACHE_SNAPSHOT_FILE)).unwrap()
        );
    }

    #[test]
    #[serial_test::serial(routing_env, receipts_global_registry)]
    fn installing_catalog_invalidates_published_inventory_generation() {
        let _routing_restore = crate::cost_router::derived::RoutingCacheTestGuard::new();
        // Declared after the routing guard so drop order restores CURRENT
        // first, then the matching inventory/cache state.
        let _registry_restore = RestoreCurrentRegistry(current_loaded());
        let temp = tempfile::tempdir().unwrap();
        let _env =
            env_lock::lock_env([("PERMAGENT_PATH_ROOT", Some(temp.path().to_str().unwrap()))]);

        let seeded = Arc::new(crate::cost_router::inventory::build_snapshot(
            Default::default(),
            &|_, _| None,
        ));
        crate::cost_router::inventory::replace_snapshot_for_test(Some(seeded.clone()));
        assert!(
            crate::cost_router::inventory::current_snapshot()
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, &seeded)),
            "precondition: a published decision snapshot exists"
        );
        let generation = crate::cost_router::inventory::decision_generation();
        let marks = crate::cost_router::inventory::stale_marks_on_this_thread_for_test();

        let refreshed = doc(rows_per_provider_over_bundled_half(), "2026-10-02");
        let source_hash = hex::encode(Sha256::digest(serde_json::to_vec(&refreshed).unwrap()));
        install_snapshot_with_source_hash(&refreshed, source_hash).unwrap();

        // Exact on this thread's own invalidations; the global counter also
        // moves when a parallel test writes a Config, so it is only bounded.
        assert_eq!(
            crate::cost_router::inventory::stale_marks_on_this_thread_for_test(),
            marks + 1,
            "a successful production catalog refresh invalidates the inventory exactly once"
        );
        assert!(
            crate::cost_router::inventory::decision_generation() > generation,
            "a successful production catalog refresh advances inventory generation"
        );
        assert!(
            crate::cost_router::inventory::current_snapshot().is_none(),
            "the pre-refresh candidate and price snapshot must not remain decision-current"
        );
    }

    #[test]
    fn received_payload_hash_and_basis_are_persisted_verbatim() {
        let dir = tempfile::tempdir().unwrap();
        let source = doc(rows_per_provider_over_bundled_half(), "2026-09-30");
        // These bytes include formatting that serde_json would discard, which
        // distinguishes the HTTP payload digest from a normalized JSON hash.
        let exact_payload = format!("  {}\n", serde_json::to_string(&source).unwrap());
        let hash = hex::encode(Sha256::digest(exact_payload.as_bytes()));
        let normalized_hash = hex::encode(Sha256::digest(serde_json::to_vec(&source).unwrap()));
        assert_ne!(hash, normalized_hash);

        write_snapshot_with_source_hash(
            dir.path(),
            &source,
            now(),
            hash.clone(),
            "received_http_bytes".to_string(),
        )
        .unwrap();
        let snapshot: CachedCatalogSnapshot =
            serde_json::from_slice(&std::fs::read(dir.path().join(CACHE_SNAPSHOT_FILE)).unwrap())
                .unwrap();
        assert_eq!(snapshot.manifest.source_sha256, hash);
        assert_eq!(snapshot.manifest.source_hash_basis, "received_http_bytes");
    }

    #[test]
    fn catalog_manifest_reports_unverified_source_coverage_and_field_diffs() {
        let dir = tempfile::tempdir().unwrap();
        let baseline = doc(rows_per_provider_over_bundled_half(), "2026-09-30");
        write_snapshot(dir.path(), &baseline, now()).unwrap();

        let mut next = baseline.clone();
        let models = next["anthropic"]["models"].as_object_mut().unwrap();
        let changed = models.get_mut("m0").unwrap();
        changed["name"] = json!("Renamed model card");
        changed["tool_call"] = json!(true);
        changed["cost"]["input"] = json!(3.0);
        changed["limit"] = json!({ "context": 256000 });
        models.remove("m1");
        next["openai"]["models"]["brand-new"] = json!({
            "name": "New model",
            "cost": { "input": 1.0, "output": 2.0 }
        });
        next["anthropic"]["models"]["m2-20250101"] = json!({
            "name": "Versioned alias candidate",
            "cost": { "input": 1.0, "output": 2.0 }
        });
        next["anthropic"]["models"]["m2-20240101"] = json!({
            "cost": { "input": 1.0, "output": 2.0 }
        });

        write_snapshot(dir.path(), &next, now()).unwrap();
        let snapshot: CachedCatalogSnapshot =
            serde_json::from_slice(&std::fs::read(dir.path().join(CACHE_SNAPSHOT_FILE)).unwrap())
                .unwrap();
        let manifest = snapshot.manifest;
        assert_eq!(manifest.claim_scope, "aggregated_metadata_unverified");
        assert_eq!(
            manifest.source_model_count,
            rows_per_provider_over_bundled_half() * REQUIRED_PROVIDERS.len() + 2
        );
        assert_eq!(
            manifest.converted_model_count,
            manifest.source_model_count - 1
        );
        assert_eq!(manifest.skipped_model_count, 1);
        assert_eq!(manifest.stored_model_count, manifest.source_model_count - 2);
        assert_eq!(
            manifest.provider_model_counts["anthropic"],
            rows_per_provider_over_bundled_half() + 1
        );
        assert_eq!(
            manifest.source_field_coverage["name"],
            manifest.source_model_count - 1
        );
        assert_eq!(
            manifest.raw_source_model_ids_to_canonical_ids.len(),
            manifest.converted_model_count
        );
        assert!(!manifest.source_sha256.is_empty());
        assert!(manifest.source_field_coverage.contains_key("name"));
        assert!(!manifest.source_field_coverage.contains_key("reasoning"));
        let unknown = &manifest.source_unknown_fields_by_raw_model["anthropic/m2"];
        assert!(unknown.iter().any(|field| field == "tool_call"));
        assert!(unknown.iter().any(|field| field == "limit.context"));
        assert!(manifest
            .added_model_ids
            .iter()
            .any(|id| id.ends_with("/brand-new")));
        assert!(manifest
            .removed_model_ids
            .iter()
            .any(|id| id.ends_with("/m1")));
        assert!(manifest
            .canonical_id_collisions
            .get("anthropic/m2")
            .is_some_and(|ids| ids.len() == 2));
        let fields: BTreeMap<&str, (&Option<serde_json::Value>, &Option<serde_json::Value>)> =
            manifest.changed_fields_by_model["anthropic/m0"]
                .iter()
                .map(|change| {
                    (
                        change.field.as_str(),
                        (&change.old_value, &change.new_value),
                    )
                })
                .collect();
        for expected in ["name", "tool_call", "cost.input", "limit.context"] {
            assert!(
                fields.contains_key(expected),
                "missing field diff {expected}"
            );
        }
        assert_eq!(fields["tool_call"].0, &Some(json!(false)));
        assert_eq!(fields["tool_call"].1, &Some(json!(true)));
        assert_eq!(fields["cost.input"].0, &Some(json!(1.0)));
        assert_eq!(fields["cost.input"].1, &Some(json!(3.0)));
        assert_eq!(fields["limit.context"].0, &Some(json!(128000)));
        assert_eq!(fields["limit.context"].1, &Some(json!(256000)));
        assert!(manifest
            .alias_handling
            .contains("no semantic equivalence asserted"));
    }

    #[test]
    fn identical_refresh_has_empty_diff_and_does_not_add_qualification() {
        let dir = tempfile::tempdir().unwrap();
        let same = doc(rows_per_provider_over_bundled_half(), "2026-09-30");
        write_snapshot(dir.path(), &same, now()).unwrap();
        write_snapshot(dir.path(), &same, now()).unwrap();
        let snapshot: CachedCatalogSnapshot =
            serde_json::from_slice(&std::fs::read(dir.path().join(CACHE_SNAPSHOT_FILE)).unwrap())
                .unwrap();
        assert!(snapshot.manifest.added_model_ids.is_empty());
        assert!(snapshot.manifest.removed_model_ids.is_empty());
        assert!(snapshot.manifest.changed_fields_by_model.is_empty());
        assert_eq!(
            snapshot.manifest.claim_scope,
            "aggregated_metadata_unverified"
        );
        let value = serde_json::to_value(snapshot.manifest).unwrap();
        assert!(value.get("enabled_models").is_none());
        assert!(value.get("role_graduation").is_none());
    }

    #[test]
    fn zero_limits_and_new_modalities_are_retained_as_unknown_not_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let mut source = doc(rows_per_provider_over_bundled_half(), "2026-09-30");
        source["anthropic"]["models"]["m0"]["limit"] = json!({ "context": 0 });
        source["anthropic"]["models"]["m0"]["modalities"]["input"] =
            json!(["image", "new-modality"]);

        write_snapshot(dir.path(), &source, now()).unwrap();
        let snapshot: CachedCatalogSnapshot =
            serde_json::from_slice(&std::fs::read(dir.path().join(CACHE_SNAPSHOT_FILE)).unwrap())
                .unwrap();
        assert_eq!(
            snapshot
                .models
                .iter()
                .find(|m| m.id == "anthropic/m0")
                .unwrap()
                .limit
                .context,
            0
        );
        let unknown = &snapshot.manifest.source_unknown_fields_by_raw_model["anthropic/m0"];
        assert!(unknown.iter().any(|field| field == "limit.context"));
        assert!(unknown.iter().any(|field| field == "modalities.input"));
    }

    #[test]
    fn regressive_catalog_coverage_preserves_last_known_good_envelope() {
        let dir = tempfile::tempdir().unwrap();
        let rows = rows_per_provider_over_bundled_half();
        write_snapshot(dir.path(), &doc(rows * 2, "2026-09-30"), now()).unwrap();
        let before = std::fs::read(dir.path().join(CACHE_SNAPSHOT_FILE)).unwrap();
        let error = write_snapshot(
            dir.path(),
            &doc(rows.saturating_sub(1), "2026-10-01"),
            now(),
        )
        .unwrap_err();
        assert!(error.to_string().contains("less than half"));
        assert_eq!(
            before,
            std::fs::read(dir.path().join(CACHE_SNAPSHOT_FILE)).unwrap()
        );
    }

    /// Enough rows is not enough: a scrape that lost a provider we bill is rejected.
    #[test]
    fn a_snapshot_missing_a_required_provider_is_rejected() {
        let mut d = doc(ENOUGH * 2, "2026-09-30");
        d.as_object_mut().unwrap().remove("anthropic");
        let err = validate_models(registry_of(&d).all_models()).unwrap_err();
        assert!(err.contains("anthropic"), "{err}");
    }

    /// Upstream renamed Kimi from `moonshot` to `moonshotai`; the requirement
    /// is on the provider Permagent configures, so either spelling satisfies it.
    #[test]
    fn upstream_spellings_satisfy_a_required_provider() {
        for (configured, renamed) in [
            ("moonshot", "moonshotai"),
            ("zai", "zhipuai"),
            ("x-ai", "xai"),
        ] {
            let mut d = doc(ENOUGH * 2, "2026-09-30");
            let rows = d.as_object_mut().unwrap().remove(configured).unwrap();
            d.as_object_mut().unwrap().insert(renamed.to_string(), rows);
            validate_models(registry_of(&d).all_models())
                .unwrap_or_else(|e| panic!("{renamed} should satisfy {configured}: {e}"));
        }
    }

    #[test]
    fn staleness_is_measured_from_fetch_time_for_a_cache_and_row_dates_for_the_bundle() {
        let today = NaiveDate::from_ymd_opt(2026, 10, 2).unwrap();
        let cached = PricingStatus {
            source: PricingSource::Cached,
            fetched_at: Some("2026-09-25T00:00:00+00:00".to_string()),
            // Upstream's newest row is months old; that must not make a
            // week-old fetch look stale.
            newest_last_updated: Some("2026-06-01".to_string()),
        };
        assert_eq!(cached.age_days_on(today), Some(7));
        assert!(!cached.is_stale_on(today));

        let bundled = PricingStatus {
            source: PricingSource::Bundled,
            fetched_at: None,
            newest_last_updated: Some("2026-08-01".to_string()),
        };
        assert_eq!(bundled.age_days_on(today), Some(62));
        assert!(bundled.is_stale_on(today));

        let unknown = PricingStatus {
            source: PricingSource::Bundled,
            fetched_at: None,
            newest_last_updated: None,
        };
        assert!(unknown.is_stale_on(today), "unknown age is stale");
    }
}
