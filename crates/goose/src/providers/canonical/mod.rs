mod convert;
mod cost;
mod model;
mod name_builder;
pub mod published_prices;
mod registry;

pub use convert::{
    normalize_provider_name, process_model, registry_from_models_dev, ModelsDevConversion,
    MODELS_DEV_API_URL,
};
pub use cost::{cache_hit_rate_of, cache_savings_of, cost_breakdown, cost_of, CostBreakdown};
pub use model::{CanonicalModel, Limit, Modalities, Modality, Pricing};
pub use name_builder::{
    canonical_name, infer_provider_from_model, map_provider_name, map_to_canonical_model,
    strip_version_suffix,
};
pub use registry::{
    catalog_snapshot_manifest, current as current_registry, install_snapshot,
    install_snapshot_with_source_hash, pricing_cache_dir, pricing_status,
    reload_current as reload_current_registry, validate_models, CanonicalModelRegistry,
    CatalogFieldChange, CatalogSnapshotManifest, PricingSource, PricingStatus, STALE_AFTER_DAYS,
};

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ModelMapping {
    pub provider_model: String,
    pub canonical_model: String,
}

impl ModelMapping {
    pub fn new(provider_model: impl Into<String>, canonical_model: impl Into<String>) -> Self {
        Self {
            provider_model: provider_model.into(),
            canonical_model: canonical_model.into(),
        }
    }
}

/// Return recommended model names for a provider using only the bundled canonical registry.
///
/// This avoids network calls by looking up all known models for the provider,
/// filtering to text-input + tool-calling models, and sorting by release date.
/// The returned names are the canonical short names (e.g. "claude-3.5-sonnet").
///
/// TODO: This trades speed for correctness — the canonical registry may not perfectly
/// match what the provider API returns (new models not yet in the registry, deprecated
/// models still listed, or locally-installed models for providers like Ollama). Consider
/// whether to reconcile with a live API call in the background.
pub fn recommended_models_from_registry(provider: &str) -> Vec<String> {
    let registry = match CanonicalModelRegistry::bundled() {
        Ok(r) => r,
        Err(_) => return vec![],
    };

    let registry_provider = map_provider_name(provider);
    let all = registry.get_all_models_for_provider(registry_provider);

    let mut models_with_dates: Vec<(String, Option<String>)> = all
        .iter()
        .filter(|m| m.modalities.input.contains(&Modality::Text) && m.tool_call)
        .filter_map(|m| {
            let (_, name) = m.id.split_once('/')?;
            Some((name.to_string(), m.release_date.clone()))
        })
        .collect();

    models_with_dates.sort_by(|a, b| match (&a.1, &b.1) {
        (Some(date_a), Some(date_b)) => date_b.cmp(date_a),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => a.0.cmp(&b.0),
    });

    models_with_dates
        .into_iter()
        .map(|(name, _)| name)
        .collect()
}

pub fn maybe_get_canonical_model(provider: &str, model: &str) -> Option<CanonicalModel> {
    // The refreshed table when there is a usable one, else the bundled one —
    // see `registry::current`.
    let registry = current_registry().ok()?;

    // map_to_canonical_model returns the canonical ID (provider/model)
    // Parse it to get provider and model parts for registry lookup
    let found = map_to_canonical_model(provider, model, &registry)
        .and_then(|id| {
            let (p, m) = id.split_once('/')?;
            let row = registry.get(p, m).cloned()?;
            Some((p.to_string(), m.to_string(), row))
        })
        .map(|(p, m, row)| apply_published_prices(&p, &m, row));
    // Registry wins when it has the row. Only a name upstream has no row for
    // falls back to the hand-kept table, as a whole synthesized row — price AND
    // limits — because the reservation, `ModelConfig` and the context display
    // all read the shape from here, not only the price.
    match found {
        Some(row) if row.cost.input.is_some() && row.cost.output.is_some() => Some(row),
        // A row with no price (e.g. a registry entry for a model upstream lists
        // without rates) is priced from the hand-kept table, even when that
        // table files it under a different provider spelling than the row.
        Some(mut row) => {
            if let Some(p) = published_row_for(provider, model) {
                row.cost = p.pricing;
            }
            Some(row)
        }
        None => published_row_for(provider, model).map(synthesize_from_published),
    }
}

/// The hand-kept row for a provider/model the registry has no row for, trying
/// the configured provider id and the one the model NAME implies (a wrapper
/// like `custom_deepseek` serves someone else's models), with and without the
/// version suffix — the same candidates `maybe_get_pricing` always tried.
fn published_row_for(provider: &str, model: &str) -> Option<&'static published_prices::Published> {
    let bare = strip_version_suffix(model);
    let candidates = [
        Some(map_provider_name(provider)),
        infer_provider_from_model(&bare),
    ];
    for candidate_provider in candidates.into_iter().flatten() {
        for name in [bare.as_str(), model] {
            if let Some(p) = published_prices::published_model(candidate_provider, name) {
                return Some(p);
            }
        }
    }
    None
}

