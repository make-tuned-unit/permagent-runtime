//! Weekly refresh of the model price table.
//!
//! Every dollar the spend ledger records and every reservation the budget gate
//! computes is `tokens x a per-model rate`. The rates ship inside the binary as
//! a models.dev scrape, and the scrape ages: by 2026-10-02 it was five weeks
//! old and had no row for the Claude 5.5 or GPT-5.6 models actually in use, so
//! those billed at hand-kept fallbacks, and one row (Sonnet 5) was simply wrong.
//! Hand-editing fallbacks is how that happened; this loop is the part that does
//! not depend on someone remembering.
//!
//! One GET of <https://models.dev/api.json> shortly after boot and then every
//! [`REFRESH_INTERVAL`], converted by the SAME code that builds the bundled
//! table (`permagent::providers::canonical::registry_from_models_dev`),
//! validated, and written to `~/.permagent/pricing/`. The registry cost lookups
//! read then prefers that copy while it is usable and not older than the bundled
//! one (see `canonical::registry::current`), so a refresh takes effect without a
//! restart and a bad fetch changes nothing.
//!
//! The fetch is outbound egress like any other: it goes through
//! `guard_outbound_egress` (audited; refused in sovereign mode). A sovereign
//! install keeps pricing from the bundled table and is told, in the log, how
//! old that is. Staleness is logged at boot and after each pass; the threshold
//! is `STALE_AFTER_DAYS`. There is no surface for it beyond the log today:
//! `/status` is a bare liveness string and the cost ledger rows carry no
//! per-row provenance column, so adding either would be new schema for a number
//! the log already states.

use chrono::{NaiveDate, Utc};
use permagent::providers::canonical::{
    MODELS_DEV_API_URL, PricingStatus, catalog_snapshot_manifest,
    install_snapshot_with_source_hash, pricing_status,
};
use sha2::{Digest, Sha256};
use std::time::Duration;

/// Let boot settle before the first pass (same courtesy as `analytics_drain`).
const BOOT_DELAY: Duration = Duration::from_secs(60);

/// Prices change on a scale of weeks; a snapshot a week old is current enough,
/// and a weekly GET of one public file is not a load worth tuning.
const REFRESH_INTERVAL: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// After a failed pass, try again in this long rather than waiting a week with
/// no data. Slow enough that an offline machine costs nothing.
const RETRY_AFTER_FAILURE: Duration = Duration::from_secs(6 * 60 * 60);

/// The models.dev document is ~10 MB today; anything beyond this is not it.
const MAX_BODY_BYTES: usize = 64 * 1024 * 1024;

fn http_client() -> &'static reqwest::Client {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(60))
            .user_agent("permagent/pricing-refresh")
            .build()
            .expect("reqwest client builds")
    })
}

/// Parse the response body while retaining a digest of its exact wire bytes.
/// This stays separate from the HTTP client so the provenance handoff can be
/// tested with a fixture and never needs a live models.dev request.
fn parse_snapshot_body(bytes: &[u8]) -> Result<(serde_json::Value, String), String> {
    let source_sha256 = hex::encode(Sha256::digest(bytes));
    let json = serde_json::from_slice(bytes).map_err(|e| format!("response is not JSON: {e}"))?;
    Ok((json, source_sha256))
}

/// How long to wait before the next fetch, given the age of the cached copy.
/// `None` age (no cache, or the bundled table only) means fetch now. Pure so
/// the pacing is testable without a clock or a network.
fn delay_until_next_fetch(cache_age: Option<Duration>) -> Duration {
    match cache_age {
        Some(age) if age < REFRESH_INTERVAL => REFRESH_INTERVAL - age,
        _ => Duration::ZERO,
    }
}

/// Age of the cached copy, `None` when the table in use is the bundled one.
fn cache_age(status: &PricingStatus) -> Option<Duration> {
    let fetched = chrono::DateTime::parse_from_rfc3339(status.fetched_at.as_deref()?).ok()?;
    (Utc::now() - fetched.with_timezone(&Utc)).to_std().ok()
}

