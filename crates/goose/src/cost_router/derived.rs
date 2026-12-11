//! The DERIVED role→model map — the router's default when the user has not
//! hand-configured a role ([`super::role_map`]).
//!
//! ## The ruling (2026-08-18)
//!
//! *"The router should route to the model that is best for the job, whether
//! local or cloud, while being very cost conscious."* When no per-role model is
//! hand-configured, dispatch uses the recommender-derived best-fit map — for
//! each role the cheapest model the user ACTUALLY HAS (keyed cloud provider or
//! installed local model) that clears the role's capability floor
//! ([`WorkflowRole::capability_floor`]) — by DEFAULT. Not cheapest-first-then-
//! climb; best fit under the floor. A hand-configured role always wins
//! ([`super::role_map::resolve_role_model_or_derived`]).
//!
//! ## What can and cannot be in the map
//!
//! - Only models the recommender saw as AVAILABLE ([`AvailableModel`]) —
//!   configured/keyed providers plus the models a local Ollama actually reports
//!   pulled. Never a hardcoded vendor pack: `cheap::default_anchor()` and
//!   `packs::ModelPacks::default()` are not consulted here.
//! - The recommender scores by knowledge-base ROW; an installed Ollama tag such
//!   as `qwen3-coder:30b` resolves to the `qwen3-coder` row as a family estimate.
//!   The map is keyed back to the id the user actually has ([`realize`]) — it
//!   routes to `ollama/qwen3-coder:30b`, never to an untagged id that may not be
//!   pulled — and the provenance records the estimate.
//! - A role whose best available model does NOT clear its floor
//!   ([`RoleRecommendation::floor_met`] == `false`) is NOT derived: dispatch
//!   falls through to the session model, exactly as if nothing were configured.
//!   The router does not knowingly under-fit; the recommender's warning is the
//!   user's cue to add a stronger model or pin the role by hand.
//!
//! ## Provenance
//!
//! Every derived entry carries a [`Provenance`] — floor met, lookup confidence
//! (exact / alias / family estimate), and the blended cost hint — so the goal
//! card's routing receipt can say "derived (floor met, family estimate)" versus
//! "configured", and a reader can see WHY a model was picked.
//!
//! ## Guardrails left untouched
//!
//! Spend caps ([`super::budget`]), `MAX_ESCALATIONS_DEFAULT`,
//! `VERIFY_ESCALATE_AT`, marginal-cost worker ranking, and the interactive main
//! loop's single stable model are not consulted or changed here — the derived
//! map only answers "which model for THIS delegated role"; every other gate is
//! applied by its existing owner.
//!
//! ## Cache
//!
//! Derivation probes the local Ollama daemon (bounded, [`super::recommend::OLLAMA_PROBE_TIMEOUT`])
//! and reads config, so the live map is cached process-wide with a short TTL
//! ([`DERIVED_ROLE_MAP_TTL`]) and invalidated ([`invalidate_derived_role_map`])
//! from the config write paths that change what is available or configured
//! ([`config_key_affects_derived_map`]).

use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use serde::Serialize;

use super::inventory::{
    Availability, CandidateSource, InventorySnapshot, ModelCandidate, ProviderKind,
};
use super::knowledge::{lookup_with_confidence, LookupConfidence};
use super::recommend::{recommend_from_available, AvailableModel, WorkflowRole};
use super::role_map::RoleModel;

/// Why a derived entry was chosen — carried into the routing receipt.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Provenance {
    /// Whether the model clears the role's capability floor by the static KB
    /// heuristic. `true` for every ordinarily-derived entry (an under-floor
    /// role is not derived on the heuristic alone). `false` is possible for
    /// two evidence-overridden picks — Orchestrate's `planner()` and, since
    /// G7 finding F4, any worker role — where a card GRADUATED for that role
    /// is admitted despite failing the KB floor; kept explicit (computed,
    /// never hardcoded) so the receipt states the real situation rather than
    /// implying "floor met" for a pick that only cleared on evidence.
    pub floor_met: bool,
    /// How the model resolved to its knowledge-base row: exact / alias (same
    /// weights) / family estimate (an Ollama-tagged variant scored by its family).
    pub confidence: LookupConfidence,
    /// Blended reference price (input + output per MTok; 0 for local).
    pub cost_hint: f64,
}

impl Provenance {
    /// Short human phrase for the receipt: `floor met, family estimate`.
    pub fn describe(&self) -> String {
        let floor = if self.floor_met {
            "floor met"
        } else {
            "below floor"
        };
        let conf = match self.confidence {
            LookupConfidence::Exact => "exact match",
            LookupConfidence::Alias => "alias match",
            LookupConfidence::FamilyEstimate => "family estimate",
        };
        format!("{floor}, {conf}")
    }
}

/// The derived best-fit map: role → the model the user actually has that best
/// fits it, plus per-role provenance. Empty when the user has no scorable model
/// (dispatch then stays on the session model everywhere).
#[derive(Debug, Clone)]
pub struct DerivedRoleMap {
    pub by_role: HashMap<WorkflowRole, RoleModel>,
    pub provenance: HashMap<WorkflowRole, Provenance>,
    pub derived_at: chrono::DateTime<chrono::Utc>,
    /// Inventory generation used to build the live map. Pure test helpers leave
    /// this unset; dispatch receipts retain it to correlate with Laya.
    pub inventory_snapshot_id: Option<String>,
    /// Host-observed facts for candidates in the exact inventory generation
    /// used by the map, keyed by `provider/model`.
    pub inventory_candidates: HashMap<String, InventoryCandidateProvenance>,
}

#[derive(Debug, Clone, Serialize)]
pub struct InventoryCandidateProvenance {
    pub candidate_id: String,
    pub provider_kind: ProviderKind,
    pub configured: bool,
    pub availability: Availability,
    pub sources: Vec<CandidateSource>,
    pub considered_for_derived_route: bool,
}

impl DerivedRoleMap {
    /// The no-model map: every role falls through to the session model.
    pub fn empty() -> Self {
        Self {
            by_role: HashMap::new(),
            provenance: HashMap::new(),
            derived_at: chrono::Utc::now(),
            inventory_snapshot_id: None,
            inventory_candidates: HashMap::new(),
        }
    }

    /// The derived model and provenance for `role`, if it was derived.
    pub fn get(&self, role: WorkflowRole) -> Option<(&RoleModel, &Provenance)> {
        let rm = self.by_role.get(&role)?;
        let prov = self.provenance.get(&role)?;
        Some((rm, prov))
    }

    pub fn is_empty(&self) -> bool {
        self.by_role.is_empty()
    }
}