/// A full [`CanonicalModel`] for a hand-kept row: id `<provider>/<model>`, its
/// price and limits, text-only modalities, `last_updated` = the day it was read.
fn synthesize_from_published(p: &published_prices::Published) -> CanonicalModel {
    CanonicalModel {
        id: format!("{}/{}", p.provider, p.model),
        name: p.model.to_string(),
        family: None,
        attachment: None,
        reasoning: Some(p.reasoning),
        tool_call: true,
        temperature: None,
        knowledge: None,
        release_date: None,
        last_updated: Some(p.read_on.to_string()),
        modalities: Modalities {
            input: vec![Modality::Text],
            output: vec![Modality::Text],
        },
        open_weights: None,
        cost: p.pricing,
        limit: Limit {
            context: p.context,
            output: Some(p.output),
        },
    }
}

/// Layer the hand-maintained tables over a registry row.
///
/// Backfill from [`published_prices`] ONLY when the generated table has no
/// price. A regenerated registry always wins; see `published_prices` for why an
/// unpriced-but-billable model is a spend-gate failure, not a cosmetic gap.
/// ...and a row the generated table gets WRONG is replaced outright, unless the
/// registry's number has changed since the correction was written against it. The backfill
/// cannot do this: a wrong price is present, not missing.
fn apply_published_prices(
    canon_provider: &str,
    canon_model: &str,
    mut found: CanonicalModel,
) -> CanonicalModel {
    // The correction is judged against what the registry actually said, so it
    // is looked up before any backfill changes the row's cost.
    let registry_cost = found.cost;
    if found.cost.input.is_none() || found.cost.output.is_none() {
        if let Some(published) = published_prices::published_pricing(canon_provider, canon_model) {
            found.cost = published;
        }
    }
    if let Some(corrected) =
        published_prices::correction_for_row(canon_provider, canon_model, &registry_cost)
    {
        found.cost = corrected;
    }
    found
}

/// The most expensive price the registry knows for this provider — the rate an
/// UNPRICED model is billed at so it still counts against the spend cap.
///
/// ## Why the worst case, and not zero
///
/// Before 2026-08-24, a chargeable call whose model had no price recorded
/// `cost_usd = 0.0` with `is_estimated = 1`, and nothing downstream read that
/// flag. The budget ceilings in [`crate::cost_router::budget`] therefore summed
/// 211 real calls as $0.00 and could never fire. Adding a price for each newly
/// selectable model closes today's hole; it does not close tomorrow's, because
/// the generated table always lags what is selectable.
///
/// So an unknown price must fail CLOSED. Billing it at the priciest model the
/// provider is known to offer means an unmeasurable call can only ever cause the
/// cap to fire EARLY, never late. Firing early is a question the user can
/// answer; a ceiling that silently never fires is not.
///
/// `None` only when the registry knows nothing priced for this provider at all
/// — see [`worst_case_pricing`], which then widens to the whole registry.
pub fn provider_worst_case_pricing(provider: &str) -> Option<Pricing> {
    let registry = current_registry().ok()?;
    let registry_provider = map_provider_name(provider);
    worst_of(
        registry
            .get_all_models_for_provider(registry_provider)
            .into_iter()
            .map(|m| m.cost),
    )
}

/// The rate to bill an unpriced chargeable call at: the provider's own worst
/// case, else the worst case anywhere in the registry.
///
/// The second fallback matters for a wrapper provider id the registry has never
/// heard of (`custom_deepseek` was exactly this). Falling back to "the most
/// expensive model we know of anywhere" is deliberately pessimistic: it is the
/// only assumption that cannot let real spend slip under a ceiling.
pub fn worst_case_pricing(provider: &str) -> Option<Pricing> {
    if let Some(p) = provider_worst_case_pricing(provider) {
        return Some(p);
    }
    let registry = current_registry().ok()?;
    worst_of(registry.all_models().into_iter().map(|m| m.cost))
}

/// Pick the priciest `Pricing` from an iterator, ranked by output rate then
/// input rate (output dominates real spend). Rows with no input OR no output
/// price are skipped — an unpriced row cannot be a worst case.
fn worst_of(pricings: impl Iterator<Item = Pricing>) -> Option<Pricing> {
    pricings
        .filter(|p| p.input.is_some() && p.output.is_some())
        .max_by(|a, b| {
            let key = |p: &Pricing| (p.output.unwrap_or(0.0), p.input.unwrap_or(0.0));
            let (ao, ai) = key(a);
            let (bo, bi) = key(b);
            ao.total_cmp(&bo).then(ai.total_cmp(&bi))
        })
}

