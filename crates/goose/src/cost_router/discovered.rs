//! The one place the router asks "which models does this provider serve".
//!
//! Three sources feed it, in this order: what the provider's own API reported
//! (the stored inventory, see [`crate::providers::inventory`]), the declarative
//! provider's static `models[]`, and the knowledge base
//! ([`super::knowledge::KNOWN_MODELS`]). [`available_models`] is their
//! de-duplicated union; the cheap ladder and the recommender both read it, so a
//! newly released model reaches routing without a code change.
//!
//! The inventory lives in SQLite behind an async API, while the router's
//! entry points are synchronous. The bridge is a small in-process cache of the
//! last stored discovery: [`warm_cache`] reads the store into it (the daemon's
//! config routes and the async recommender call it), and the sync readers use
//! whatever was loaded. An empty cache is a valid state, and then the answer is
//! exactly the declarative-plus-knowledge-base list the router used before.
//!
//! This module only ranks nothing and prices nothing: unpriced discovered
//! models are returned like any other, and the cheap ladder drops them because
//! it ranks by price ([`super::cheap::reference_cost_for`]).

use crate::providers::inventory::DiscoveredModel;
use std::collections::BTreeMap;
use std::sync::{LazyLock, RwLock};

static CACHE: LazyLock<RwLock<BTreeMap<String, Vec<DiscoveredModel>>>> =
    LazyLock::new(|| RwLock::new(BTreeMap::new()));

/// Replace the cached discovery (the whole map: providers no longer present are
/// dropped).
pub fn set_cache(discovered: BTreeMap<String, Vec<DiscoveredModel>>) {
    if let Ok(mut guard) = CACHE.write() {
        let changed = *guard != discovered;
        *guard = discovered;
        drop(guard);
        if changed {
            // Model additions/removals and metadata changes alter both the
            // role shortlist and the inventory-backed candidate gates.
            super::invalidate_derived_role_map();
        }
    }
}

/// Load the stored inventory into the cache. Never fails: an unreadable store
/// leaves the cache empty.
pub async fn warm_cache() {
    set_cache(crate::providers::inventory::all_discovered().await);
    // Refresh the shadow model inventory too, but only in a process that
    // already built one (the daemon). A CLI run never pays for the registry
    // walk or its configuration reads.
    if super::inventory::has_been_built() {
        super::inventory::rebuild_inventory().await;
    }
}

/// The cached discovered models for a provider (empty when none were loaded).
pub fn discovered_cached(provider: &str) -> Vec<DiscoveredModel> {
    CACHE
        .read()
        .ok()
        .and_then(|guard| guard.get(provider).cloned())
        .unwrap_or_default()
}

/// Discovered model ids the pricing table cannot price. Useful to a recommender
/// that wants to list them separately.
pub fn unpriced_discovered(provider: &str) -> Vec<String> {
    discovered_cached(provider)
        .into_iter()
        .filter(|m| !m.priced)
        .map(|m| m.id)
        .collect()
}

/// Pure union of the three id sources: discovered first, then declarative, then
/// knowledge base, de-duplicated by exact id with first occurrence kept.
pub fn merge_model_ids(
    discovered: &[String],
    declarative: &[String],
    known: &[String],
) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for id in discovered.iter().chain(declarative).chain(known) {
        let id = id.trim();
        if !id.is_empty() && !out.iter().any(|existing| existing == id) {
            out.push(id.to_string());
        }
    }
    out
}

/// Every model id the router may consider for `provider`: discovered ∪
/// declarative `models[]` ∪ knowledge-base rows (non-local).
pub fn available_models(provider: &str) -> Vec<String> {
    use crate::config::declarative_providers::all_declarative_provider_configs;

    let declarative: Vec<String> = all_declarative_provider_configs()
        .into_iter()
        .filter(|c| c.name == provider)
        .flat_map(|c| c.models.into_iter().map(|m| m.name))
        .collect();
    available_models_with(provider, &declarative)
}

