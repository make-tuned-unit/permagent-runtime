//! Automatic model discovery.
//!
//! Every provider with a key can list its models live (`GET v1/models`,
//! `api/tags`, ...), but nothing used to ask: a model released after the user
//! configured a provider (Haiku 5.5, a new GPT) stayed invisible until someone
//! pressed a refresh button, and the price table that would let the router rank
//! it was frozen at the bundled scrape. This loop closes both gaps.
//!
//! One pass:
//!   1. refresh the price table first when its snapshot is missing or older
//!      than [`PRICING_MAX_AGE`] (same fetch, same egress guard as
//!      `pricing_refresh`), so newly discovered ids can be priced in the same
//!      pass;
//!   2. for every provider that supports listing, is configured (key present, or
//!      keyless-local like Ollama; the SAME check the Settings inventory uses,
//!      `ProviderInventoryEntry::configured`) and whose stored list is stale
//!      (24 h), build it, list its models and store the list through
//!      `ProviderInventoryService::store_refreshed_models` (failures through
//!      `store_refresh_error`);
//!   3. report, per provider, the discovered ids that have NO price row in
//!      `canonical::current()`. They are kept (a model with no price is still
//!      usable and selectable), never priced by guesswork.
//!
//! Boundaries:
//!   - Every network call that leaves the machine goes through
//!     `guard_outbound_egress` (audited; refused in sovereign mode). A provider
//!     whose `data_locality()` is `Local` (loopback Ollama, in-process
//!     inference) is not egress and is listed without the guard, so a sovereign
//!     install still discovers its local models. In sovereign mode every cloud
//!     provider is skipped with `egress_refused` and the pricing fetch is skipped.
//!   - `dynamic_models: false` on a declarative provider opts it out
//!     (`supports_refresh == false`); subprocess-backed `*_acp` adapters are not
//!     spawned by a background loop.
//!   - Providers are listed sequentially, each bounded by
//!     [`PER_PROVIDER_TIMEOUT`], and never more than one pass runs at a time
//!     (the loop and `POST /config/models/refresh` share one lock).
//!   - No secrets are logged: only provider ids, counts and model ids.

use crate::pricing_refresh::{refresh_if_older_than, PricingPass};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use permagent::providers::canonical::{
    current_registry, map_to_canonical_model, CanonicalModelRegistry,
};
use permagent::providers::inventory::{
    ProviderInventoryEntry, ProviderInventoryService, STALE_AFTER_HOURS,
};
use permagent::session::SessionManager;
use serde::Serialize;
use std::collections::HashSet;
use std::future::Future;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

/// Let boot settle (and the pricing loop's own first pass start) first.
const BOOT_DELAY: Duration = Duration::from_secs(90);

/// A stored model list is current for [`STALE_AFTER_HOURS`] (24 h); this is the
/// loop cadence.
const REFRESH_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

/// After a pass with errors, try again in this long. Also the minimum gap
/// between two attempts on the same provider, so a bad key is not retried
/// every minute.
const RETRY_AFTER_FAILURE: Duration = Duration::from_secs(2 * 60 * 60);

/// One provider's listing call is abandoned after this long.
const PER_PROVIDER_TIMEOUT: Duration = Duration::from_secs(20);

/// Refresh the price table at the start of a pass when it is older than this.
const PRICING_MAX_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// Longest list of unpriced ids written to the log line (the JSON report and
/// the jsonl file always carry the full list).
const LOG_UNPRICED_CAP: usize = 40;

const LOG_FILE: &str = "model_discovery.jsonl";

/// One provider's result in a pass.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ProviderReport {
    pub provider: String,
    /// `stored`, `skipped` or `error`.
    pub status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Models in the stored list after this pass (for `skipped`, the list that
    /// was already stored).
    pub discovered: usize,
    /// Ids not in the previously stored list.
    pub new: usize,
    /// Discovered ids with no row in the price table in use.
    pub unpriced: Vec<String>,
}