/// Resolve a price for a provider/model pair even when the generated registry
/// has no ROW for it at all — the case that wrote 211 zero-cost ledger entries
/// on 2026-08-24. Falls back to the hand-maintained published table keyed by the
/// canonical provider inferred from the model name.
pub fn maybe_get_pricing(provider: &str, model: &str) -> Option<Pricing> {
    // A custom provider wrapping a first-party engine prices as that vendor.
    let identity = published_prices::pricing_provider_identity(provider);
    let provider = identity.as_ref();
    // Tier and cache TTL are not represented by this flat-rate API. Even a
    // refreshed catalog's low tier must not masquerade as exact settlement.
    if published_prices::published_pricing_upper_bound(provider, model).is_some() {
        return None;
    }
    // Any other route to Haiku 5.5 (`-latest`, dated ids, `anthropic/...`,
    // Vertex, Bedrock, a proxy) would otherwise resolve to the catalog row's
    // short-tier rates and settle as exact. It stays unpriced here, so it is
    // reserved and settled at an upper bound and marked estimated.
    if published_prices::resolves_to_haiku_55(provider, model) {
        return None;
    }
    let canonical_pricing = maybe_get_canonical_model(provider, model).map(|m| m.cost);
    resolve_pricing_with_fallback(
        provider,
        model,
        canonical_pricing,
        published_prices::published_pricing,
    )
}

/// Preserve the canonical lookup's published-table fallback, then apply any
/// exact-provider pricing overlay to whichever source resolved the price.
fn resolve_pricing_with_fallback(
    provider: &str,
    model: &str,
    canonical_pricing: Option<Pricing>,
    mut published_lookup: impl FnMut(&str, &str) -> Option<Pricing>,
) -> Option<Pricing> {
    let resolved = canonical_pricing
        .filter(|pricing| pricing.input.is_some() && pricing.output.is_some())
        .or_else(|| {
            // A configured provider id can wrap another vendor's model
            // (`custom_deepseek` serving `deepseek-v4-flash`), so try both the
            // configured provider and the provider implied by the model name.
            let bare = strip_version_suffix(model);
            let candidates = [
                Some(map_provider_name(provider)),
                infer_provider_from_model(&bare),
            ];
            for candidate_provider in candidates.into_iter().flatten() {
                for name in [bare.as_str(), model] {
                    if let Some(pricing) = published_lookup(candidate_provider, name) {
                        return Some(pricing);
                    }
                }
            }
            None
        })?;

    let mut pricing = resolved;
    if let Some(input_rate) = pricing.input {
        if let Some(cache_write_rate) =
            published_prices::openai_cache_write_rate(provider, model, input_rate)
        {
            pricing.cache_write = Some(cache_write_rate);
        }
    }
    Some(pricing)
}

/// Multiplier a vendor's time-of-day schedule puts on the peak-priced cost of a
/// request made at `at` (see [`published_prices::PeakSchedule`]): `1.0` at peak
/// or when the provider publishes no schedule. Resolves the provider the same
/// way [`maybe_get_pricing`] does (the configured id, then the one the model
/// name implies), so a `custom_deepseek` wrapper still finds DeepSeek's.
pub fn offpeak_factor_at(provider: &str, model: &str, at: chrono::DateTime<chrono::Utc>) -> f64 {
    let bare = strip_version_suffix(model);
    let candidates = [
        Some(map_provider_name(provider)),
        infer_provider_from_model(&bare),
    ];
    for candidate in candidates.into_iter().flatten() {
        if let Some(schedule) = published_prices::peak_schedule(candidate) {
            return published_prices::offpeak_factor_for(&schedule, at);
        }
    }
    1.0
}

#[cfg(test)]
mod cache_write_pricing_tests {
    use super::*;

    #[test]
    fn published_price_fallback_survives_unpriced_canonical_row() {
        let unpriced_canonical = Pricing::default();
        let resolved = resolve_pricing_with_fallback(
            "openai",
            "gpt-5.6-sol",
            Some(unpriced_canonical),
            |provider, model| {
                if provider == "openai" && model == "gpt-5.6-sol" {
                    Some(Pricing {
                        input: Some(4.0),
                        output: Some(20.0),
                        cache_read: None,
                        cache_write: None,
                    })
                } else {
                    None
                }
            },
        )
        .expect("published pricing fallback should resolve");

        assert_eq!(resolved.input, Some(4.0));
        assert_eq!(resolved.output, Some(20.0));
        assert_eq!(resolved.cache_write, Some(5.0));
    }
}