/// Map a recommended knowledge-base row (`provider`/`model`) back to an id the
/// user ACTUALLY has. Prefers the exact id, then an alias (same weights), then
/// the first (sorted) family variant — so an installed `qwen3-coder:30b` is what
/// gets routed to, never a bare `qwen3-coder` that may not be pulled. `None`
/// when no available id resolves to that row (defensive: the recommender only
/// recommends from `available`, so this should not happen).
fn realize(
    available: &[AvailableModel],
    provider: &str,
    model: &str,
) -> Option<(String, LookupConfidence)> {
    if available
        .iter()
        .any(|a| a.provider == provider && a.model == model)
    {
        return Some((model.to_string(), LookupConfidence::Exact));
    }
    let rank = |c: LookupConfidence| match c {
        LookupConfidence::Exact => 0u8,
        LookupConfidence::Alias => 1,
        LookupConfidence::FamilyEstimate => 2,
    };
    available
        .iter()
        .filter(|a| a.provider.eq_ignore_ascii_case(provider))
        .filter_map(|a| {
            let (row, conf) = lookup_with_confidence(&a.provider, &a.model)?;
            (row.provider == provider && row.model == model).then(|| (a.model.clone(), conf))
        })
        .min_by(|(am, ac), (bm, bc)| rank(*ac).cmp(&rank(*bc)).then(am.cmp(bm)))
}

/// Pure: derive the best-fit map from the models the user has. Only roles whose
/// recommendation names a concrete model that clears the role's floor are
/// entered; each is keyed to an id actually in `available`.
///
/// `WorkflowRole::Orchestrate` is a special case (the 2026-09-09 "plan on the
/// strongest, work on the cheapest graduated" ruling, `capability_directory`
/// D2): it is NOT picked by [`recommend_from_available`]'s cheapest-that-
/// clears-the-floor family of ranks — it is picked by
/// [`super::capability_directory::CapabilityDirectory::planner`], which is
/// built from the SAME `available` models so the directory and this map can
/// never disagree. Every other role keeps the existing cheapest-that-clears
/// rule, with one addition: a role whose evidence shows a sub-[`super::
/// capability_directory::MICRO_SUITE_PASS_FLOOR`] micro-suite pass rate is
/// EXCLUDED from that role even though the KB heuristic would otherwise admit
/// it — evidence beats the heuristic in both directions.
pub fn derive_role_map(available: &[AvailableModel]) -> DerivedRoleMap {
    let directory =
        super::capability_directory::CapabilityDirectory::build_with_persisted(available, None);
    derive_role_map_from_directory(available, &directory)
}

/// The pure core of [`derive_role_map`], parameterized on an already-built
/// [`super::capability_directory::CapabilityDirectory`] — so a caller that HAS
/// persisted graduation evidence (the IO wrapper, [`derived_role_map`], via
/// [`super::capability_directory::CapabilityDirectory::build`]) can have that
/// evidence actually reach routing, while [`derive_role_map`] itself stays a
/// pure, no-IO, KB-only convenience for tests and any caller with no
/// evidence to merge. Both entry points share this ONE selection logic — the
/// directory and the routing can never disagree.
pub fn derive_role_map_from_directory(
    available: &[AvailableModel],
    directory: &super::capability_directory::CapabilityDirectory,
) -> DerivedRoleMap {
    let rec = recommend_from_available(available);
    let mut map = DerivedRoleMap::empty();

    if let Some((rm, _reason)) = directory.planner() {
        // `_reason` (Strongest / CostTieBreak / OnlyCandidate) is surfaced by
        // the roadmap-creation receipt in `orchestrator.rs`, not by the
        // generic per-goal `Provenance` this map carries for every role.
        if let Some((model, confidence)) = realize(available, &rm.provider, &rm.model) {
            let picked_card = directory
                .cards
                .iter()
                .find(|c| c.provider == rm.provider && c.model == rm.model);
            let cost_hint = picked_card
                .map(|c| c.blended_cost_per_mtok())
                .unwrap_or(0.0);
            // Ordinarily the planner only ever picks a floor-clearer, so this
            // is `true` in every case the current (no-evidence-pipeline) build
            // can produce; computed rather than hardcoded so a future
            // graduated-but-below-floor pick (real evidence beating the KB
            // heuristic) still reports its provenance honestly.
            let floor_met = picked_card
                .map(|c| {
                    c.strengths.orchestration
                        >= WorkflowRole::Orchestrate
                            .capability_floor()
                            .orchestration_min
                })
                .unwrap_or(true);
            map.by_role.insert(
                WorkflowRole::Orchestrate,
                RoleModel {
                    provider: rm.provider,
                    model,
                },
            );
            map.provenance.insert(
                WorkflowRole::Orchestrate,
                Provenance {
                    floor_met,
                    confidence,
                    cost_hint,
                },
            );
        }
    }

    for r in rec.recommendations {
        if r.role == WorkflowRole::Orchestrate {
            continue; // handled above by the planner
        }
        if r.provider.is_empty() || r.model.is_empty() {
            continue;
        }
        if r.floor_met {
            if let Some(card) = directory
                .cards
                .iter()
                .find(|c| c.provider == r.provider && c.model == r.model)
            {
                if super::capability_directory::evidence_excludes_role(card, r.role) {
                    continue;
                }
            }
            let Some((model, confidence)) = realize(available, &r.provider, &r.model) else {
                continue;
            };
            map.by_role.insert(
                r.role,
                RoleModel {
                    provider: r.provider.clone(),
                    model,
                },
            );
            map.provenance.insert(
                r.role,
                Provenance {
                    floor_met: true,
                    confidence,
                    cost_hint: r.blended_cost_per_mtok,
                },
            );
            continue;
        }

        // G7 finding F4 (admit direction — D2's "evidence beats the KB
        // heuristic in both directions" rule, previously only implemented
        // for the exclude direction above and for Orchestrate's `planner()`):
        // the KB heuristic alone rejects this role, but a card carrying
        // GRADUATED evidence for it must still be admitted even though its
        // static knowledge-base strength is below the floor. `graduated()`
        // is only constructible once the pass-rate floor is actually
        // cleared (`validate_graduation`, G7 finding F3), and
        // `evidence_excludes_role` is checked too as defense-in-depth
        // against a grandfathered/stale record — so this can never admit a
        // model the evidence itself would exclude. Ties broken by cost,
        // among the models the user actually has (`available`, via
        // `realize`).
        if let Some(evidenced) = directory
            .cards
            .iter()
            .filter(|c| {
                c.role(r.role).map(|e| e.graduated()).unwrap_or(false)
                    && !super::capability_directory::evidence_excludes_role(c, r.role)
            })
            .min_by(|a, b| {
                a.blended_cost_per_mtok()
                    .total_cmp(&b.blended_cost_per_mtok())
                    .then_with(|| a.provider.cmp(&b.provider))
                    .then_with(|| a.model.cmp(&b.model))
            })
        {
            let Some((model, confidence)) =
                realize(available, &evidenced.provider, &evidenced.model)
            else {
                continue;
            };
            map.by_role.insert(
                r.role,
                RoleModel {
                    provider: evidenced.provider.clone(),
                    model,
                },
            );
            map.provenance.insert(
                r.role,
                Provenance {
                    // Honest: the KB floor is NOT met — evidence overrode it.
                    floor_met: false,
                    confidence,
                    cost_hint: evidenced.blended_cost_per_mtok(),
                },
            );
        }
    }
    map
}