/// The whole pass; also the JSON body of `POST /config/models/refresh`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PassReport {
    pub started_at: String,
    pub forced: bool,
    /// `fresh`, `refreshed`, `skipped` or `failed`.
    pub pricing: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pricing_error: Option<String>,
    pub providers: Vec<ProviderReport>,
}

impl PassReport {
    fn had_errors(&self) -> bool {
        self.providers.iter().any(|p| p.status == "error") || self.pricing == "failed"
    }
}

/// Another pass holds the lock.
#[derive(Debug)]
pub struct PassBusy;

/// What listing one provider produced.
enum FetchOutcome {
    Models(Vec<String>),
    /// Deliberately not listed (egress refused); not an error.
    Refused(&'static str),
    Failed(String),
}

static PASS_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static LOG_LOCK: Mutex<()> = Mutex::new(());

fn short(text: &str) -> String {
    text.chars().take(300).collect()
}

/// A stored list is worth refreshing when it is older than the staleness window
/// AND the last attempt (a failure leaves `last_updated_at` untouched) was not
/// within [`RETRY_AFTER_FAILURE`]. Pure so the pacing is testable.
fn needs_refresh(
    last_updated_at: Option<DateTime<Utc>>,
    last_attempt_at: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> bool {
    if last_updated_at.is_some_and(|t| now - t < ChronoDuration::hours(STALE_AFTER_HOURS)) {
        return false;
    }
    let retry_gap =
        ChronoDuration::from_std(RETRY_AFTER_FAILURE).unwrap_or_else(|_| ChronoDuration::hours(2));
    if last_attempt_at.is_some_and(|t| now - t < retry_gap) {
        return false;
    }
    true
}

/// Why a provider is not listed this pass, `None` when it should be.
fn skip_reason(
    entry: &ProviderInventoryEntry,
    force: bool,
    now: DateTime<Utc>,
) -> Option<&'static str> {
    if !entry.supports_refresh {
        // Engine cannot list, or a declarative provider set `dynamic_models: false`.
        Some("listing_not_supported_or_opted_out")
    } else if !entry.configured {
        Some("not_configured")
    } else if !force && !needs_refresh(entry.last_updated_at, entry.last_refresh_attempt_at, now) {
        Some("fresh")
    } else {
        None
    }
}

/// Subprocess-backed adapters (`claude_acp`, `codex_acp`, ...) start a CLI to
/// answer a listing call, which a daily background loop must not do.
fn is_subprocess_adapter(provider_id: &str) -> bool {
    provider_id.ends_with("_acp")
}

/// The discovered ids with no row in `registry`. `None` registry (could not be
/// loaded) reports nothing rather than calling everything unpriced.
fn unpriced_ids(
    registry: Option<&CanonicalModelRegistry>,
    provider: &str,
    ids: &[String],
) -> Vec<String> {
    let Some(registry) = registry else {
        return Vec::new();
    };
    ids.iter()
        .filter(|id| map_to_canonical_model(provider, id, registry).is_none())
        .cloned()
        .collect()
}

fn skipped(provider: &str, reason: &str, stored: usize) -> ProviderReport {
    ProviderReport {
        provider: provider.to_string(),
        status: "skipped",
        reason: Some(reason.to_string()),
        discovered: stored,
        new: 0,
        unpriced: Vec::new(),
    }
}

/// List and store one provider. `fetch` does the network part (build, egress
/// guard, listing) so a test can supply a fake provider; everything else here
/// is exactly what production runs.
async fn discover_one<F, Fut>(
    service: &ProviderInventoryService,
    entry: &ProviderInventoryEntry,
    force: bool,
    registry: Option<&CanonicalModelRegistry>,
    fetch: F,
) -> ProviderReport
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = FetchOutcome>,
{
    let id = entry.provider_id.as_str();
    if let Some(reason) = skip_reason(entry, force, Utc::now()) {
        return skipped(id, reason, entry.models.len());
    }

    match fetch().await {
        FetchOutcome::Refused(reason) => skipped(id, reason, entry.models.len()),
        FetchOutcome::Failed(message) => {
            record_error(service, id, &message).await;
            ProviderReport {
                provider: id.to_string(),
                status: "error",
                reason: Some(message),
                discovered: entry.models.len(),
                new: 0,
                unpriced: Vec::new(),
            }
        }
        FetchOutcome::Models(listed) => {
            let mut seen = HashSet::new();
            let ids: Vec<String> = listed
                .into_iter()
                .filter(|m| !m.trim().is_empty() && seen.insert(m.clone()))
                .collect();
            if ids.is_empty() {
                // Never overwrite a stored list with nothing: an engine that does
                // not really list answers `Ok([])`.
                let message = "provider returned an empty model list; keeping the previous list";
                record_error(service, id, message).await;
                return ProviderReport {
                    provider: id.to_string(),
                    status: "error",
                    reason: Some(message.to_string()),
                    discovered: entry.models.len(),
                    new: 0,
                    unpriced: Vec::new(),
                };
            }
            let previous: HashSet<&str> = entry.models.iter().map(|m| m.id.as_str()).collect();
            let new = ids
                .iter()
                .filter(|m| !previous.contains(m.as_str()))
                .count();
            match service.store_refreshed_models(id, &ids).await {
                Ok(()) => ProviderReport {
                    provider: id.to_string(),
                    status: "stored",
                    reason: None,
                    discovered: ids.len(),
                    new,
                    unpriced: unpriced_ids(registry, id, &ids),
                },
                Err(e) => ProviderReport {
                    provider: id.to_string(),
                    status: "error",
                    reason: Some(short(&format!("could not store the model list: {e:#}"))),
                    discovered: entry.models.len(),
                    new: 0,
                    unpriced: Vec::new(),
                },
            }
        }
    }
}

async fn record_error(service: &ProviderInventoryService, provider: &str, message: &str) {
    if let Err(e) = service.store_refresh_error(provider, message).await {
        tracing::warn!(
            target: "model_discovery",
            "model_discovery: could not record the refresh error for {provider}: {e:#}"
        );
    }
}

/// The production `fetch`: build the provider the way the Settings model list
/// does (`create_with_default_model`), pass the egress guard when it runs off
/// this machine, and list its models under [`PER_PROVIDER_TIMEOUT`].
async fn live_fetch(provider_id: &str) -> FetchOutcome {
    let provider = match permagent::providers::get_from_registry(provider_id).await {
        Ok(entry) => entry.create_with_default_model(Vec::new()).await,
        Err(e) => Err(e),
    };
    let provider = match provider {
        Ok(p) => p,
        Err(e) => return FetchOutcome::Failed(short(&format!("could not build provider: {e:#}"))),
    };

    if matches!(
        provider.data_locality(),
        permagent::sovereignty::DataLocality::Cloud
    ) && !permagent::sovereignty::guard_outbound_egress(
        permagent::sovereignty::EgressKind::ModelDiscovery,
        provider_id,
        "model_discovery",
    )
    .await
    {
        return FetchOutcome::Refused("egress_refused");
    }

    let listed =
        tokio::time::timeout(PER_PROVIDER_TIMEOUT, provider.fetch_supported_models()).await;
    if provider.credentials_stale() {
        return FetchOutcome::Refused("credentials_changed");
    }
    match listed {
        Err(_) => FetchOutcome::Failed(format!(
            "listing timed out after {}s",
            PER_PROVIDER_TIMEOUT.as_secs()
        )),
        Ok(Err(e)) => FetchOutcome::Failed(short(&e.to_string())),
        Ok(Ok(ids)) => FetchOutcome::Models(ids),
    }
}

fn log_path() -> PathBuf {
    permagent::config::paths::Paths::in_state_dir("logs").join(LOG_FILE)
}

fn log_provider(report: &ProviderReport) {
    let shown: Vec<&str> = report
        .unpriced
        .iter()
        .take(LOG_UNPRICED_CAP)
        .map(String::as_str)
        .collect();
    let more = report.unpriced.len().saturating_sub(LOG_UNPRICED_CAP);
    let tail = if more > 0 {
        format!(", +{more} more")
    } else {
        String::new()
    };
    let line = format!(
        "model_discovery: {} discovered={} new={} unpriced=[{}{}]",
        report.provider,
        report.discovered,
        report.new,
        shown.join(", "),
        tail
    );
    if report.status == "error" {
        tracing::warn!(
            target: "model_discovery",
            "{line} error={}",
            report.reason.as_deref().unwrap_or("")
        );
    } else {
        tracing::info!(target: "model_discovery", "{line}");
    }
    append_jsonl(&log_path(), report);
}

fn append_jsonl(path: &std::path::Path, report: &ProviderReport) {
    let _guard = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let record = serde_json::json!({
        "ts": Utc::now().to_rfc3339(),
        "provider": report.provider,
        "status": report.status,
        "reason": report.reason,
        "discovered": report.discovered,
        "new": report.new,
        "unpriced": report.unpriced,
    });
    let result = (|| -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?;
        writeln!(file, "{record}")
    })();
    if let Err(e) = result {
        tracing::warn!(
            target: "model_discovery",
            "model_discovery: could not append {}: {e}",
            path.display()
        );
    }
}

