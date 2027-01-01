//! Every model this install can be pointed at must resolve to a price.
//!
//! An unpriced model does not fail loudly. `agents::reply_parts` records the
//! call at $0.00 with `is_estimated = 1`, or at the provider's worst-case rate,
//! and the figure looks like any other. That is how 211 calls went uncounted on
//! 2026-08-24, and how the Claude 5.5 and GPT-5.6 models ran for weeks with no
//! row. A model gets added to a tier list, a router default or the knowledge
//! base long before anyone checks the pricing table, so the check lives here:
//! add a model to any of those lists without a price and this fails.
//!
//! Lookup is the one the ledger uses, `maybe_get_pricing`: registry row, then
//! the hand-kept corrections and published tables.

use permagent::cost_router::{cheap, plan_reservation_bound, KNOWN_MODELS};
use permagent::model::ModelConfig;
use permagent::providers::canonical::published_prices::published_pricing_upper_bound;
use permagent::providers::canonical::{maybe_get_canonical_model, maybe_get_pricing, Pricing};
use permagent::session::CostTier;
use permagent_eval::Tier;

fn is_priced(p: &Pricing) -> bool {
    p.input.is_some() && p.output.is_some()
}

/// Models the router knowledge base lists but no vendor page or registry row
/// prices: today only the bare alias `gpt-5.6-mini` (OpenAI's page, read
/// 2026-10-02, lists Sol, Terra and Luna). It stays in the KB because
/// recommender fixtures name it; it bills at the provider's worst case until
/// someone maps it to a real model. Remove an entry here the moment it is
/// priced or dropped from the KB — `unpriced_allowlist_entries_are_still_unpriced`
/// fails otherwise.
const KB_ALIASES_WITHOUT_A_PRICE: &[(&str, &str)] = &[("openai", "gpt-5.6-mini")];

fn resolved_pricing(provider: &str, model: &str) -> Option<Pricing> {
    maybe_get_pricing(provider, model)
        .filter(is_priced)
        .or_else(|| published_pricing_upper_bound(provider, model).filter(is_priced))
}

#[test]
fn every_builtin_eval_tier_model_is_priced() {
    let mut unpriced = Vec::new();
    for name in Tier::builtin_names() {
        let tier = Tier::builtin(name).unwrap_or_else(|| panic!("builtin tier {name} must exist"));
        // A tier with no key env is a local model (Ollama / split): free by construction.
        if tier.required_key_env.is_some()
            && resolved_pricing(&tier.provider, &tier.model).is_none()
        {
            unpriced.push(format!("tier {name}: {}/{}", tier.provider, tier.model));
        }
        // Cloud workers and escalation workers are priced the same way; the
        // local ones the mixed tiers use are not.
        for (provider, model) in [
            (&tier.worker_provider, &tier.worker_model),
            (
                &tier.escalation_worker_provider,
                &tier.escalation_worker_model,
            ),
        ] {
            if let (Some(provider), Some(model)) = (provider, model) {
                if provider != "ollama" && resolved_pricing(provider, model).is_none() {
                    unpriced.push(format!("tier {name} worker: {provider}/{model}"));
                }
            }
        }
    }
    assert!(
        unpriced.is_empty(),
        "these eval tiers name a model with no price, so their $/solved figures \
         would be built on the worst-case rate or on zero — add a published_prices \
         row (or fix the registry):\n  {}",
        unpriced.join("\n  ")
    );
}

#[test]
fn the_cheap_cloud_ladder_defaults_are_priced() {
    let pairs = [
        (cheap::PROVIDER_MINIMAX, cheap::DEFAULT_MINIMAX_MODEL),
        (cheap::PROVIDER_MOONSHOT, cheap::DEFAULT_KIMI_MODEL),
        (cheap::DEFAULT_ANCHOR_PROVIDER, cheap::DEFAULT_ANCHOR_MODEL),
    ];
    let unpriced: Vec<String> = pairs
        .iter()
        .filter(|(p, m)| !maybe_get_pricing(p, m).is_some_and(|p| is_priced(&p)))
        .map(|(p, m)| format!("{p}/{m}"))
        .collect();
    assert!(
        unpriced.is_empty(),
        "cheap-cloud defaults with no price: {unpriced:?}"
    );
}

#[test]
fn every_priced_knowledge_base_row_resolves_and_agrees_with_the_pipeline() {
    let mut unpriced = Vec::new();
    let mut disagree = Vec::new();
    for row in KNOWN_MODELS.iter().filter(|r| !r.is_local) {
        if KB_ALIASES_WITHOUT_A_PRICE
            .iter()
            .any(|(p, m)| *p == row.provider && *m == row.model)
        {
            continue;
        }
        match resolved_pricing(row.provider, row.model) {
            Some(p) => {
                let (input, output) = (p.input.unwrap(), p.output.unwrap());
                if (input - row.input_usd_per_mtok).abs() > 1e-9
                    || (output - row.output_usd_per_mtok).abs() > 1e-9
                {
                    disagree.push(format!(
                        "{}/{}: KB {}/{} vs billed {input}/{output}",
                        row.provider, row.model, row.input_usd_per_mtok, row.output_usd_per_mtok
                    ));
                }
            }
            _ => unpriced.push(format!("{}/{}", row.provider, row.model)),
        }
    }
    assert!(
        unpriced.is_empty(),
        "knowledge-base models the pricing pipeline cannot price:\n  {}",
        unpriced.join("\n  ")
    );
    assert!(
        disagree.is_empty(),
        "the knowledge base's literal prices have drifted from what the ledger bills \
         (the KB feeds reservation bounds and ranking):\n  {}",
        disagree.join("\n  ")
    );
}