// ── Process-wide cache ───────────────────────────────────────────────────────

/// How long a derived map is reused for one exact inventory generation.
/// Inventory freshness is handled by its own decision snapshot; this cache TTL
/// only bounds repeated scoring work.
pub const DERIVED_ROLE_MAP_TTL: Duration = Duration::from_secs(300);

#[allow(clippy::type_complexity)]
static CACHE: RwLock<Option<(Instant, String, u64, Arc<DerivedRoleMap>)>> = RwLock::new(None);

fn cached_for(snapshot_id: &str, generation: u64) -> Option<Arc<DerivedRoleMap>> {
    let guard = CACHE.read().ok()?;
    let (at, cached_id, cached_generation, map) = guard.as_ref()?;
    (at.elapsed() < DERIVED_ROLE_MAP_TTL
        && cached_id == snapshot_id
        && *cached_generation == generation)
        .then(|| map.clone())
}

/// A second process-wide cache, same TTL and same invalidation trigger as
/// [`CACHE`] above, for callers that need the [`super::capability_directory::
/// CapabilityDirectory`] itself rather than the derived role→model map — e.g.
/// the planner-route resolver, which also needs `CapabilityDirectory::explain`/
/// `pin_clears_orchestrate_floor`. Kept separate from `CACHE` (rather than
/// having `derived_role_map` read it back out of the `DerivedRoleMap`) so
/// neither caller depends on the other's shape.
#[allow(clippy::type_complexity)]
static DIRECTORY_CACHE: RwLock<
    Option<(
        Instant,
        String,
        u64,
        Arc<super::capability_directory::CapabilityDirectory>,
    )>,
> = RwLock::new(None);

fn cached_directory_for(
    snapshot_id: &str,
    generation: u64,
) -> Option<Arc<super::capability_directory::CapabilityDirectory>> {
    let guard = DIRECTORY_CACHE.read().ok()?;
    let (at, cached_id, cached_generation, dir) = guard.as_ref()?;
    (at.elapsed() < DERIVED_ROLE_MAP_TTL
        && cached_id == snapshot_id
        && *cached_generation == generation)
        .then(|| dir.clone())
}

/// The live capability directory — projected from the same versioned decision
/// inventory as Laya and the derived role map → [`super::capability_directory::
/// CapabilityDirectory::build`] — cached for [`DERIVED_ROLE_MAP_TTL`] and
/// invalidated by the SAME [`invalidate_derived_role_map`] call sites as the
/// derived map, so the two caches can never disagree about "the roster
/// changed." `derived_role_map` also builds from this cache, so within one
/// TTL window a burst of callers (roadmap decomposition's planner-route
/// resolver AND worker dispatch) shares one inventory generation and scoring
/// result, not a second independently discovered roster.
pub async fn cached_capability_directory() -> Arc<super::capability_directory::CapabilityDirectory>
{
    loop {
        let (snapshot, generation) = super::inventory::decision_snapshot_with_generation().await;
        let snapshot_id = snapshot.snapshot_id().to_string();
        if let Some(dir) = cached_directory_for(&snapshot_id, generation) {
            if snapshot_is_current(&snapshot_id, generation) {
                return dir;
            }
            continue;
        }
        let available = available_models_from_snapshot(&snapshot);
        let directory = Arc::new(super::capability_directory::CapabilityDirectory::build(
            &available,
        ));
        if snapshot_is_current(&snapshot_id, generation) {
            if let Ok(mut guard) = DIRECTORY_CACHE.write() {
                *guard = Some((Instant::now(), snapshot_id, generation, directory.clone()));
            }
            return directory;
        }
    }
}

/// The live derived map — the shared decision inventory (configured providers
/// plus fresh local observations and explicit local pins, KB seeded and
/// merged with any PERSISTED graduation evidence) → [`derive_role_map_from_directory`]
/// — cached for [`DERIVED_ROLE_MAP_TTL`]. This is the ONLY entry point that
/// sees persisted evidence; [`derive_role_map`] stays pure/KB-only. Concurrent
/// cache misses may derive twice; harmless.
pub async fn derived_role_map() -> Arc<DerivedRoleMap> {
    loop {
        let (snapshot, generation) = super::inventory::decision_snapshot_with_generation().await;
        let snapshot_id = snapshot.snapshot_id().to_string();
        if let Some(map) = cached_for(&snapshot_id, generation) {
            if snapshot_is_current(&snapshot_id, generation) {
                return map;
            }
            continue;
        }
        let available = available_models_from_snapshot(&snapshot);
        let directory = cached_directory_for(&snapshot_id, generation).unwrap_or_else(|| {
            Arc::new(super::capability_directory::CapabilityDirectory::build(
                &available,
            ))
        });
        let mut map = derive_role_map_from_directory(&available, &directory);
        map.inventory_snapshot_id = Some(snapshot_id.clone());
        map.inventory_candidates = inventory_candidate_provenance(&snapshot);
        let map = Arc::new(map);
        if snapshot_is_current(&snapshot_id, generation) {
            if let Ok(mut guard) = DIRECTORY_CACHE.write() {
                *guard = Some((Instant::now(), snapshot_id.clone(), generation, directory));
            }
            if let Ok(mut guard) = CACHE.write() {
                *guard = Some((Instant::now(), snapshot_id, generation, map.clone()));
            }
            return map;
        }
    }
}

/// Project the shared decision inventory into the legacy AvailableModel shape
/// used by the existing role scorer. Keep its quality floors and precedence
/// unchanged while making the candidate roster exactly the same snapshot Laya
/// receives. Unknown cloud availability remains visible when the adapter is
/// registered/configured; local candidates enter the automatic derived pool
/// only with a fresh installed or advertised observation. Role pins remain in
/// the inventory for their direct-role precedence, but a pin for one role
/// cannot make an unobserved local model a derived candidate for every other
/// role.
pub(crate) fn available_models_from_snapshot(snapshot: &InventorySnapshot) -> Vec<AvailableModel> {
    let mut available: Vec<AvailableModel> = snapshot
        .candidates()
        .iter()
        .filter(|candidate| candidate_is_in_derived_pool(candidate))
        .map(|candidate| AvailableModel::new(&candidate.provider_id, &candidate.requested_model))
        .collect();
    available.sort_by(|a, b| a.provider.cmp(&b.provider).then(a.model.cmp(&b.model)));
    available.dedup_by(|a, b| a.provider == b.provider && a.model == b.model);
    available
}