/// One discovery pass: pricing first, then every eligible provider in turn.
/// `force` ignores the staleness window (the manual trigger) and forces the
/// pricing fetch. `Err(PassBusy)` when another pass is already running.
pub async fn run_pass(force: bool) -> Result<PassReport, PassBusy> {
    let _running = PASS_LOCK.try_lock().map_err(|_| PassBusy)?;
    let started_at = Utc::now().to_rfc3339();

    let max_age = if force {
        Duration::ZERO
    } else {
        PRICING_MAX_AGE
    };
    let (pricing, pricing_error) = match refresh_if_older_than(max_age).await {
        PricingPass::Fresh => ("fresh", None),
        PricingPass::Refreshed => ("refreshed", None),
        PricingPass::Skipped => ("skipped", None),
        PricingPass::Failed(e) => ("failed", Some(short(&e))),
    };
    if let Some(e) = &pricing_error {
        tracing::warn!(target: "model_discovery", "model_discovery: pricing refresh failed: {e}");
    }

    // Read after the pricing step so a fresh snapshot prices this pass.
    let registry = current_registry().ok();
    let service = ProviderInventoryService::new(SessionManager::instance().storage().clone());

    let mut ids: Vec<String> = permagent::providers::providers()
        .await
        .into_iter()
        .map(|(metadata, _)| metadata.name)
        .filter(|name| !is_subprocess_adapter(name))
        .collect();
    ids.sort();
    ids.dedup();

    let mut providers = Vec::with_capacity(ids.len());
    for id in ids {
        let entry = match service.entry_for_provider(&id).await {
            Ok(Some(entry)) => entry,
            Ok(None) => continue,
            Err(e) => {
                let report = ProviderReport {
                    provider: id.clone(),
                    status: "error",
                    reason: Some(short(&format!("inventory read failed: {e:#}"))),
                    discovered: 0,
                    new: 0,
                    unpriced: Vec::new(),
                };
                log_provider(&report);
                providers.push(report);
                continue;
            }
        };
        let report = discover_one(&service, &entry, force, registry.as_deref(), || {
            live_fetch(&id)
        })
        .await;
        if report.status != "skipped" {
            log_provider(&report);
        }
        providers.push(report);
    }

    // Let the sync cheap ladder see what is now stored.
    permagent::cost_router::discovered::warm_cache().await;

    Ok(PassReport {
        started_at,
        forced: force,
        pricing,
        pricing_error,
        providers,
    })
}

