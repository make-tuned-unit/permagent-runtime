//! The canonical model table, and which copy of it prices a call.
//!
//! Two copies can exist. The BUNDLED one is compiled in from
//! `data/canonical_models.json`, a models.dev scrape that is only as fresh as
//! the last time someone ran `build_canonical_models` (2026-08-24 when this
//! was written, by which time Claude 5.5 and GPT-5.6 had both shipped without
//! a row). The CACHED one is what the daemon's weekly refresh writes to
//! `~/.permagent/pricing/`. [`current`] is the registry every cost lookup
//! reads: the cache when it is usable and not older than the bundled data,
//! otherwise the bundled one. A bad cache costs freshness, never correctness
//! and never a panic.

use super::CanonicalModel;
use crate::config::paths::Paths;
use anyhow::{Context, Result};
use chrono::{DateTime, NaiveDate, Utc};
use once_cell::sync::Lazy;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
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

/// A scrape smaller than this is a broken response, not a price list. The
/// bundled table holds ~4,100 rows; models.dev only grows.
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
            .map_or(true, |age| age > STALE_AFTER_DAYS)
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
    for m in models {
        let Some((provider, _)) = m.id.split_once('/') else {
            continue;
        };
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
}

/// Read and validate the cached copy in `dir`. `Err` says why it is unusable.
fn read_cache(dir: &Path) -> std::result::Result<(CanonicalModelRegistry, String), String> {
    let text = std::fs::read_to_string(dir.join(CACHE_MODELS_FILE))
        .map_err(|e| format!("cannot read {CACHE_MODELS_FILE}: {e}"))?;
    let models: Vec<CanonicalModel> = serde_json::from_str(&text)
        .map_err(|e| format!("cannot parse {CACHE_MODELS_FILE}: {e}"))?;
    validate_models(&models)?;
    let fetched_at = std::fs::read_to_string(dir.join(CACHE_FETCHED_AT_FILE))
        .map_err(|e| format!("cannot read {CACHE_FETCHED_AT_FILE}: {e}"))?
        .trim()
        .to_string();
    DateTime::parse_from_rfc3339(&fetched_at)
        .map_err(|e| format!("{CACHE_FETCHED_AT_FILE} is not a timestamp: {e}"))?;
    Ok((registry_from_models(models), fetched_at))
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
        status: PricingStatus {
            source: PricingSource::Bundled,
            fetched_at: None,
            newest_last_updated: bundled_newest.clone(),
        },
    };

    if !dir.join(CACHE_MODELS_FILE).exists() {
        return as_bundled();
    }
    match read_cache(dir) {
        Ok((cached, fetched_at)) => {
            let cached_newest = newest_last_updated(&cached);
            if cached_newest >= bundled_newest {
                Loaded {
                    registry: Arc::new(cached),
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
    }
}

/// Convert a models.dev document, validate it, and install it as the cached
/// copy in `dir` (atomically: write-then-rename, `fetched_at` last so a
/// half-written snapshot reads as invalid rather than as fresh). Returns the
/// row count. Does NOT touch the registry in use; see [`install_snapshot`].
fn write_snapshot(dir: &Path, json: &serde_json::Value, now: DateTime<Utc>) -> Result<usize> {
    let conversion = super::convert::registry_from_models_dev(json)?;
    validate_models(conversion.registry.all_models())
        .map_err(|why| anyhow::anyhow!("rejected models.dev snapshot: {why}"))?;

    std::fs::create_dir_all(dir).context("cannot create the pricing cache directory")?;
    let tmp = dir.join(format!("{CACHE_MODELS_FILE}.tmp"));
    conversion.registry.to_file(&tmp)?;
    std::fs::rename(&tmp, dir.join(CACHE_MODELS_FILE))
        .context("cannot move the new pricing snapshot into place")?;
    std::fs::write(dir.join(CACHE_FETCHED_AT_FILE), now.to_rfc3339())
        .context("cannot record when pricing was fetched")?;
    Ok(conversion.converted)
}

/// Install a fetched models.dev document as the cached price table and start
/// serving it. The caller owns the network fetch (and its sovereignty gate);
/// this owns everything after the bytes arrive.
pub fn install_snapshot(json: &serde_json::Value) -> Result<PricingStatus> {
    write_snapshot(&pricing_cache_dir(), json, Utc::now())?;
    reload_current();
    pricing_status().context("canonical registry unavailable after refresh")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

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
        write_snapshot(dir.path(), &doc(ENOUGH + 1, "2026-09-30"), now()).unwrap();

        let loaded = load_from(dir.path(), &bundled);
        assert_eq!(loaded.status.source, PricingSource::Cached);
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
            .get("anthropic", &format!("m{ENOUGH}"))
            .is_some());
    }

    /// After an app update ships a newer bundle, an old cache must not shadow it.
    #[test]
    fn a_cache_older_than_the_bundle_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        write_snapshot(dir.path(), &doc(ENOUGH, "2026-07-01"), now()).unwrap();
        let bundled = registry_of(&doc(ENOUGH, "2026-08-24"));

        let loaded = load_from(dir.path(), &bundled);
        assert_eq!(loaded.status.source, PricingSource::Bundled);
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
        write_snapshot(dir.path(), &doc(ENOUGH, "2026-09-30"), now()).unwrap();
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
        write_snapshot(dir.path(), &doc(ENOUGH, "2026-09-30"), now()).unwrap();
        let before = std::fs::read_to_string(dir.path().join(CACHE_MODELS_FILE)).unwrap();

        assert!(write_snapshot(dir.path(), &doc(2, "2026-10-01"), now()).is_err());
        assert!(write_snapshot(dir.path(), &json!([1, 2, 3]), now()).is_err());

        let after = std::fs::read_to_string(dir.path().join(CACHE_MODELS_FILE)).unwrap();
        assert_eq!(before, after);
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