pub(crate) fn candidate_is_in_derived_pool(candidate: &ModelCandidate) -> bool {
    if !candidate.adapter_registered
        || candidate.authenticated == Some(false)
        || !candidate.model_enforceable
    {
        return false;
    }
    let fresh_local_observation = candidate.availability == Availability::Available
        && candidate.sources.iter().any(|source| {
            matches!(
                source,
                CandidateSource::LocallyInstalled | CandidateSource::ProviderAdvertised
            )
        });
    if candidate.locality == crate::providers::base::AdapterLocality::Local {
        return fresh_local_observation;
    }
    candidate.configured && candidate.availability != Availability::Unavailable
}

fn inventory_candidate_provenance(
    snapshot: &InventorySnapshot,
) -> HashMap<String, InventoryCandidateProvenance> {
    snapshot
        .candidates()
        .iter()
        .map(|candidate| {
            (
                candidate.label(),
                InventoryCandidateProvenance {
                    candidate_id: candidate.candidate_id.clone(),
                    provider_kind: candidate.provider_kind,
                    configured: candidate.configured,
                    availability: candidate.availability,
                    sources: candidate.sources.clone(),
                    considered_for_derived_route: candidate_is_in_derived_pool(candidate),
                },
            )
        })
        .collect()
}

fn snapshot_is_current(snapshot_id: &str, generation: u64) -> bool {
    super::inventory::decision_generation() == generation
        && super::inventory::current_snapshot()
            .is_some_and(|current| current.snapshot_id() == snapshot_id)
}

/// Drop the cached map so the next dispatch re-derives. Called from the config
/// write paths that change availability or the hand-configured roles; the TTL
/// covers writes that bypass them (e.g. a key exported into the environment).
/// Also drops [`DIRECTORY_CACHE`] — the two caches are invalidated together so
/// they can never disagree about "the roster changed."
pub fn invalidate_derived_role_map() {
    if let Ok(mut guard) = CACHE.write() {
        *guard = None;
    }
    if let Ok(mut guard) = DIRECTORY_CACHE.write() {
        *guard = None;
    }
    // The inventory also contains config-derived facts (registered provider
    // availability and explicit role/session pins). Do not serve that prior
    // generation to the next decision; the normal async dispatch refreshes it
    // from config + the stored discovery snapshot without provider inference.
    super::inventory::mark_stale();
}

/// Pure: whether a config write to `key` can change configured model
/// membership, endpoint identity, authorization, or routing policy. The
/// central Config writer invalidates after every actual mutation; this more
/// selective predicate remains for HTTP handlers and callers that only have a
/// key name. Provider host/base-url/endpoint keys are included because adapter
/// inventory contracts resolve them from provider-specific config.
pub fn config_key_affects_derived_map(key: &str, is_secret: bool) -> bool {
    if is_secret {
        return true;
    }
    let k = key.trim().to_ascii_uppercase();
    k.starts_with("PERMAGENT_ROLE_")
        || k.starts_with("PERMAGENT_PACK_")
        || k.starts_with("PERMAGENT_PAID_")
        || k == crate::config::secret_source::SECRET_SOURCES_KEY.to_ascii_uppercase()
        || k == "GOOSE_PROVIDER"
        || k == "GOOSE_MODEL"
        || matches!(
            k.as_str(),
            "CHAT_PROVIDER" | "CHAT_MODEL" | "HARNESS_PROVIDER" | "HARNESS_MODEL"
        )
        || k == "OLLAMA_HOST"
        || k.ends_with("_HOST")
        || k.ends_with("_BASE_URL")
        || k.ends_with("_BASE_PATH")
        || k.ends_with("_ENDPOINT")
        || k.ends_with("_ENDPOINT_URL")
        || k.ends_with("_ENDPOINT_NAME")
        || k.ends_with("_MODEL")
        || k.ends_with("_PROVIDER")
        || k.ends_with("_API_KEY")
        || k.ends_with("_KEY")
        || k.ends_with("_TOKEN")
}

// ── Routing receipt ──────────────────────────────────────────────────────────

/// Where a role's model came from — recorded on the goal card's routing receipt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RoleSource {
    /// The user's hand-configured mapping (`PERMAGENT_ROLE_*`) — always wins.
    Configured,
    /// The recommender-derived best-fit map (this module).
    Derived,
    /// An explicit `PERMAGENT_PACK_*` pin, consulted only by a HEADLESS
    /// dispatch's `resolve_dispatch_role_model` (X-cost-1) — a daemon
    /// dispatch's `role_model_or_derived` never produces this variant, since
    /// it does not consult the pack pins at all.
    PackPin,
}

impl RoleSource {
    pub fn as_str(&self) -> &'static str {
        match self {
            RoleSource::Configured => "configured",
            RoleSource::Derived => "derived",
            RoleSource::PackPin => "pack_pin",
        }
    }
}

/// Pure: the `model_routing` receipt for a dispatch — which role, which model,
/// and whether it was hand-configured, derived (with provenance), or fell
/// through to the session model. Rendered into the goal card's routing snapshot
/// so the card says how the model was chosen, not just which worker ran.
pub fn model_routing_receipt(
    role: Option<WorkflowRole>,
    resolved: Option<&(RoleModel, RoleSource)>,
    derived: &DerivedRoleMap,
) -> serde_json::Value {
    let Some(role) = role else {
        let mut receipt = serde_json::json!({
            "role": serde_json::Value::Null,
            "source": "session",
            "summary": "session model (no workflow role)",
        });
        attach_inventory_receipt(&mut receipt, None, derived);
        return receipt;
    };
    let mut receipt = match resolved {
        Some((rm, RoleSource::Configured)) => serde_json::json!({
            "role": role.as_str(),
            "provider": rm.provider,
            "model": rm.model,
            "source": RoleSource::Configured.as_str(),
            "summary": "configured",
        }),
        Some((rm, RoleSource::Derived)) => {
            let prov = derived.provenance.get(&role);
            let summary = match prov {
                Some(p) => format!("derived ({})", p.describe()),
                None => "derived".to_string(),
            };
            serde_json::json!({
                "role": role.as_str(),
                "provider": rm.provider,
                "model": rm.model,
                "source": RoleSource::Derived.as_str(),
                "floor_met": prov.map(|p| p.floor_met),
                "confidence": prov.map(|p| p.confidence),
                "cost_hint_per_mtok": prov.map(|p| p.cost_hint),
                "derived_at": derived.derived_at.to_rfc3339(),
                "summary": summary,
            })
        }
        Some((rm, RoleSource::PackPin)) => serde_json::json!({
            "role": role.as_str(),
            "provider": rm.provider,
            "model": rm.model,
            "source": RoleSource::PackPin.as_str(),
            "summary": "pack pin (PERMAGENT_PACK_*, headless dispatch — X-cost-1)",
        }),
        None => serde_json::json!({
            "role": role.as_str(),
            "source": "session",
            "summary": "session model (role not configured and not derivable from the models available)",
        }),
    };
    attach_inventory_receipt(&mut receipt, resolved.map(|(model, _)| model), derived);
    receipt
}