/// The one-line statement of how current prices are, and whether to shout.
/// Pure (takes `today`) so the threshold is testable.
fn staleness_report(status: &PricingStatus, today: NaiveDate) -> (bool, String) {
    let age = status
        .age_days_on(today)
        .map_or_else(|| "unknown".to_string(), |d| format!("{d} days"));
    let line = format!(
        "pricing_source={} pricing_age={} fetched_at={} newest_row={}",
        status.source.as_str(),
        age,
        status.fetched_at.as_deref().unwrap_or("-"),
        status.newest_last_updated.as_deref().unwrap_or("-"),
    );
    (status.is_stale_on(today), line)
}

fn log_pricing_status(context: &str) {
    let Some(status) = pricing_status() else {
        tracing::warn!(target: "pricing_refresh", "{context}: no price table is loaded");
        return;
    };
    let (stale, line) = staleness_report(&status, Utc::now().date_naive());
    if stale {
        tracing::warn!(
            target: "pricing_refresh",
            "{context}: model prices are STALE — spend figures may be wrong. {line}"
        );
    } else {
        tracing::info!(target: "pricing_refresh", "{context}: {line}");
    }
}

/// Fetch, validate and install one snapshot. `Ok(false)` is a pass that was
/// deliberately not made (sovereign mode / egress refused).
async fn fetch_and_install() -> Result<bool, String> {
    if permagent::sovereignty::global_sovereign_mode() {
        return Ok(false);
    }
    // The audited choke point: a mid-pass sovereign flip or an unwritable audit
    // log skips the fetch rather than egressing unrecorded.
    if !permagent::sovereignty::guard_outbound_egress(
        permagent::sovereignty::EgressKind::PricingRefresh,
        MODELS_DEV_API_URL,
        "pricing_refresh",
    )
    .await
    {
        return Ok(false);
    }

    let response = http_client()
        .get(MODELS_DEV_API_URL)
        .send()
        .await
        .map_err(|e| format!("request failed: {e}"))?;
    if !response.status().is_success() {
        return Err(format!("models.dev answered {}", response.status()));
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|e| format!("could not read the response: {e}"))?;
    if bytes.len() > MAX_BODY_BYTES {
        return Err(format!(
            "response is {} bytes — not a price list",
            bytes.len()
        ));
    }

    // Parse, convert, validate and write off the async runtime: a few MB of
    // JSON and a file write are not something to do on a reactor thread.
    let status = tokio::task::spawn_blocking(move || {
        let (json, source_sha256) = parse_snapshot_body(&bytes)?;
        install_snapshot_with_source_hash(&json, source_sha256).map_err(|e| format!("{e:#}"))
    })
    .await
    .map_err(|e| format!("refresh task failed: {e}"))??;

    let (stale, line) = staleness_report(&status, Utc::now().date_naive());
    if let Some(manifest) = catalog_snapshot_manifest() {
        let changed_field_rows = manifest.changed_fields_by_model.len();
        let changed_field_count: usize = manifest
            .changed_fields_by_model
            .values()
            .map(Vec::len)
            .sum();
        tracing::info!(
            target: "pricing_refresh",
            "aggregated model catalog refreshed: source={} scope={} source_rows={} stored_rows={} skipped={} providers={} added={} removed={} changed_rows={} changed_fields={} sha256={} fetched_at={}; {line}",
            manifest.source_id,
            manifest.claim_scope,
            manifest.source_model_count,
            manifest.stored_model_count,
            manifest.skipped_model_count,
            manifest.provider_model_counts.len(),
            manifest.added_model_ids.len(),
            manifest.removed_model_ids.len(),
            changed_field_rows,
            changed_field_count,
            manifest.source_sha256,
            manifest.fetched_at,
        );
    } else {
        tracing::info!(target: "pricing_refresh", "model prices refreshed: {line}");
    }
    if stale {
        // A fresh fetch of a stale source (upstream stopped updating) is worth
        // knowing about, but `age` here is measured from the fetch, so this only
        // trips on a clock problem.
        tracing::warn!(target: "pricing_refresh", "refreshed prices already read as stale: {line}");
    }
    Ok(true)
}

/// How one on-demand pricing pass ended (see [`refresh_if_older_than`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PricingPass {
    /// The installed snapshot is younger than the requested age; nothing fetched.
    Fresh,
    /// A new snapshot was fetched, validated and installed.
    Refreshed,
    /// Deliberately not fetched (sovereign mode / egress refused).
    Skipped,
    /// The fetch failed; the current table is unchanged.
    Failed(String),
}