#[test]
fn unpriced_allowlist_entries_are_still_unpriced() {
    for (provider, model) in KB_ALIASES_WITHOUT_A_PRICE {
        assert!(
            KNOWN_MODELS
                .iter()
                .any(|r| r.provider == *provider && r.model == *model),
            "{provider}/{model} left the knowledge base — drop it from the allowlist"
        );
        assert!(
            !maybe_get_pricing(provider, model).is_some_and(|p| is_priced(&p)),
            "{provider}/{model} is priced now — drop it from the allowlist so the check covers it"
        );
    }
}

/// Every metered (provider, model) pair this install can be pointed at: the
/// built-in eval tiers (and their cloud workers), the cheap-cloud defaults and
/// the knowledge base. Local models and the allowlisted alias are left out.
fn paid_pairs() -> Vec<(String, String)> {
    let mut pairs: Vec<(String, String)> = Vec::new();
    for name in Tier::builtin_names() {
        let tier = Tier::builtin(name).unwrap();
        if tier.required_key_env.is_some() {
            pairs.push((tier.provider.clone(), tier.model.clone()));
        }
        for (p, m) in [
            (&tier.worker_provider, &tier.worker_model),
            (
                &tier.escalation_worker_provider,
                &tier.escalation_worker_model,
            ),
        ] {
            if let (Some(p), Some(m)) = (p, m) {
                if p != "ollama" {
                    pairs.push((p.clone(), m.clone()));
                }
            }
        }
    }
    for (p, m) in [
        (cheap::PROVIDER_MINIMAX, cheap::DEFAULT_MINIMAX_MODEL),
        (cheap::PROVIDER_MOONSHOT, cheap::DEFAULT_KIMI_MODEL),
        (cheap::DEFAULT_ANCHOR_PROVIDER, cheap::DEFAULT_ANCHOR_MODEL),
    ] {
        pairs.push((p.to_string(), m.to_string()));
    }
    for row in KNOWN_MODELS.iter().filter(|r| !r.is_local) {
        if !KB_ALIASES_WITHOUT_A_PRICE
            .iter()
            .any(|(p, m)| *p == row.provider && *m == row.model)
        {
            pairs.push((row.provider.to_string(), row.model.to_string()));
        }
    }
    pairs.sort();
    pairs.dedup();
    pairs
}

/// A price is not enough to make a call. The paid-call reservation fails
/// closed when the model's output limit is unknown ("maximum output tokens are
/// required for a paid reservation"), and the limits come from the canonical
/// model, not from the price lookup. A name upstream dropped from the registry
/// once kept its price and lost its limits, and every paid call on it was
/// refused at the gate (benchmark b25: 59 of 59 tasks in one second). This is
/// the check that would have caught it: for every metered model, the canonical
/// model exists with limits, a `ModelConfig` picks them up, and a paid
/// reservation can actually be planned.
#[test]
fn every_metered_model_has_limits_and_can_be_reserved() {
    let mut failures = Vec::new();
    for (provider, model) in paid_pairs() {
        let label = format!("{provider}/{model}");

        // (a) the canonical model, with real limits.
        match maybe_get_canonical_model(&provider, &model) {
            Some(m) if m.limit.context > 0 && m.limit.output.is_some_and(|o| o > 0) => {}
            Some(m) => {
                failures.push(format!("{label}: canonical limits unusable: {:?}", m.limit));
                continue;
            }
            None => {
                failures.push(format!("{label}: no canonical model at all"));
                continue;
            }
        }

        // (b) a ModelConfig built the way providers build one carries them.
        let config = match ModelConfig::new(&model) {
            Ok(c) => c.with_canonical_limits(&provider),
            Err(e) => {
                failures.push(format!("{label}: ModelConfig::new failed: {e}"));
                continue;
            }
        };
        if config.context_limit.is_none() || config.max_tokens.is_none() {
            failures.push(format!(
                "{label}: ModelConfig has context_limit={:?} max_tokens={:?}",
                config.context_limit, config.max_tokens
            ));
            continue;
        }

        // (c) a paid reservation can be planned.
        match plan_reservation_bound(&provider, &model, CostTier::PaidApi, &config, 1) {
            Ok(Some(_)) => {}
            other => failures.push(format!("{label}: no paid reservation bound: {other:?}")),
        }
    }
    assert!(
        failures.is_empty(),
        "these models are priced but could not be authorized for a paid call:\n  {}",
        failures.join("\n  ")
    );
}

/// Test binaries and examples never act on real machine state (launchd,
/// LaunchAgent plists, the user's trading bot): see
/// `permagent::config::base::real_side_effects_forbidden`.
#[ctor::ctor(unsafe)]
fn forbid_real_side_effects_in_this_binary() {
    permagent::config::base::forbid_real_side_effects();
}