fn attach_inventory_receipt(
    receipt: &mut serde_json::Value,
    route: Option<&RoleModel>,
    derived: &DerivedRoleMap,
) {
    let Some(object) = receipt.as_object_mut() else {
        return;
    };
    object.insert(
        "inventory_snapshot_id".to_string(),
        derived
            .inventory_snapshot_id
            .as_ref()
            .map_or(serde_json::Value::Null, |id| serde_json::json!(id)),
    );
    if let Some(route) = route {
        let label = format!("{}/{}", route.provider, route.model);
        let candidate = derived.inventory_candidates.get(&label);
        object.insert(
            "inventory_candidate".to_string(),
            candidate.map_or(serde_json::Value::Null, |facts| {
                serde_json::to_value(facts).unwrap_or(serde_json::Value::Null)
            }),
        );
    }
}

#[cfg(test)]
pub(crate) struct RoutingCacheTestGuard {
    map: Option<(Instant, String, u64, Arc<DerivedRoleMap>)>,
    directory: Option<(
        Instant,
        String,
        u64,
        Arc<super::capability_directory::CapabilityDirectory>,
    )>,
    inventory: super::inventory::SnapshotStateForTest,
}

#[cfg(test)]
impl RoutingCacheTestGuard {
    pub(crate) fn new() -> Self {
        Self {
            map: CACHE.read().ok().and_then(|guard| guard.clone()),
            directory: DIRECTORY_CACHE.read().ok().and_then(|guard| guard.clone()),
            inventory: super::inventory::capture_snapshot_state_for_test(),
        }
    }
}

#[cfg(test)]
impl Drop for RoutingCacheTestGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = CACHE.write() {
            *guard = self.map.clone();
        }
        if let Ok(mut guard) = DIRECTORY_CACHE.write() {
            *guard = self.directory.clone();
        }
        super::inventory::restore_snapshot_state_for_test(self.inventory.clone());
    }
}

#[cfg(test)]
pub(crate) fn seed_caches_for_test() {
    let generation = super::inventory::decision_generation();
    if let Ok(mut guard) = CACHE.write() {
        *guard = Some((
            Instant::now(),
            "routing-cache-test".to_string(),
            generation,
            Arc::new(DerivedRoleMap::empty()),
        ));
    }
    if let Ok(mut guard) = DIRECTORY_CACHE.write() {
        *guard = Some((
            Instant::now(),
            "routing-cache-test".to_string(),
            generation,
            Arc::new(super::capability_directory::CapabilityDirectory::build(&[])),
        ));
    }
}