/// [`available_models`] for a caller that already holds the provider's
/// declarative model ids (avoids re-reading every provider config per call).
pub fn available_models_with(provider: &str, declarative: &[String]) -> Vec<String> {
    let discovered: Vec<String> = discovered_cached(provider)
        .into_iter()
        .map(|m| m.id)
        .collect();
    let known: Vec<String> = super::knowledge::KNOWN_MODELS
        .iter()
        .filter(|m| m.provider == provider && !m.is_local)
        .map(|m| m.model.to_string())
        .collect();
    merge_model_ids(&discovered, declarative, &known)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn merge_unions_and_dedupes_keeping_discovered_first() {
        let merged = merge_model_ids(
            &ids(&["new-1", "shared"]),
            &ids(&["shared", "decl-1"]),
            &ids(&["decl-1", "kb-1"]),
        );
        assert_eq!(merged, ids(&["new-1", "shared", "decl-1", "kb-1"]));
    }

    #[test]
    fn merge_skips_blank_ids_and_tolerates_empty_sources() {
        assert!(merge_model_ids(&[], &[], &[]).is_empty());
        assert_eq!(
            merge_model_ids(&ids(&["  ", "a"]), &[], &ids(&["a"])),
            ids(&["a"])
        );
    }

    #[test]
    fn available_models_for_unknown_provider_is_empty() {
        assert!(available_models("no-such-provider-id").is_empty());
    }

    #[test]
    #[serial_test::serial(routing_env)]
    fn replacing_discovered_roster_invalidates_both_routing_caches() {
        struct RestoreDiscoveredCache(BTreeMap<String, Vec<DiscoveredModel>>);
        impl Drop for RestoreDiscoveredCache {
            fn drop(&mut self) {
                if let Ok(mut guard) = CACHE.write() {
                    *guard = self.0.clone();
                }
            }
        }
        let _restore_discovery = RestoreDiscoveredCache(
            CACHE.read().map(|guard| guard.clone()).unwrap_or_default(),
        );
        let _restore = crate::cost_router::derived::RoutingCacheTestGuard::new();
        use chrono::Utc;

        let old = BTreeMap::from([(
            "fixture-provider".to_string(),
            vec![DiscoveredModel {
                id: "old-model".to_string(),
                context_limit: Some(8192),
                recommended: false,
                priced: true,
                first_seen: Some(Utc::now()),
                last_seen: Some(Utc::now()),
            }],
        )]);
        set_cache(old.clone());
        crate::cost_router::derived::seed_caches_for_test();
        assert!(crate::cost_router::derived::caches_populated_for_test());
        crate::cost_router::inventory::replace_snapshot_for_test(Some(std::sync::Arc::new(
            crate::cost_router::inventory::build_snapshot(
                crate::cost_router::inventory::InventoryInputs::default(),
                &|_, _| None,
            ),
        )));
        set_cache(old.clone());
        assert!(
            crate::cost_router::derived::caches_populated_for_test(),
            "an unchanged stored roster is not an invalidation"
        );
        assert!(crate::cost_router::inventory::current_snapshot().is_some());

        let added = BTreeMap::from([(
            "fixture-provider".to_string(),
            vec![DiscoveredModel {
                id: "new-model".to_string(),
                context_limit: Some(16384),
                recommended: true,
                priced: true,
                first_seen: Some(Utc::now()),
                last_seen: Some(Utc::now()),
            }],
        )]);
        set_cache(added);
        assert!(
            !crate::cost_router::derived::caches_populated_for_test(),
            "a roster replacement must drop the role and directory caches"
        );
        assert!(crate::cost_router::inventory::current_snapshot().is_none());

        crate::cost_router::derived::seed_caches_for_test();
        crate::cost_router::inventory::replace_snapshot_for_test(Some(std::sync::Arc::new(
            crate::cost_router::inventory::build_snapshot(
                crate::cost_router::inventory::InventoryInputs::default(),
                &|_, _| None,
            ),
        )));
        set_cache(BTreeMap::new());
        assert!(
            !crate::cost_router::derived::caches_populated_for_test(),
            "removing a provider's discovered roster must invalidate too"
        );
        assert!(crate::cost_router::inventory::current_snapshot().is_none());
    }
}
