mod cost;
mod model;
mod name_builder;
pub mod published_prices;
mod registry;

pub use cost::{cache_hit_rate_of, cache_savings_of, cost_breakdown, cost_of, CostBreakdown};
pub use model::{CanonicalModel, Limit, Modalities, Modality, Pricing};
pub use name_builder::{
    canonical_name, infer_provider_from_model, map_provider_name, map_to_canonical_model,
    strip_version_suffix,
};
pub use registry::CanonicalModelRegistry;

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
    let registry = CanonicalModelRegistry::bundled().ok()?;

    // map_to_canonical_model returns the canonical ID (provider/model)
    // Parse it to get provider and model parts for registry lookup
    let Some((canonical_id, mut found)) = map_to_canonical_model(provider, model, registry)
        .and_then(|id| {
            let (p, m) = id.split_once('/')?;
            let row = registry.get(p, m).cloned()?;
            Some((id, row))
        })
    else {
        // 2026-11-06 (QA flow-tests Area 1/4, F5): no registry row at all.
        // Synthesize one from the hand-kept tables when they carry both a
        // price and limits, so `/config/canonical-model-info`, `ModelConfig`
        // limits and the paid reservation all see the model `maybe_get_pricing`
        // already priced (`custom_deepseek/deepseek-v4-flash`,
        // `anthropic/claude-haiku-5-5`). A registry row always wins.
        return synthesize_from_published(provider, model);
    };
    let (canon_provider, canon_model) = canonical_id.split_once('/')?;

    // Backfill from the hand-maintained table ONLY when the generated one has
    // no price. A regenerated registry always wins; see `published_prices` for
    // why an unpriced-but-billable model is a spend-gate failure, not a
    // cosmetic gap.
    if found.cost.input.is_none() || found.cost.output.is_none() {
        if let Some(published) = published_prices::published_pricing(canon_provider, canon_model) {
            found.cost = published;
        }
    }
    // ...and a row the generated table gets WRONG is replaced outright. The
    // backfill above cannot do this: a wrong price is present, not missing.
    if let Some(corrected) = published_prices::corrected_pricing(canon_provider, canon_model) {
        found.cost = corrected;
    }
    Some(found)
}

/// The hand-kept `(provider, model)` spellings to try for a pair: the
/// configured provider id and the provider the model NAME implies (a wrapper
/// such as `custom_deepseek` serves someone else's models), each with and
/// without the version suffix — the candidates `maybe_get_pricing` tries.
fn published_candidates(provider: &str, model: &str) -> Vec<(String, String)> {
    let bare = strip_version_suffix(model);
    let providers = [
        Some(map_provider_name(provider).to_string()),
        infer_provider_from_model(&bare).map(str::to_string),
    ];
    let mut out = Vec::new();
    for candidate_provider in providers.into_iter().flatten() {
        for name in [bare.as_str(), model] {
            out.push((candidate_provider.clone(), name.to_string()));
        }
    }
    out
}

/// A full [`CanonicalModel`] for a pair the registry has no row for, built
/// from [`published_prices`] — only when that table records BOTH a price and
/// limits, so a synthesized row can never be unpriced or unbounded.
fn synthesize_from_published(provider: &str, model: &str) -> Option<CanonicalModel> {
    published_candidates(provider, model)
        .into_iter()
        .find_map(|(p, m)| {
            let cost = published_prices::published_pricing(&p, &m)?;
            let (context, output) = published_prices::published_limits(&p, &m)?;
            Some(CanonicalModel {
                id: format!("{p}/{m}"),
                name: m,
                family: None,
                attachment: None,
                reasoning: None,
                tool_call: true,
                temperature: None,
                knowledge: None,
                release_date: None,
                last_updated: None,
                modalities: Modalities {
                    input: vec![Modality::Text],
                    output: vec![Modality::Text],
                },
                open_weights: None,
                cost,
                limit: Limit {
                    context,
                    output: Some(output),
                },
            })
        })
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
    let registry = CanonicalModelRegistry::bundled().ok()?;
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
    let registry = CanonicalModelRegistry::bundled().ok()?;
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
    if let Some(m) = maybe_get_canonical_model(provider, model) {
        if m.cost.input.is_some() && m.cost.output.is_some() {
            return Some(m.cost);
        }
    }
    // The configured provider id is often a wrapper around someone else's models
    // ("custom_deepseek" serving "deepseek-v4-flash"), so try the id as given AND
    // the provider the model NAME implies — the same inference the canonical
    // mapper uses when a direct registry lookup misses.
    let bare = strip_version_suffix(model);
    let candidates = [
        Some(map_provider_name(provider)),
        infer_provider_from_model(&bare),
    ];
    for candidate_provider in candidates.into_iter().flatten() {
        for name in [bare.as_str(), model] {
            if let Some(p) = published_prices::published_pricing(candidate_provider, name) {
                return Some(p);
            }
        }
    }
    None
}