#[cfg(test)]
pub(crate) fn caches_populated_for_test() -> bool {
    CACHE.read().is_ok_and(|guard| guard.is_some())
        && DIRECTORY_CACHE.read().is_ok_and(|guard| guard.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cost_router::knowledge::KNOWN_MODELS;
    use crate::cost_router::role_map::{resolve_role_model_or_derived, RoleModel};

    fn am(provider: &str, model: &str) -> AvailableModel {
        AvailableModel::new(provider, model)
    }

    /// Every entry names a model the user actually has — provider AND id are
    /// drawn from `available`, never from the knowledge base at large and never
    /// from the tier-pack defaults.
    #[test]
    fn derived_map_only_contains_available_models() {
        let available = vec![
            am("openai", "gpt-5.6"),
            am("openai", "gpt-5.6-mini"),
            am("ollama", "qwen3-coder"),
        ];
        let map = derive_role_map(&available);
        assert!(!map.is_empty(), "three known models must derive something");
        for (role, rm) in &map.by_role {
            assert!(
                available.contains(&am(&rm.provider, &rm.model)),
                "{role:?} → {}/{} is not one of the user's available models",
                rm.provider,
                rm.model
            );
            let prov = map
                .provenance
                .get(role)
                .expect("every entry has provenance");
            assert!(
                prov.floor_met,
                "{role:?}: only floor-clearing picks are derived"
            );
        }
        // The pack default anchor is NOT reachable: it is a KB row, but the user
        // does not have it, so it cannot appear.
        let pack_default = crate::cost_router::packs::ModelPacks::default().hard;
        assert!(
            !map.by_role
                .values()
                .any(|rm| rm.provider == pack_default.provider && rm.model == pack_default.model),
            "the tier-pack default must not leak into a derived map the user cannot reach"
        );
    }

    /// No available (scorable) models ⇒ empty map ⇒ every role is `None` ⇒ the
    /// session model. This is the no-baked-default guarantee for the derived path.
    #[test]
    fn no_available_models_derives_nothing() {
        let map = derive_role_map(&[]);
        assert!(map.is_empty());
        for role in WorkflowRole::all() {
            assert!(map.get(role).is_none());
        }
        // Unknown-to-the-KB models are not scorable → likewise nothing.
        let map = derive_role_map(&[am("acme", "mystery-1")]);
        assert!(map.is_empty());
    }

    /// A role whose best available model is BELOW its floor is not derived — the
    /// router does not knowingly under-fit; the role falls through to the
    /// session model. Uses the weakest local row in the KB as the sole model.
    #[test]
    fn under_floor_role_is_not_derived() {
        // Pick the KB row with the lowest orchestration strength: it cannot clear
        // ORCHESTRATE's 0.80 floor.
        let weakest = KNOWN_MODELS
            .iter()
            .min_by(|a, b| {
                a.orchestration_strength
                    .total_cmp(&b.orchestration_strength)
            })
            .unwrap();
        assert!(
            !WorkflowRole::Orchestrate.capability_floor().clears(weakest),
            "test premise: the weakest KB row must not clear the ORCHESTRATE floor"
        );
        let map = derive_role_map(&[am(weakest.provider, weakest.model)]);
        assert!(
            map.get(WorkflowRole::Orchestrate).is_none(),
            "ORCHESTRATE must fall through when nothing clears its floor"
        );
        // A strong-but-under-the-EDIT-floor model (gpt-5.6: 95% diff-format,
        // floor 97%) derives ORCHESTRATE/MECHANICAL/REVIEW but NOT EDIT.
        let map = derive_role_map(&[am("openai", "gpt-5.6")]);
        assert!(map.get(WorkflowRole::Orchestrate).is_some());
        assert!(map.get(WorkflowRole::Mechanical).is_some());
        assert!(
            map.get(WorkflowRole::Edit).is_none(),
            "EDIT must fall through to the session model when the best available is under floor"
        );
    }

    /// An installed Ollama tag (`qwen3-coder:30b`) is scored by its family row
    /// but ROUTED by the id the user actually has, with the estimate recorded.
    #[test]
    fn ollama_tagged_variant_is_routed_by_its_installed_id_and_flagged_estimate() {
        let available = vec![am("ollama", "qwen3-coder:30b")];
        let map = derive_role_map(&available);
        let (rm, prov) = map
            .get(WorkflowRole::Local)
            .expect("a floor-clearing local model derives LOCAL");
        assert_eq!(rm.provider, "ollama");
        assert_eq!(
            rm.model, "qwen3-coder:30b",
            "route to the pulled tag, not the bare id"
        );
        assert_eq!(prov.confidence, LookupConfidence::FamilyEstimate);
        assert_eq!(prov.describe(), "floor met, family estimate");
        // The exact id, when available, is preferred over a family variant.
        let both = vec![am("ollama", "qwen3-coder"), am("ollama", "qwen3-coder:30b")];
        let map = derive_role_map(&both);
        let (rm, prov) = map.get(WorkflowRole::Local).unwrap();
        assert_eq!(rm.model, "qwen3-coder");
        assert_eq!(prov.confidence, LookupConfidence::Exact);
    }

    /// Configured wins; otherwise derived; otherwise None (session model).
    #[test]
    fn configured_wins_over_derived_and_derived_over_nothing() {
        let derived =
            derive_role_map(&[am("google", "gemini-3-pro"), am("openai", "gpt-5.6-mini")]);
        let derived_edit = derived.get(WorkflowRole::Edit).unwrap().0.clone();
        let read_configured = |k: &str| match k {
            "PERMAGENT_ROLE_EDIT_PROVIDER" => Some("anthropic".to_string()),
            "PERMAGENT_ROLE_EDIT_MODEL" => Some("my-pinned-model".to_string()),
            _ => None,
        };
        // Configured wins even though the derived map has an EDIT pick.
        assert_eq!(
            resolve_role_model_or_derived(WorkflowRole::Edit, read_configured, &derived),
            Some((
                RoleModel {
                    provider: "anthropic".into(),
                    model: "my-pinned-model".into()
                },
                RoleSource::Configured
            ))
        );
        // Unconfigured → derived.
        let read_none = |_: &str| None;
        assert_eq!(
            resolve_role_model_or_derived(WorkflowRole::Edit, read_none, &derived),
            Some((derived_edit, RoleSource::Derived))
        );
        // Unconfigured and not derivable → None → session model.
        assert_eq!(
            resolve_role_model_or_derived(WorkflowRole::Edit, read_none, &DerivedRoleMap::empty()),
            None
        );
    }

    #[test]
    fn routing_receipt_says_how_the_model_was_chosen() {
        let derived = derive_role_map(&[am("ollama", "qwen3-coder:30b")]);
        let (rm, _) = derived.get(WorkflowRole::Local).unwrap();
        let v = model_routing_receipt(
            Some(WorkflowRole::Local),
            Some(&(rm.clone(), RoleSource::Derived)),
            &derived,
        );
        assert_eq!(v["source"], "derived");
        assert_eq!(v["model"], "qwen3-coder:30b");
        assert_eq!(v["summary"], "derived (floor met, family estimate)");
        assert_eq!(v["floor_met"], true);
        assert_eq!(v["confidence"], "family_estimate");

        let pinned = RoleModel {
            provider: "openai".into(),
            model: "gpt-5.6".into(),
        };
        let v = model_routing_receipt(
            Some(WorkflowRole::Edit),
            Some(&(pinned, RoleSource::Configured)),
            &derived,
        );
        assert_eq!(v["source"], "configured");
        assert_eq!(v["summary"], "configured");

        let v = model_routing_receipt(Some(WorkflowRole::Edit), None, &DerivedRoleMap::empty());
        assert_eq!(v["source"], "session");
        let v = model_routing_receipt(None, None, &DerivedRoleMap::empty());
        assert_eq!(v["source"], "session");
        assert!(v["role"].is_null());
    }

    #[test]
    fn invalidation_keys_cover_roles_session_model_host_and_credentials() {
        assert!(config_key_affects_derived_map(
            "PERMAGENT_ROLE_EDIT_MODEL",
            false
        ));
        assert!(config_key_affects_derived_map("GOOSE_PROVIDER", false));
        assert!(config_key_affects_derived_map("goose_model", false));
        assert!(config_key_affects_derived_map("harness_model", false));
        assert!(config_key_affects_derived_map("OLLAMA_HOST", false));
        assert!(config_key_affects_derived_map("OPENAI_API_KEY", false));
        assert!(config_key_affects_derived_map("secret_sources", false));
        assert!(config_key_affects_derived_map("anything", true));
        assert!(!config_key_affects_derived_map("wizard_complete", false));
        assert!(!config_key_affects_derived_map("GOOSE_MODE", false));
    }

    #[test]
    #[serial_test::serial(routing_env)]
    fn cache_invalidation_drops_the_map() {
        let _restore = RoutingCacheTestGuard::new();
        // Seed the cache directly (no discovery), then invalidate.
        seed_caches_for_test();
        assert!(caches_populated_for_test());
        invalidate_derived_role_map();
        assert!(!caches_populated_for_test());
    }

    #[test]
    #[serial_test::serial(routing_env)]
    fn real_config_write_invalidates_routing_caches_but_noop_does_not() {
        let _restore = RoutingCacheTestGuard::new();
        let temp = tempfile::tempdir().unwrap();
        let config = crate::config::Config::new_with_file_secrets(
            temp.path().join("config.yaml"),
            temp.path().join("secrets.yaml"),
        )
        .unwrap();

        // A real config mutation goes through announce_config_change, the
        // same post-write seam used by direct setters, role changes and
        // approved model upgrades.
        config.set_param("GOOSE_MODEL", "before-model").unwrap();
        seed_caches_for_test();
        let install_test_snapshot = || {
            crate::cost_router::inventory::replace_decision_inputs_for_test(
                Arc::new(crate::cost_router::inventory::build_snapshot(
                    crate::cost_router::inventory::InventoryInputs::default(),
                    &|_, _| None,
                )),
                "http://127.0.0.1:11434".into(),
                Vec::new(),
                chrono::Utc::now(),
            )
        };
        let _ = install_test_snapshot();
        config.set_param("GOOSE_MODEL", "after-model").unwrap();
        assert!(
            !caches_populated_for_test(),
            "a changed session model invalidates role and directory caches"
        );
        assert!(
            crate::cost_router::inventory::current_snapshot().is_none(),
            "the prior inventory is no longer decision-current"
        );

        seed_caches_for_test();
        let _ = install_test_snapshot();
        config.set_param("GOOSE_MODEL", "after-model").unwrap();
        assert!(
            caches_populated_for_test(),
            "re-saving the same value is not a mutation"
        );
        assert!(crate::cost_router::inventory::current_snapshot().is_some());

        config.delete("GOOSE_MODEL").unwrap();
        assert!(
            !caches_populated_for_test(),
            "removing the session model invalidates caches"
        );
        seed_caches_for_test();
        config
            .set_secret("OPENAI_API_KEY", &"fixture-secret")
            .unwrap();
        assert!(
            !caches_populated_for_test(),
            "a changed provider secret invalidates caches"
        );

        seed_caches_for_test();
        config.delete_secret("OPENAI_API_KEY").unwrap();
        assert!(
            !caches_populated_for_test(),
            "removing a provider secret invalidates caches"
        );

        seed_caches_for_test();
        config
            .set_secret_source("OPENAI_API_KEY", "keychain")
            .unwrap();
        assert!(
            !caches_populated_for_test(),
            "changing a credential source invalidates caches"
        );
    }

    /// G7 finding F5 (perf): `resolve_planner_route` must reuse a short-TTL
    /// cache for the `CapabilityDirectory` instead of probing Ollama and
    /// rebuilding the directory on every call. Pre-fix, no such cache
    /// existed for the directory at all (`resolve_planner_route` called
    /// `discover_available_models_async` + `CapabilityDirectory::build`
    /// inline, unconditionally, on every call — this test's pre-fix
    /// equivalent would find no `DIRECTORY_CACHE` to seed and no
    /// `cached_directory`/`cached_capability_directory` to exercise, since
    /// they did not exist). Same pattern as `cache_invalidation_drops_the_map`:
    /// seed the cache directly (no live discovery), then confirm both the
    /// hit path and `invalidate_derived_role_map` (the ONE invalidation
    /// trigger both caches must share) apply to it too.
    #[test]
    #[serial_test::serial(routing_env)]
    fn directory_cache_hits_until_invalidated_alongside_the_role_map_cache() {
        let _restore = RoutingCacheTestGuard::new();
        let seeded = Arc::new(super::super::capability_directory::CapabilityDirectory::build(&[]));
        let generation = crate::cost_router::inventory::decision_generation();
        let snapshot_id = "directory-cache-test".to_string();
        if let Ok(mut g) = DIRECTORY_CACHE.write() {
            *g = Some((
                Instant::now(),
                snapshot_id.clone(),
                generation,
                seeded.clone(),
            ));
        }
        let hit = cached_directory_for(&snapshot_id, generation)
            .expect("a freshly seeded entry must be a cache hit");
        assert!(
            Arc::ptr_eq(&hit, &seeded),
            "a cache hit must return the SAME directory, not rebuild one"
        );

        // The shared invalidation trigger must drop this cache too, not just
        // the role-map cache.
        invalidate_derived_role_map();
        assert!(
            cached_directory_for(&snapshot_id, generation).is_none(),
            "invalidate_derived_role_map must also drop the directory cache"
        );
    }

    /// The interactive main loop's model path never consults the derived map:
    /// only the three delegated-work seams (goal dispatch, escalation, summon)
    /// reference it. Grep-based over the sources so a future edit that reaches
    /// for the map from the main-loop provider path fails here.
    #[test]
    fn main_loop_model_path_never_consults_the_derived_map() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let workspace = root.parent().unwrap().parent().unwrap();
        let needles = [
            "derived_role_map",
            "resolve_role_model_or_derived",
            "role_model_or_derived",
        ];
        let main_loop_paths = [
            root.join("src/agents/agent.rs"),
            workspace.join("crates/goose-cli/src/session/builder.rs"),
            workspace.join("crates/goose-server/src/routes/agent.rs"),
        ];
        for p in &main_loop_paths {
            let src = std::fs::read_to_string(p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
            for n in needles {
                assert!(
                    !src.contains(n),
                    "{} must not consult the derived role map (found `{n}`) — the main loop \
                     stays on its single model",
                    p.display()
                );
            }
        }
        // Positive control: the delegated-work seams DO reach the map, so the
        // assertion above is not vacuous. Each is named with the symbol that
        // carries it there — `summon` consults the map through
        // `cost_router::delegate`, which gates the pick on the operator's pins and
        // the escalation knob rather than taking it raw (see that module), so the
        // literal moved one level down and the control follows it.
        for (p, needle) in [
            (
                root.join("src/agents/platform_extensions/orchestrator.rs"),
                "derived_role_map",
            ),
            (
                root.join("src/agents/platform_extensions/summon.rs"),
                "delegate_routing_live",
            ),
            (root.join("src/cost_router/delegate.rs"), "derived_role_map"),
        ] {
            let src = std::fs::read_to_string(&p).unwrap();
            assert!(
                src.contains(needle),
                "{} is a delegated-work seam and must route through the derived map \
                 (expected `{needle}`)",
                p.display()
            );
        }
    }

    // ── D2: workers keep the existing cheapest-clearing-floor rule ──────────

    /// Only ORCHESTRATE changed (planner rule). Every other role still picks
    /// the cheapest model that clears ITS floor, exactly as before — a
    /// stronger, dearer model must NOT win MECHANICAL just because the
    /// directory now exists.
    #[test]
    fn workers_stay_cheapest_clearing_floor() {
        let available = vec![
            am("anthropic", "claude-opus-4-8"), // strongest, dearest
            am("ollama", "qwen3-coder"),        // $0, clears the mechanical floor
        ];
        let map = derive_role_map(&available);
        let (mech, _) = map
            .get(WorkflowRole::Mechanical)
            .expect("mechanical must derive something");
        assert_eq!(
            mech.provider, "ollama",
            "MECHANICAL must still be the cheapest floor-clearer, not the strongest model"
        );
        // ORCHESTRATE, meanwhile, is the planner's pick (strongest above the
        // floor) — qwen3-coder (0.55) never clears the 0.80 floor, so Opus
        // wins there, proving the two roles now use genuinely different rules.
        let (orch, _) = map
            .get(WorkflowRole::Orchestrate)
            .expect("orchestrate must derive something");
        assert_eq!(orch.provider, "anthropic");
        assert_eq!(orch.model, "claude-opus-4-8");
    }

    /// D2's evidence-excludes-a-role rule, wired end to end: a role whose
    /// persisted evidence shows a sub-80% micro-suite pass rate is excluded
    /// from the derived map even though the KB heuristic alone would admit
    /// it. `derive_role_map` itself stays pure (no persisted-file IO), so
    /// this drives it through `CapabilityDirectory::build_with_persisted`
    /// directly to prove the filter is really wired, not just unit-tested in
    /// isolation.
    #[test]
    fn evidence_below_80pct_excludes_role_end_to_end() {
        use super::super::capability_directory::{CapabilityDirectory, RoleEvidence};
        // gpt-5.6 clears the MECHANICAL floor on the KB heuristic alone.
        let available = vec![am("openai", "gpt-5.6")];
        let baseline = derive_role_map(&available);
        assert!(
            baseline.get(WorkflowRole::Mechanical).is_some(),
            "test premise: gpt-5.6 clears the mechanical floor without evidence"
        );

        // Build a directory carrying evidence that gpt-5.6 FAILS the
        // mechanical micro-suite (< 80%), then drive it through the SAME
        // selection core `derived_role_map()` (the IO wrapper) uses —
        // `derive_role_map_from_directory` — to prove the exclusion is really
        // wired into routing, not just true of the pure filter function.
        let today = chrono::Utc::now().date_naive();
        let mut seeded = CapabilityDirectory::build_with_persisted(&available, None);
        for card in seeded.cards.iter_mut() {
            if card.provider == "openai" && card.model == "gpt-5.6" {
                card.roles.insert(
                    WorkflowRole::Mechanical.as_str().to_string(),
                    RoleEvidence::new(
                        false,
                        true,
                        Some(0.40),
                        Some(0.90),
                        vec![],
                        None,
                        None,
                        None,
                        today,
                    )
                    .unwrap(),
                );
            }
        }
        let with_evidence = derive_role_map_from_directory(&available, &seeded);
        assert!(
            with_evidence.get(WorkflowRole::Mechanical).is_none(),
            "sub-80% mechanical evidence must EXCLUDE the role from the derived map, \
             even though the KB heuristic alone would have admitted it"
        );
    }

    /// G7 finding F4: D2's "evidence beats the KB heuristic in both
    /// directions" rule, the ADMIT half, wired end to end for a worker role.
    /// `gpt-5.6`'s edit-format reliability (0.950) is below EDIT's floor
    /// (0.97, `EDIT_RELIABILITY_FLOOR`) — the KB heuristic alone rejects it.
    /// Pre-fix, `derive_role_map_from_directory` skipped any role recommendation
    /// with `!r.floor_met` outright, so a model GRADUATED for that role by
    /// real evidence was still excluded from routing; only Orchestrate's
    /// `planner()` had an admit-by-evidence path.
    #[test]
    fn evidence_graduated_admits_a_below_kb_floor_worker_role_end_to_end() {
        use super::super::capability_directory::{CapabilityDirectory, RoleEvidence};
        let available = vec![am("openai", "gpt-5.6")];

        // Test premise: without evidence, gpt-5.6 does NOT clear EDIT's floor.
        let baseline = derive_role_map(&available);
        assert!(
            baseline.get(WorkflowRole::Edit).is_none(),
            "test premise: gpt-5.6's edit-format reliability (0.950) must not clear \
             the 0.97 EDIT floor on the KB heuristic alone"
        );

        let today = chrono::Utc::now().date_naive();
        let mut seeded = CapabilityDirectory::build_with_persisted(&available, None);
        for card in seeded.cards.iter_mut() {
            if card.provider == "openai" && card.model == "gpt-5.6" {
                card.roles.insert(
                    WorkflowRole::Edit.as_str().to_string(),
                    RoleEvidence::new(
                        true, // graduated
                        true,
                        Some(0.92),
                        None,
                        vec!["run-1".to_string()],
                        None,
                        None,
                        Some(today),
                        today,
                    )
                    .unwrap(),
                );
            }
        }
        let with_evidence = derive_role_map_from_directory(&available, &seeded);
        let (rm, prov) = with_evidence
            .get(WorkflowRole::Edit)
            .expect("EDIT graduated by evidence must be admitted despite the KB floor miss");
        assert_eq!(rm.provider, "openai");
        assert_eq!(rm.model, "gpt-5.6");
        assert!(
            !prov.floor_met,
            "provenance must honestly report the KB floor was NOT met — evidence overrode it"
        );

        // Negative control: the SAME model with no evidence for EDIT stays excluded.
        let unrated = CapabilityDirectory::build_with_persisted(&available, None);
        let without_evidence = derive_role_map_from_directory(&available, &unrated);
        assert!(
            without_evidence.get(WorkflowRole::Edit).is_none(),
            "without graduated evidence, the KB floor miss must still exclude the role"
        );
    }

    #[test]
    fn shared_inventory_projection_keeps_configured_cloud_and_observed_local_roster() {
        use crate::cost_router::inventory::{
            AdapterInput, Availability, CandidateSource, InventoryInputs, PinInput,
        };
        use crate::providers::base::{
            AdapterAuth, AdapterContract, AdapterLocality, BillingClass, ProviderType,
        };

        let inputs = InventoryInputs {
            adapters: vec![
                AdapterInput {
                    id: "openai".to_string(),
                    provider_type: ProviderType::Builtin,
                    contract: AdapterContract {
                        billing: BillingClass::MeteredApi,
                        locality: AdapterLocality::Remote,
                        auth: AdapterAuth::ApiKey,
                        is_cli: false,
                        endpoint: Some("https://api.openai.com:443".to_string()),
                    },
                    configured: true,
                    known_models: vec![("gpt-5.6".to_string(), Some(256_000))],
                },
                AdapterInput {
                    id: "ollama".to_string(),
                    provider_type: ProviderType::Builtin,
                    contract: AdapterContract {
                        billing: BillingClass::SelfHosted,
                        locality: AdapterLocality::Local,
                        auth: AdapterAuth::Keyless,
                        is_cli: false,
                        endpoint: Some("http://127.0.0.1:11434".to_string()),
                    },
                    configured: true,
                    known_models: vec![("qwen3-coder".to_string(), Some(256_000))],
                },
                AdapterInput {
                    id: "user-gateway".to_string(),
                    provider_type: ProviderType::Custom,
                    contract: AdapterContract {
                        billing: BillingClass::MeteredApi,
                        locality: AdapterLocality::Remote,
                        auth: AdapterAuth::ApiKey,
                        is_cli: false,
                        endpoint: Some("https://gateway.example:443".to_string()),
                    },
                    configured: true,
                    known_models: vec![("user-model-alpha".to_string(), Some(128_000))],
                },
            ],
            locally_installed: vec![("ollama".to_string(), "qwen3-coder:30b".to_string())],
            pins: vec![PinInput {
                label: "local".to_string(),
                provider: "ollama".to_string(),
                model: "private-current-pin".to_string(),
            }],
            ..InventoryInputs::default()
        };
        let snapshot = crate::cost_router::inventory::build_snapshot(inputs, &|_, _| None);
        let available = available_models_from_snapshot(&snapshot);
        let labels: Vec<String> = available.iter().map(AvailableModel::label).collect();

        assert!(labels.contains(&"openai/gpt-5.6".to_string()));
        assert!(labels.contains(&"user-gateway/user-model-alpha".to_string()));
        assert!(labels.contains(&"ollama/qwen3-coder:30b".to_string()));
        assert!(
            !labels.contains(&"ollama/private-current-pin".to_string()),
            "a pin for one role must not make an unobserved local model a global derived candidate"
        );
        assert!(
            !labels.contains(&"ollama/qwen3-coder".to_string()),
            "a canonical local family in adapter metadata is not proof that the model is installed"
        );

        let facts = inventory_candidate_provenance(&snapshot);
        assert_eq!(
            facts["user-gateway/user-model-alpha"].sources,
            vec![CandidateSource::UserEntry]
        );
        assert!(facts["user-gateway/user-model-alpha"].considered_for_derived_route);
        assert_eq!(facts["openai/gpt-5.6"].availability, Availability::Unknown);
        assert!(!facts["ollama/private-current-pin"].considered_for_derived_route);
    }
}