/// Boot delay, then one pass a day; a pass with errors is retried after
/// [`RETRY_AFTER_FAILURE`]. Per-provider staleness (24 h) means a restart does
/// not re-hit every API.
pub fn spawn() {
    tokio::spawn(async move {
        tokio::time::sleep(BOOT_DELAY).await;
        // Load the stored inventory even if the first pass is skipped or busy.
        permagent::cost_router::discovered::warm_cache().await;
        // Shadow model inventory (G3b): built here, not inside `run_pass`, so the
        // pass stays free of the registry walk and local-runtime probe in tests.
        permagent::cost_router::inventory::build_inventory().await;
        loop {
            let wait = match run_pass(false).await {
                Ok(report) if report.had_errors() => RETRY_AFTER_FAILURE,
                Ok(_) => REFRESH_INTERVAL,
                Err(PassBusy) => RETRY_AFTER_FAILURE,
            };
            permagent::cost_router::inventory::build_inventory().await;
            tokio::time::sleep(wait).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// An inventory service on its own temp SQLite, plus the entry the real
    /// builtin `openai` provider describes (the global registry always has it).
    async fn fixture() -> (
        tempfile::TempDir,
        ProviderInventoryService,
        ProviderInventoryEntry,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let manager = SessionManager::new(dir.path().to_path_buf());
        let service = ProviderInventoryService::new(manager.storage().clone());
        let mut entry = service
            .entry_for_provider("openai")
            .await
            .unwrap()
            .expect("openai is a registered provider");
        // The state of a configured, never-listed provider; independent of the
        // machine's real keys.
        entry.supports_refresh = true;
        entry.configured = true;
        entry.last_updated_at = None;
        entry.last_refresh_attempt_at = None;
        (dir, service, entry)
    }

    fn priced_registry(provider: &str, model: &str) -> CanonicalModelRegistry {
        let mut registry = CanonicalModelRegistry::new();
        let row: permagent::providers::canonical::CanonicalModel =
            serde_json::from_value(serde_json::json!({
                "id": format!("{provider}/{model}"),
                "name": model,
                "tool_call": true,
                "modalities": {"input": ["text"], "output": ["text"]}
            }))
            .unwrap();
        registry.register(provider, model, row);
        registry
    }

    #[tokio::test]
    async fn the_pass_stores_what_a_fake_provider_lists() {
        let (_dir, service, entry) = fixture().await;
        let report = discover_one(&service, &entry, false, None, || async {
            FetchOutcome::Models(vec![
                "zz-model-a".to_string(),
                "zz-model-b".to_string(),
                "zz-model-a".to_string(), // duplicate is dropped
            ])
        })
        .await;
        assert_eq!(report.status, "stored", "{report:?}");
        assert_eq!(report.discovered, 2);
        assert_eq!(report.new, 2);

        let stored = service.entry_for_provider("openai").await.unwrap().unwrap();
        let ids: Vec<&str> = stored.models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, vec!["zz-model-a", "zz-model-b"]);
        assert!(stored.last_updated_at.is_some());
        assert!(stored.last_refresh_error.is_none());
    }

    #[tokio::test]
    async fn unpriced_ids_are_reported_not_dropped() {
        let (_dir, service, entry) = fixture().await;
        let registry = priced_registry("openai", "zz-priced");
        let report = discover_one(&service, &entry, false, Some(&registry), || async {
            FetchOutcome::Models(vec!["zz-priced".to_string(), "zz-unpriced".to_string()])
        })
        .await;
        assert_eq!(report.status, "stored");
        assert_eq!(report.unpriced, vec!["zz-unpriced".to_string()]);
        // Both are kept in the stored list.
        let stored = service.entry_for_provider("openai").await.unwrap().unwrap();
        assert_eq!(stored.models.len(), 2);
    }

    #[tokio::test]
    async fn an_opted_out_provider_is_never_listed() {
        let (_dir, service, mut entry) = fixture().await;
        entry.supports_refresh = false; // what `dynamic_models: false` registers
        let called = AtomicBool::new(false);
        let report = discover_one(&service, &entry, true, None, || {
            called.store(true, Ordering::SeqCst);
            async { FetchOutcome::Models(vec!["zz-x".to_string()]) }
        })
        .await;
        assert_eq!(report.status, "skipped");
        assert!(!called.load(Ordering::SeqCst), "fetch must not run");
    }

    #[tokio::test]
    async fn an_unconfigured_provider_is_skipped() {
        let (_dir, service, mut entry) = fixture().await;
        entry.configured = false;
        let report = discover_one(&service, &entry, true, None, || async {
            FetchOutcome::Models(vec!["zz-x".to_string()])
        })
        .await;
        assert_eq!(report.reason.as_deref(), Some("not_configured"));
    }

    #[tokio::test]
    async fn a_fresh_list_is_not_fetched_again_unless_forced() {
        let (_dir, service, mut entry) = fixture().await;
        entry.last_updated_at = Some(Utc::now() - ChronoDuration::hours(1));
        let called = AtomicBool::new(false);
        let report = discover_one(&service, &entry, false, None, || {
            called.store(true, Ordering::SeqCst);
            async { FetchOutcome::Models(vec!["zz-x".to_string()]) }
        })
        .await;
        assert_eq!(report.reason.as_deref(), Some("fresh"));
        assert!(!called.load(Ordering::SeqCst));

        let forced = discover_one(&service, &entry, true, None, || async {
            FetchOutcome::Models(vec!["zz-x".to_string()])
        })
        .await;
        assert_eq!(forced.status, "stored");
    }

    #[tokio::test]
    async fn a_failed_listing_is_recorded_and_the_old_list_kept() {
        let (_dir, service, entry) = fixture().await;
        let report = discover_one(&service, &entry, false, None, || async {
            FetchOutcome::Failed("boom".to_string())
        })
        .await;
        assert_eq!(report.status, "error");
        let stored = service.entry_for_provider("openai").await.unwrap().unwrap();
        assert_eq!(stored.last_refresh_error.as_deref(), Some("boom"));

        // An empty answer never overwrites a stored list either.
        let empty = discover_one(&service, &entry, false, None, || async {
            FetchOutcome::Models(Vec::new())
        })
        .await;
        assert_eq!(empty.status, "error");
    }

    #[test]
    fn staleness_window_and_retry_gap() {
        let now = Utc::now();
        let hours = ChronoDuration::hours;
        // Never listed: go.
        assert!(needs_refresh(None, None, now));
        // Listed an hour ago: wait.
        assert!(!needs_refresh(
            Some(now - hours(1)),
            Some(now - hours(1)),
            now
        ));
        // Listed 25 h ago: go.
        assert!(needs_refresh(
            Some(now - hours(25)),
            Some(now - hours(25)),
            now
        ));
        // Stale, but a failed attempt 10 minutes ago: back off.
        assert!(!needs_refresh(
            Some(now - hours(30)),
            Some(now - ChronoDuration::minutes(10)),
            now
        ));
        // Never listed and failed 3 h ago: try again.
        assert!(needs_refresh(None, Some(now - hours(3)), now));
    }

    #[test]
    fn unpriced_ids_use_the_registry_it_is_given() {
        let registry = priced_registry("openai", "zz-only-in-snapshot");
        let ids = vec!["zz-only-in-snapshot".to_string(), "zz-nowhere".to_string()];
        assert_eq!(
            unpriced_ids(Some(&registry), "openai", &ids),
            vec!["zz-nowhere".to_string()]
        );
        assert!(unpriced_ids(None, "openai", &ids).is_empty());
    }

    #[test]
    fn subprocess_adapters_are_not_listed_by_the_loop() {
        assert!(is_subprocess_adapter("claude_acp"));
        assert!(!is_subprocess_adapter("anthropic"));
    }
}