/// Run the pricing fetch once now unless the installed snapshot is younger than
/// `max_age`. Used by the model-discovery pass so that newly discovered model
/// ids can be priced in the same pass. Same fetch, same egress guard, same
/// validation as the weekly loop; the weekly loop keeps its own pacing.
/// `Duration::ZERO` forces a fetch.
pub async fn refresh_if_older_than(max_age: Duration) -> PricingPass {
    let age = pricing_status().as_ref().and_then(cache_age);
    if age.is_some_and(|a| a < max_age) {
        return PricingPass::Fresh;
    }
    match fetch_and_install().await {
        Ok(true) => PricingPass::Refreshed,
        Ok(false) => PricingPass::Skipped,
        Err(e) => PricingPass::Failed(e),
    }
}

/// Boot-time staleness check, then a fetch ~[`BOOT_DELAY`] after start if the
/// cached copy is missing or a week old, then one a week. A failed fetch is
/// retried after [`RETRY_AFTER_FAILURE`]; a skipped one (sovereign) is not
/// retried until the next interval.
pub fn spawn() {
    tokio::spawn(async move {
        log_pricing_status("boot");
        tokio::time::sleep(BOOT_DELAY).await;
        loop {
            let wait = delay_until_next_fetch(pricing_status().as_ref().and_then(cache_age));
            if !wait.is_zero() {
                tokio::time::sleep(wait).await;
            }
            let next = match fetch_and_install().await {
                Ok(true) => REFRESH_INTERVAL,
                Ok(false) => {
                    log_pricing_status("refresh skipped (sovereign mode or egress refused)");
                    REFRESH_INTERVAL
                }
                Err(e) => {
                    tracing::warn!(
                        target: "pricing_refresh",
                        "price refresh failed, keeping the current table: {e}"
                    );
                    log_pricing_status("after failed refresh");
                    RETRY_AFTER_FAILURE
                }
            };
            tokio::time::sleep(next).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use permagent::providers::canonical::PricingSource;

    fn status(
        source: PricingSource,
        fetched_at: Option<&str>,
        newest: Option<&str>,
    ) -> PricingStatus {
        PricingStatus {
            source,
            fetched_at: fetched_at.map(str::to_string),
            newest_last_updated: newest.map(str::to_string),
        }
    }

    #[test]
    fn response_parser_hashes_exact_payload_bytes_without_network() {
        let bytes = br#"{
          "provider": {"models": {"model": {"name": "Example"}}}
        }
        "#;
        let (json, hash) = parse_snapshot_body(bytes).unwrap();
        assert_eq!(json["provider"]["models"]["model"]["name"], "Example");
        assert_eq!(hash, hex::encode(Sha256::digest(bytes)));
        assert_ne!(
            hash,
            hex::encode(Sha256::digest(serde_json::to_vec(&json).unwrap()))
        );
        assert!(parse_snapshot_body(b"not json").is_err());
    }

    #[test]
    fn no_cache_or_a_week_old_cache_fetches_now() {
        assert_eq!(delay_until_next_fetch(None), Duration::ZERO);
        assert_eq!(
            delay_until_next_fetch(Some(REFRESH_INTERVAL)),
            Duration::ZERO
        );
        assert_eq!(
            delay_until_next_fetch(Some(REFRESH_INTERVAL + Duration::from_secs(1))),
            Duration::ZERO
        );
    }

    /// Restarting the daemon daily must not refetch daily.
    #[test]
    fn a_recent_cache_waits_out_the_rest_of_the_interval() {
        let age = Duration::from_secs(2 * 24 * 60 * 60);
        assert_eq!(
            delay_until_next_fetch(Some(age)),
            Duration::from_secs(5 * 24 * 60 * 60)
        );
    }

    #[test]
    fn staleness_trips_past_thirty_days() {
        let today = NaiveDate::from_ymd_opt(2026, 10, 2).unwrap();

        let old = status(PricingSource::Bundled, None, Some("2026-08-24"));
        let (stale, line) = staleness_report(&old, today);
        assert!(stale);
        assert!(line.contains("pricing_source=bundled"), "{line}");
        assert!(line.contains("pricing_age=39 days"), "{line}");

        let fresh = status(
            PricingSource::Cached,
            Some("2026-09-30T10:00:00+00:00"),
            Some("2026-08-24"),
        );
        let (stale, line) = staleness_report(&fresh, today);
        assert!(!stale, "{line}");
        assert!(line.contains("pricing_age=2 days"), "{line}");
    }
}
