//! One versioned model inventory for every provider type (G3b, Astra ruling
//! 2026-10-12, Q7).
//!
//! **Provider implementation type must not determine model eligibility.** The
//! ladder, the role maps, the capability directory, the evaluation runner and
//! (later) Laya all need the same answer to "which models could run here, and
//! on what terms". This module builds that answer once, as an immutable,
//! versioned [`InventorySnapshot`], from every registered adapter (native,
//! declarative, local, subscription and CLI alike).
//!
//! ## Shared facts and shadow policy
//!
//! Decision-time inventory snapshots provide the shared candidate facts used by
//! derived routing and Laya's shadow proposal path. Eligibility still depends
//! on the caller's role, constraints, budget, context, and evidence. Laya's
//! shadow proposal is recorded separately and does not replace the applied
//! route. [`shadow_role_report`] compares a legacy role map with inventory
//! candidates for diagnostics; inventory presence alone is not route approval.
//!
//! ## Presence is not eligibility
//!
//! A candidate is *present* when any source names it. Whether it may be used for
//! a node is a separate question, answered by
//! [`InventorySnapshot::eligible_for`] with explicit [`ExclusionReason`]s. A
//! candidate that is excluded stays visible in the snapshot and remains
//! selectable by an explicit pin or an authorised experiment.
//!
//! ## Purity
//!
//! [`build_snapshot`], eligibility, [`resolve_role_candidate`] and the ladder
//! view are pure over their arguments (prices are injected), so none of the
//! tests touch the process environment, the keychain or the network. Only
//! [`build_inventory`] / [`gather_inputs`] do IO, and they read no secret value:
//! "configured" is each adapter's own presence check.

use super::recommend::{AvailableModel, OllamaToolSupportObservation, WorkflowRole};
use super::role_map::{role_model_is_enforceable, RoleModel};
use crate::providers::base::{
    AdapterAuth, AdapterContract, AdapterLocality, BillingClass, ProviderType,
};
use crate::providers::canonical::Pricing;
use crate::providers::inventory::{discovered_is_fresh, DiscoveredSnapshot};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, RwLock};

/// Config key: comma-separated provider ids whose paid usage is authorised for
/// automatic selection (`*` authorises every provider). Unset or empty means
/// "only the providers of pinned roles".
pub const KEY_PAID_PROVIDERS_AUTHORIZED: &str = "PERMAGENT_PAID_PROVIDERS_AUTHORIZED";

// ── Candidate identity ────────────────────────────────────────────────────────

/// What kind of adapter serves a candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    Native,
    Declarative,
    Local,
    Subscription,
    Cli,
}

impl ProviderKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ProviderKind::Native => "native",
            ProviderKind::Declarative => "declarative",
            ProviderKind::Local => "local",
            ProviderKind::Subscription => "subscription",
            ProviderKind::Cli => "cli",
        }
    }
}

/// Pure: classify an adapter. CLI and subscription are adapter-declared facts;
/// local means the adapter declares itself self-hosted AND proves loopback.
pub fn provider_kind(provider_type: ProviderType, contract: &AdapterContract) -> ProviderKind {
    if contract.is_cli {
        ProviderKind::Cli
    } else if contract.billing == BillingClass::Subscription {
        ProviderKind::Subscription
    } else if contract_is_local(contract) {
        ProviderKind::Local
    } else if matches!(
        provider_type,
        ProviderType::Declarative | ProviderType::Custom
    ) {
        ProviderKind::Declarative
    } else {
        ProviderKind::Native
    }
}

/// How the price of a candidate was established.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PriceStatus {
    /// A price from the price service, or a zero marginal rate the adapter
    /// contract guarantees (self-hosted, subscription).
    Priced,
    /// No price. Visible, but ineligible for automatic cost minimisation.
    Unpriced,
    /// An explicitly approved conservative estimate. Never a verified price.
    Estimated,
}

/// A candidate's price, USD per million tokens.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CandidatePrice {
    pub input: Option<f64>,
    pub output: Option<f64>,
    pub cache_read: Option<f64>,
    pub cache_write: Option<f64>,
    /// The price service carries no separate reasoning-token rate today, so
    /// this stays `None` rather than being invented.
    pub reasoning: Option<f64>,
    /// The price snapshot this came from, or `contract:<class>` for a zero
    /// marginal rate the adapter contract guarantees.
    pub snapshot_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Availability {
    Available,
    Unavailable,
    /// No fresh observation. Unknown is never reported as success.
    Unknown,
}

impl Availability {
    fn rank(self) -> u8 {
        match self {
            Availability::Available => 2,
            Availability::Unknown => 1,
            Availability::Unavailable => 0,
        }
    }
}

/// Where a candidate came from. A candidate may have several.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CandidateSource {
    /// A model the user entered (a custom provider's model list).
    UserEntry,
    /// A role pin (`PERMAGENT_ROLE_*`) or the session model.
    RolePin,
    /// The provider's own API reported it (the stored discovery).
    ProviderAdvertised,
    /// Found installed on a local runtime. No weights are downloaded to learn
    /// this.
    LocallyInstalled,
    /// Dated shipped metadata: an adapter's known-model list or the knowledge
    /// base. Uncertain by construction.
    CachedMetadata,
}

/// What is known about a candidate's fitness for roles.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RoleEvidenceSummary {
    /// The knowledge base has a row (a heuristic, not evidence).
    pub kb_rated: bool,
    /// Roles with persisted graduation evidence for this exact model.
    pub evidence_roles: Vec<String>,
}

impl RoleEvidenceSummary {
    fn rates(&self, role: WorkflowRole) -> bool {
        self.kb_rated || self.evidence_roles.iter().any(|r| r == role.as_str())
    }
}

/// Fresh positive tool-protocol observation retained with the snapshot and
/// any Laya receipt. Negative and unknown results have no evidence value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolSupportEvidence {
    pub source: String,
    pub endpoint_ref: String,
    pub requested_model: String,
    pub observed_at: DateTime<Utc>,
}

/// One deployable route to one model, with every fact that decides whether and
/// how it may be used kept as an independent field.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelCandidate {
    /// Stable hash of provider instance, endpoint reference, requested model
    /// and the billing/locality configuration.
    pub candidate_id: String,
    pub provider_id: String,
    pub provider_kind: ProviderKind,
    /// True when the adapter is a declarative/custom JSON provider.
    pub is_declarative: bool,
    /// False for a pin that names a provider no adapter is registered for.
    pub adapter_registered: bool,
    /// Normalized, non-secret `scheme://host:port`, when the adapter names one.
    pub endpoint_ref: Option<String>,
    pub requested_model: String,
    /// The model the endpoint actually served, once observed (Q3 provenance).
    pub served_model_observed: Option<String>,
    /// Other routes (`provider/model`) merged into this deployment.
    pub aliases: Vec<String>,
    pub price: Option<CandidatePrice>,
    pub price_status: PriceStatus,
    pub billing: BillingClass,
    pub locality: AdapterLocality,
    pub auth_mode: AdapterAuth,
    pub configured: bool,
    /// `Some(false)` is the only value that excludes (`auth_missing`).
    pub authenticated: Option<bool>,
    pub availability: Availability,
    pub availability_observed_at: Option<DateTime<Utc>>,
    pub context_limit: Option<usize>,
    /// `None` = unknown.
    pub supports_tools: Option<bool>,
    #[serde(default)]
    pub tool_support_evidence: Option<ToolSupportEvidence>,
    pub model_enforceable: bool,
    pub role_evidence: Option<RoleEvidenceSummary>,
    pub sources: Vec<CandidateSource>,
}

impl ModelCandidate {
    /// Revalidate a retained positive observation at decision time. Snapshot
    /// construction alone is insufficient: a published snapshot can outlive
    /// the observation's lifetime. Evidence cannot transfer across deployments.
    pub fn has_fresh_tool_support_at(&self, now: DateTime<Utc>) -> bool {
        self.supports_tools == Some(true)
            && self.tool_support_evidence.as_ref().is_some_and(|evidence| {
                evidence.source == "ollama_api_show_capabilities"
                    && self.provider_id == "ollama"
                    && evidence.requested_model == self.requested_model
                    && self.endpoint_ref.as_deref() == Some(evidence.endpoint_ref.as_str())
                    && evidence.observed_at <= now
                    && now.signed_duration_since(evidence.observed_at) <= TOOL_OBSERVATION_MAX_AGE
            })
    }

    pub fn label(&self) -> String {
        format!("{}/{}", self.provider_id, self.requested_model)
    }

    /// Whether usage costs real money per call (or cannot be shown not to).
    pub fn is_paid(&self) -> bool {
        matches!(
            self.billing,
            BillingClass::MeteredApi | BillingClass::Unknown
        )
    }

    /// Estimated USD for `workload`; `None` when there is no price to estimate
    /// from. Zero marginal for self-hosted and subscription by contract.
    pub fn estimated_cost(&self, workload: &Workload) -> Option<f64> {
        let p = self.price.as_ref()?;
        let input = p.input?;
        let output = p.output?;
        Some(input * workload.input_mtok + output * workload.output_mtok)
    }
}

fn hex_prefix(input: &str, bytes: usize) -> String {
    let digest = Sha256::digest(input.as_bytes());
    digest
        .iter()
        .take(bytes)
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Pure: the stable candidate id.
pub fn candidate_id_for(
    provider_id: &str,
    endpoint_ref: Option<&str>,
    requested_model: &str,
    billing: BillingClass,
    locality: AdapterLocality,
) -> String {
    let material = format!(
        "{provider_id}\u{1f}{}\u{1f}{requested_model}\u{1f}{}\u{1f}{}",
        endpoint_ref.unwrap_or(""),
        billing.as_str(),
        locality.as_str()
    );
    format!("cand-{}", hex_prefix(&material, 8))
}

// ── Contract classification (billing and locality from the adapter) ───────────

/// Whether an adapter contract proves local, self-hosted execution. Both halves
/// are required: a loopback endpoint is not proof of free usage, and a
/// self-hosted claim on a remote endpoint is not local.
pub fn contract_is_local(contract: &AdapterContract) -> bool {
    contract.locality == AdapterLocality::Local && contract.billing == BillingClass::SelfHosted
}

/// Pure: classify `provider` with `contracts` (keys lowercase). Uses the adapter
/// contract when one is registered; `fallback` (the legacy name rule) only when
/// no adapter is registered for that id. The bool says which path answered.
pub fn provider_is_local_with(
    contracts: &BTreeMap<String, AdapterContract>,
    provider: &str,
    fallback: impl Fn(&str) -> bool,
) -> (bool, ClassificationBasis) {
    match contracts.get(&provider.trim().to_ascii_lowercase()) {
        Some(contract) => (
            contract_is_local(contract),
            ClassificationBasis::AdapterContract,
        ),
        None => (fallback(provider), ClassificationBasis::NameFallback),
    }
}

/// How a local/remote answer was reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClassificationBasis {
    AdapterContract,
    NameFallback,
}

static CONTRACTS: LazyLock<RwLock<BTreeMap<String, AdapterContract>>> =
    LazyLock::new(|| RwLock::new(BTreeMap::new()));

/// Replace the process-wide adapter-contract cache (keys are lowercased). Set
/// by [`build_inventory`]; empty until then, in which case every provider falls
/// back to the legacy name rule.
pub fn set_contract_cache(contracts: BTreeMap<String, AdapterContract>) {
    let lowered = contracts
        .into_iter()
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v))
        .collect();
    if let Ok(mut guard) = CONTRACTS.write() {
        *guard = lowered;
    }
}

/// The cached adapter contract for `provider`, if one is registered.
pub fn contract_for(provider: &str) -> Option<AdapterContract> {
    CONTRACTS
        .read()
        .ok()
        .and_then(|g| g.get(&provider.trim().to_ascii_lowercase()).cloned())
}

/// Whether `provider` runs locally on self-hosted terms: the registered adapter's
/// contract decides; `fallback` (the legacy name rule) answers only when no
/// adapter is registered, and that is logged.
pub fn provider_is_local(provider: &str, fallback: impl Fn(&str) -> bool) -> bool {
    let (local, basis) = match CONTRACTS.read() {
        Ok(guard) => provider_is_local_with(&guard, provider, &fallback),
        Err(_) => (fallback(provider), ClassificationBasis::NameFallback),
    };
    if basis == ClassificationBasis::NameFallback {
        tracing::debug!(
            provider,
            local,
            "no adapter contract registered for this provider id; using the legacy name rule"
        );
    }
    local
}

// ── Build inputs ──────────────────────────────────────────────────────────────

/// One registered adapter, as the builder needs it.
#[derive(Debug, Clone)]
pub struct AdapterInput {
    pub id: String,
    pub provider_type: ProviderType,
    pub contract: AdapterContract,
    pub configured: bool,
    /// The adapter's own model list (`id`, context limit).
    pub known_models: Vec<(String, Option<usize>)>,
}

/// A configured `provider/model` pair retained with its role label.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinInput {
    pub label: String,
    pub provider: String,
    pub model: String,
}

/// Everything [`build_snapshot`] reads. Gathered by [`gather_inputs`]; built by
/// hand in tests.
#[derive(Debug, Clone, Default)]
pub struct InventoryInputs {
    pub adapters: Vec<AdapterInput>,
    pub discovered: BTreeMap<String, DiscoveredSnapshot>,
    pub pins: Vec<PinInput>,
    /// `(provider, model)` found installed on a local runtime.
    pub locally_installed: Vec<(String, String)>,
    /// Status of the local listing used for `locally_installed`. In production
    /// this ties availability to the exact loopback endpoint and observation
    /// time; `None` is retained for pure legacy fixtures.
    pub local_model_listing: Option<LocalModelListing>,
    /// Positive Ollama `/api/show` observations keyed by exact endpoint/model.
    pub tool_support_observations: Vec<OllamaToolSupportObservation>,
    /// Dated shipped metadata rows `(provider, model, context)`; only providers
    /// with a registered adapter are used.
    pub cached_metadata: Vec<(String, String, Option<usize>)>,
    /// Providers known to be unavailable right now (open circuit, probe failed).
    pub unavailable_providers: BTreeSet<String>,
    /// Routing-only: adapters configured only by compiled defaults
    /// (`ProviderDef::configured_only_by_defaults`). Their routes are
    /// configured only where an observation or a pin names the model.
    pub configured_by_default: BTreeSet<String>,
    /// Persisted graduation evidence: `(provider, model)` -> role labels.
    pub evidence_roles: BTreeMap<(String, String), Vec<String>>,
    pub price_snapshot_id: String,
    pub roster_version: String,
    pub now: Option<DateTime<Utc>>,
}

/// Metadata for the last local model-listing attempt. On failure, the model
/// names may be retained from an earlier successful response so configured
/// models remain visible, while `succeeded = false` keeps them Unknown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalModelListing {
    pub endpoint_ref: String,
    pub observed_at: DateTime<Utc>,
    pub succeeded: bool,
}

impl LocalModelListing {
    fn is_fresh_for(&self, endpoint_ref: Option<&str>, now: DateTime<Utc>) -> bool {
        self.succeeded
            && endpoint_ref == Some(self.endpoint_ref.as_str())
            && self.observed_at <= now
            && now.signed_duration_since(self.observed_at) <= LOCAL_MODEL_OBSERVATION_MAX_AGE
    }
}

/// An immutable, versioned inventory. Built once by [`build_snapshot`]; a change
/// to config, endpoint, model list, billing or evidence produces a NEW snapshot
/// with a different `snapshot_id`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InventorySnapshot {
    snapshot_id: String,
    built_at: DateTime<Utc>,
    price_snapshot_id: String,
    roster_version: String,
    candidates: Vec<ModelCandidate>,
    /// Configured role/session pins captured when this snapshot was built.
    /// Older serialized snapshots did not carry labeled pins.
    #[serde(default)]
    pins: Vec<PinInput>,
    #[serde(default)]
    local_model_listing: Option<LocalModelListing>,
}

impl InventorySnapshot {
    pub fn snapshot_id(&self) -> &str {
        &self.snapshot_id
    }
    pub fn built_at(&self) -> DateTime<Utc> {
        self.built_at
    }
    pub fn price_snapshot_id(&self) -> &str {
        &self.price_snapshot_id
    }
    pub fn roster_version(&self) -> &str {
        &self.roster_version
    }
    pub fn candidates(&self) -> &[ModelCandidate] {
        &self.candidates
    }
    /// Role-labeled configured pins captured with this snapshot.
    pub fn pins(&self) -> &[PinInput] {
        &self.pins
    }

    fn local_listing_expired_since_build(&self, now: DateTime<Utc>) -> bool {
        let Some(listing) = self
            .local_model_listing
            .as_ref()
            .filter(|listing| listing.succeeded)
        else {
            return false;
        };
        let deadline = listing.observed_at + LOCAL_MODEL_OBSERVATION_MAX_AGE;
        self.built_at < deadline
            && now > deadline
            && self.candidates.iter().any(|candidate| {
                candidate
                    .sources
                    .contains(&CandidateSource::LocallyInstalled)
            })
    }

    fn expired_for_decision(&self, now: DateTime<Utc>) -> bool {
        let metadata_expired = self.built_at > now
            || now.signed_duration_since(self.built_at) > DECISION_SNAPSHOT_MAX_AGE;
        metadata_expired || self.local_listing_expired_since_build(now)
    }
    pub fn candidate(&self, candidate_id: &str) -> Option<&ModelCandidate> {
        self.candidates
            .iter()
            .find(|c| c.candidate_id == candidate_id)
    }
    /// The candidate for an exact `provider`/`model` route (or one merged into
    /// it as an alias).
    pub fn find(&self, provider: &str, model: &str) -> Option<&ModelCandidate> {
        let label = format!("{provider}/{model}");
        self.candidates
            .iter()
            .find(|c| c.provider_id == provider && c.requested_model == model)
            .or_else(|| self.candidates.iter().find(|c| c.aliases.contains(&label)))
    }
    /// Providers explicitly pinned for coding work (plus the active session):
    /// the default paid authorization. Chat and voice pins are visible model
    /// awareness facts, but do not authorize automatic coding spend.
    pub fn pinned_providers(&self) -> BTreeSet<String> {
        self.candidates
            .iter()
            .filter(|c| c.sources.contains(&CandidateSource::RolePin))
            .filter(|candidate| {
                self.pins.iter().any(|pin| {
                    pin.provider == candidate.provider_id
                        && pin.model == candidate.requested_model
                        && pin_authorizes_coding_spend(&pin.label)
                })
            })
            .map(|c| c.provider_id.clone())
            .collect()
    }
}

fn pin_authorizes_coding_spend(label: &str) -> bool {
    matches!(
        label,
        "session"
            | "harness"
            | "worker_escalation"
            | "reproducer"
            | "orchestrator_decomposition"
            | "edit"
            | "hard"
            | "mechanical"
            | "local"
            | "review"
            | "pack_edit"
            | "pack_hard"
            | "pack_mechanical"
            | "pack_local"
            | "pack_review"
    ) || WorkflowRole::all()
        .iter()
        .any(|role| role.as_str() == label)
}

#[derive(Default)]
struct Raw {
    sources: BTreeSet<CandidateSource>,
    context: Option<usize>,
    availability: Option<(Availability, Option<DateTime<Utc>>)>,
}

impl Raw {
    fn note_availability(&mut self, availability: Availability, at: Option<DateTime<Utc>>) {
        let better = match &self.availability {
            None => true,
            Some((existing, existing_at)) => {
                availability.rank() > existing.rank()
                    || (availability.rank() == existing.rank() && at > *existing_at)
            }
        };
        if better {
            self.availability = Some((availability, at));
        }
    }
}

fn raw_entry<'a>(
    raw: &'a mut BTreeMap<(String, String), Raw>,
    provider: &str,
    model: &str,
) -> &'a mut Raw {
    raw.entry((provider.to_string(), model.to_string()))
        .or_default()
}

fn nonzero(ctx: Option<usize>) -> Option<usize> {
    ctx.filter(|c| *c > 0)
}

fn graduated_role_names(
    roles: &BTreeMap<String, super::capability_directory::RoleEvidence>,
) -> Vec<String> {
    roles
        .iter()
        .filter(|(_, evidence)| evidence.graduated())
        .map(|(role, _)| role.clone())
        .collect()
}

/// Pure: build an immutable snapshot. `price` is the injected price lookup
/// (production passes the canonical price service, tests a fixture).
pub fn build_snapshot(
    inputs: InventoryInputs,
    price: &dyn Fn(&str, &str) -> Option<Pricing>,
) -> InventorySnapshot {
    let now = inputs.now.unwrap_or_else(Utc::now);
    let adapters: BTreeMap<&str, &AdapterInput> =
        inputs.adapters.iter().map(|a| (a.id.as_str(), a)).collect();

    // 1. Union every source into one record per (provider, model).
    let mut raw: BTreeMap<(String, String), Raw> = BTreeMap::new();

    for (provider, snapshot) in &inputs.discovered {
        if !adapters.contains_key(provider.as_str()) {
            continue;
        }
        // Ollama's stored discovery is not bound to the endpoint at which it
        // was observed. It remains useful for visibility/context, but cannot
        // establish current availability after OLLAMA_HOST may have changed.
        let fresh = provider != "ollama" && discovered_is_fresh(snapshot.last_updated_at, now);
        for m in &snapshot.models {
            let r = raw_entry(&mut raw, provider, &m.id);
            r.sources.insert(CandidateSource::ProviderAdvertised);
            r.context = r.context.or(nonzero(m.context_limit));
            r.note_availability(
                if fresh {
                    Availability::Available
                } else {
                    Availability::Unknown
                },
                Some(snapshot.last_updated_at),
            );
        }
    }
    for (provider, model) in &inputs.locally_installed {
        let r = raw_entry(&mut raw, provider, model);
        r.sources.insert(CandidateSource::LocallyInstalled);
        let availability = match inputs.local_model_listing.as_ref() {
            Some(listing) => {
                let endpoint = adapters
                    .get(provider.as_str())
                    .and_then(|adapter| adapter.contract.endpoint.as_deref());
                (
                    if listing.is_fresh_for(endpoint, now) {
                        Availability::Available
                    } else {
                        Availability::Unknown
                    },
                    Some(listing.observed_at),
                )
            }
            None => (Availability::Available, Some(now)),
        };
        r.note_availability(availability.0, availability.1);
    }
    for pin in &inputs.pins {
        let r = raw_entry(&mut raw, &pin.provider, &pin.model);
        r.sources.insert(CandidateSource::RolePin);
    }
    for adapter in &inputs.adapters {
        let source = if adapter.provider_type == ProviderType::Custom {
            CandidateSource::UserEntry
        } else {
            CandidateSource::CachedMetadata
        };
        for (model, ctx) in &adapter.known_models {
            let r = raw_entry(&mut raw, &adapter.id, model);
            r.sources.insert(source);
            r.context = r.context.or(nonzero(*ctx));
        }
    }
    for (provider, model, ctx) in &inputs.cached_metadata {
        if !adapters.contains_key(provider.as_str()) {
            continue;
        }
        let r = raw_entry(&mut raw, provider, model);
        r.sources.insert(CandidateSource::CachedMetadata);
        r.context = r.context.or(nonzero(*ctx));
    }

    // 2. One candidate per record.
    let unregistered = AdapterContract {
        billing: BillingClass::Unknown,
        locality: AdapterLocality::Unknown,
        auth: AdapterAuth::Unknown,
        is_cli: false,
        endpoint: None,
    };
    let mut by_id: BTreeMap<String, ModelCandidate> = BTreeMap::new();
    for ((provider, model), r) in raw {
        let adapter = adapters.get(provider.as_str());
        let registered = adapter.is_some();
        let adapter_contract = adapter.map(|a| &a.contract).unwrap_or(&unregistered);
        // A pin or cached catalogue can name an Ollama proxy even though
        // installation discovery excluded it. Never inherit the daemon's $0
        // self-hosted contract for that deployment.
        let cloud_proxy = (provider.eq_ignore_ascii_case("ollama")
            && crate::providers::ollama::is_cloud_model_name(&model))
        .then(|| AdapterContract {
            billing: BillingClass::Unknown,
            locality: AdapterLocality::Remote,
            ..adapter_contract.clone()
        });
        let contract = cloud_proxy.as_ref().unwrap_or(adapter_contract);
        let provider_type = adapter
            .map(|a| a.provider_type)
            .unwrap_or(ProviderType::Custom);
        let configured = adapter.map(|a| a.configured).unwrap_or(false);
        // A local, self-hosted adapter's own catalogue is not evidence that a
        // model is present. Only an installed listing, an advertisement, a
        // user entry or a pin keeps such a route configured. Use the source
        // adapter here, even if a cloud tag overrides deployment billing.
        let configured = configured
            && !(contract_is_local(adapter_contract)
                && r.sources
                    .iter()
                    .all(|source| *source == CandidateSource::CachedMetadata));
        // Routing-only backstop (Settings unchanged): an adapter configured
        // only by compiled defaults routes a model only where an observation
        // (an installed listing, a fresh advertisement) or a pin names it.
        let observed_or_pinned = r.sources.iter().any(|source| {
            matches!(
                source,
                CandidateSource::LocallyInstalled | CandidateSource::RolePin
            )
        }) || (r.sources.contains(&CandidateSource::ProviderAdvertised)
            && r.availability.map(|(availability, _)| availability)
                == Some(Availability::Available));
        let configured =
            configured && (!inputs.configured_by_default.contains(&provider) || observed_or_pinned);
        let authenticated = if !registered {
            None
        } else {
            match contract.auth {
                AdapterAuth::Session => None,
                AdapterAuth::Keyless => Some(true),
                AdapterAuth::ApiKey | AdapterAuth::Unknown => Some(configured),
            }
        };

        let (price_value, price_status) = match contract.billing {
            BillingClass::Unknown if cloud_proxy.is_some() => (None, PriceStatus::Unpriced),
            BillingClass::SelfHosted => (
                Some(zero_price("contract:self_hosted")),
                PriceStatus::Priced,
            ),
            BillingClass::Subscription => (
                Some(zero_price("contract:subscription")),
                PriceStatus::Priced,
            ),
            BillingClass::MeteredApi | BillingClass::Unknown => match price(&provider, &model) {
                Some(p) if p.input.is_some() && p.output.is_some() => (
                    Some(CandidatePrice {
                        input: p.input,
                        output: p.output,
                        cache_read: p.cache_read,
                        cache_write: p.cache_write,
                        reasoning: None,
                        snapshot_id: inputs.price_snapshot_id.clone(),
                    }),
                    PriceStatus::Priced,
                ),
                _ => (None, PriceStatus::Unpriced),
            },
        };

        let (availability, observed) = if inputs.unavailable_providers.contains(&provider) {
            (Availability::Unavailable, Some(now))
        } else {
            r.availability.unwrap_or((Availability::Unknown, None))
        };

        let evidence_roles = inputs
            .evidence_roles
            .get(&(provider.clone(), model.clone()))
            .cloned()
            .unwrap_or_default();
        let role_evidence = RoleEvidenceSummary {
            kb_rated: super::knowledge::lookup(&provider, &model).is_some(),
            evidence_roles,
        };

        let endpoint_ref = contract.endpoint.clone();
        let tool_support_evidence = inputs
            .tool_support_observations
            .iter()
            .find(|observation| {
                observation.provider_id == provider
                    && observation.requested_model == model
                    && endpoint_ref.as_deref() == Some(observation.endpoint_ref.as_str())
                    && observation.source == "ollama_api_show_capabilities"
                    && observation.observed_at <= now
                    && now.signed_duration_since(observation.observed_at)
                        <= TOOL_OBSERVATION_MAX_AGE
            })
            .map(|observation| ToolSupportEvidence {
                source: observation.source.clone(),
                endpoint_ref: observation.endpoint_ref.clone(),
                requested_model: observation.requested_model.clone(),
                observed_at: observation.observed_at,
            });
        let candidate_id = candidate_id_for(
            &provider,
            endpoint_ref.as_deref(),
            &model,
            contract.billing,
            contract.locality,
        );
        let enforceable = role_model_is_enforceable(&RoleModel {
            provider: provider.clone(),
            model: model.clone(),
        });
        by_id.insert(
            candidate_id.clone(),
            ModelCandidate {
                candidate_id,
                provider_id: provider.clone(),
                provider_kind: provider_kind(provider_type, contract),
                is_declarative: matches!(
                    provider_type,
                    ProviderType::Declarative | ProviderType::Custom
                ),
                adapter_registered: registered,
                endpoint_ref,
                requested_model: model,
                served_model_observed: None,
                aliases: Vec::new(),
                price: price_value,
                price_status,
                billing: contract.billing,
                locality: contract.locality,
                auth_mode: contract.auth,
                configured,
                authenticated,
                availability,
                availability_observed_at: observed,
                context_limit: r.context,
                supports_tools: tool_support_evidence.as_ref().map(|_| true),
                tool_support_evidence,
                model_enforceable: enforceable,
                role_evidence: Some(role_evidence),
                sources: r.sources.into_iter().collect(),
            },
        );
    }

    // 3. Merge only equivalent observational duplicates. Configured adapters
    // and explicit role pins retain their provider/model identity even when
    // endpoint, model, and billing match, because their credential handling
    // and request semantics may differ. Unconfigured, unpinned observations
    // merge only when endpoint, model, and billing all match; similar names
    // alone never establish equivalence.
    let mut ordered: Vec<ModelCandidate> = by_id.into_values().collect();
    ordered.sort_by(|a, b| {
        a.is_declarative
            .cmp(&b.is_declarative)
            .then_with(|| a.provider_id.cmp(&b.provider_id))
            .then_with(|| a.requested_model.cmp(&b.requested_model))
    });
    let mut merged: Vec<ModelCandidate> = Vec::with_capacity(ordered.len());
    for cand in ordered {
        // Keep configured and explicitly pinned provider/model identities as
        // independent routes. Even when two adapters claim the same endpoint,
        // their credential handling and provider-specific request semantics
        // may differ; collapsing them would lose the exact identity needed for
        // paid authorization and could make the representative route inherit
        // another adapter's configured/authenticated state. Only merge
        // unconfigured, unpinned observational duplicates.
        let candidate_identity_sensitive =
            cand.configured || cand.sources.contains(&CandidateSource::RolePin);
        let twin = if candidate_identity_sensitive {
            None
        } else {
            cand.endpoint_ref.as_ref().and_then(|endpoint| {
                merged.iter().position(|existing| {
                    !existing.configured
                        && !existing.sources.contains(&CandidateSource::RolePin)
                        && existing.endpoint_ref.as_ref() == Some(endpoint)
                        && existing.requested_model == cand.requested_model
                        && existing.billing == cand.billing
                })
            })
        };
        match twin {
            Some(i) => {
                let keep = &mut merged[i];
                let label = cand.label();
                if !keep.aliases.contains(&label) {
                    keep.aliases.push(label);
                }
                keep.configured |= cand.configured;
                if keep.authenticated != Some(true) && cand.authenticated == Some(true) {
                    keep.authenticated = Some(true);
                }
                if cand.availability.rank() > keep.availability.rank() {
                    keep.availability = cand.availability;
                    keep.availability_observed_at = cand.availability_observed_at;
                }
                keep.context_limit = keep.context_limit.or(cand.context_limit);
                for s in cand.sources {
                    if !keep.sources.contains(&s) {
                        keep.sources.push(s);
                    }
                }
                keep.sources.sort();
            }
            None => merged.push(cand),
        }
    }
    merged.sort_by(|a, b| {
        a.provider_id
            .cmp(&b.provider_id)
            .then_with(|| a.requested_model.cmp(&b.requested_model))
            .then_with(|| a.candidate_id.cmp(&b.candidate_id))
    });
    let mut pins = inputs.pins.clone();
    pins.sort_by(|a, b| {
        a.label
            .cmp(&b.label)
            .then_with(|| a.provider.cmp(&b.provider))
            .then_with(|| a.model.cmp(&b.model))
    });
    pins.dedup();

    // 4. Version it. The id covers every decision-relevant field and excludes
    // observation timestamps, so refreshing unchanged evidence does not
    // churn the id. Capability value and evidence identity are decision-relevant.
    let mut material = format!(
        "{}\u{1e}{}",
        inputs.price_snapshot_id, inputs.roster_version
    );
    material.push_str("\u{1e}pins:");
    material.push_str(&serde_json::to_string(&pins).unwrap_or_default());
    for c in &merged {
        material.push_str(&format!(
            "\u{1e}{}|{:?}|{:?}|{:?}|{:?}|{:?}|{}|{:?}|{}|{:?}|{:?}|{:?}",
            c.candidate_id,
            c.availability,
            c.authenticated,
            c.price_status,
            c.price
                .as_ref()
                .map(|p| (p.input, p.output, p.cache_read, p.cache_write)),
            c.context_limit,
            c.configured,
            c.role_evidence,
            c.model_enforceable,
            c.sources,
            c.supports_tools,
            c.tool_support_evidence.as_ref().map(|evidence| {
                (
                    evidence.source.as_str(),
                    evidence.endpoint_ref.as_str(),
                    evidence.requested_model.as_str(),
                )
            }),
        ));
    }
    InventorySnapshot {
        snapshot_id: format!("inv-{}", hex_prefix(&material, 8)),
        built_at: now,
        price_snapshot_id: inputs.price_snapshot_id,
        roster_version: inputs.roster_version,
        candidates: merged,
        pins,
        local_model_listing: inputs.local_model_listing,
    }
}

fn zero_price(snapshot_id: &str) -> CandidatePrice {
    CandidatePrice {
        input: Some(0.0),
        output: Some(0.0),
        cache_read: Some(0.0),
        cache_write: Some(0.0),
        reasoning: None,
        snapshot_id: snapshot_id.to_string(),
    }
}

// ── Eligibility ───────────────────────────────────────────────────────────────

/// Why a present candidate may not be used for a node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExclusionReason {
    AuthMissing,
    Unavailable,
    NotAuthorized,
    ModelUnenforceable,
    ContextTooSmall,
    PriceUnknown,
    RoleUnrated,
    LocalityForbidden,
    BudgetExceeded,
}

impl ExclusionReason {
    pub fn as_str(self) -> &'static str {
        match self {
            ExclusionReason::AuthMissing => "auth_missing",
            ExclusionReason::Unavailable => "unavailable",
            ExclusionReason::NotAuthorized => "not_authorized",
            ExclusionReason::ModelUnenforceable => "model_unenforceable",
            ExclusionReason::ContextTooSmall => "context_too_small",
            ExclusionReason::PriceUnknown => "price_unknown",
            ExclusionReason::RoleUnrated => "role_unrated",
            ExclusionReason::LocalityForbidden => "locality_forbidden",
            ExclusionReason::BudgetExceeded => "budget_exceeded",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Exclusion {
    pub candidate_id: String,
    pub reason: ExclusionReason,
    pub detail: String,
}

/// Who may spend on paid providers for automatic selection.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum PaidAuthorization {
    /// Only the providers of pinned roles (and the session model).
    #[default]
    PinnedRolesOnly,
    AllowList(BTreeSet<String>),
    AllowAll,
}

/// Pure: parse [`KEY_PAID_PROVIDERS_AUTHORIZED`]. Unset/blank is the default;
/// `*` authorises everything; otherwise a comma-separated provider list.
pub fn parse_paid_authorization(raw: Option<&str>) -> PaidAuthorization {
    let raw = raw.map(str::trim).unwrap_or("");
    if raw.is_empty() {
        return PaidAuthorization::PinnedRolesOnly;
    }
    if raw == "*" {
        return PaidAuthorization::AllowAll;
    }
    let set: BTreeSet<String> = raw
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if set.is_empty() {
        PaidAuthorization::PinnedRolesOnly
    } else {
        PaidAuthorization::AllowList(set)
    }
}

/// Read [`KEY_PAID_PROVIDERS_AUTHORIZED`] from config (thin IO wrapper).
pub fn load_paid_authorization() -> PaidAuthorization {
    let raw = crate::config::Config::global()
        .get_param::<String>(KEY_PAID_PROVIDERS_AUTHORIZED)
        .ok();
    parse_paid_authorization(raw.as_deref())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LocalityRequirement {
    #[default]
    Any,
    /// Only a candidate whose adapter proves local execution.
    LocalOnly,
}

/// The node's hard constraints and the selection mode.
#[derive(Debug, Clone)]
pub struct EligibilityConstraints {
    pub role: Option<WorkflowRole>,
    /// True for automatic selection (price and role-evidence gates apply). False
    /// for an explicit pin or authorised experiment: only the hard checks apply.
    pub automatic: bool,
    pub min_context: Option<usize>,
    pub locality: LocalityRequirement,
    pub paid: PaidAuthorization,
    /// Blended `input + output` USD per MTok ceiling.
    pub max_blended_usd_per_mtok: Option<f64>,
    /// Treat an unconfirmed availability as `unavailable` (benchmark snapshots).
    pub require_confirmed_availability: bool,
    /// Accept an explicitly approved estimated price in automatic selection.
    pub allow_estimated_price: bool,
}

impl Default for EligibilityConstraints {
    fn default() -> Self {
        Self {
            role: None,
            automatic: true,
            min_context: None,
            locality: LocalityRequirement::Any,
            paid: PaidAuthorization::PinnedRolesOnly,
            max_blended_usd_per_mtok: None,
            require_confirmed_availability: false,
            allow_estimated_price: false,
        }
    }
}

impl EligibilityConstraints {
    /// The same constraints for an explicit pin: hard checks only.
    pub fn for_explicit_choice(&self) -> Self {
        Self {
            automatic: false,
            ..self.clone()
        }
    }
}

/// The complete considered set for one node, with explicit reasons.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EligibilityResult {
    pub considered: Vec<String>,
    pub eligible: Vec<String>,
    pub exclusions: Vec<Exclusion>,
}

impl EligibilityResult {
    pub fn reasons_for(&self, candidate_id: &str) -> Vec<ExclusionReason> {
        self.exclusions
            .iter()
            .filter(|e| e.candidate_id == candidate_id)
            .map(|e| e.reason)
            .collect()
    }
}

impl InventorySnapshot {
    /// Every reason `cand` may not serve a node under `c`. Empty = eligible.
    pub fn exclusions_for(
        &self,
        cand: &ModelCandidate,
        c: &EligibilityConstraints,
    ) -> Vec<Exclusion> {
        self.exclusions_for_with(cand, c, &crate::config::worker_probe::off_snapshot())
    }

    /// [`Self::exclusions_for`] against an off list read once for a whole
    /// considered set.
    fn exclusions_for_with(
        &self,
        cand: &ModelCandidate,
        c: &EligibilityConstraints,
        off: &crate::config::worker_probe::OffSnapshot,
    ) -> Vec<Exclusion> {
        let mut out = Vec::new();
        let mut add = |reason: ExclusionReason, detail: String| {
            out.push(Exclusion {
                candidate_id: cand.candidate_id.clone(),
                reason,
                detail,
            });
        };

        // The owner turned this coding tool off (a CLI-backed provider): it is not
        // in the router's usable inventory, for a pin or an automatic pick alike.
        if crate::config::worker_probe::provider_turned_off(&cand.provider_id, off) {
            add(
                ExclusionReason::Unavailable,
                format!(
                    "{} is turned off (Manage in the Coding subscriptions card turns it back on)",
                    cand.provider_id
                ),
            );
        }
        if cand.authenticated == Some(false) {
            add(
                ExclusionReason::AuthMissing,
                format!(
                    "{} is not configured ({:?} auth)",
                    cand.provider_id, cand.auth_mode
                ),
            );
        }
        match cand.availability {
            Availability::Unavailable => add(
                ExclusionReason::Unavailable,
                format!("{} reported unavailable", cand.provider_id),
            ),
            Availability::Unknown if c.require_confirmed_availability => add(
                ExclusionReason::Unavailable,
                "availability_unconfirmed: no fresh observation".to_string(),
            ),
            _ => {}
        }
        if cand.is_paid() {
            let authorised = match &c.paid {
                PaidAuthorization::AllowAll => true,
                PaidAuthorization::AllowList(set) => set.contains(&cand.provider_id),
                PaidAuthorization::PinnedRolesOnly => {
                    self.pinned_providers().contains(&cand.provider_id)
                }
            };
            if !authorised {
                add(
                    ExclusionReason::NotAuthorized,
                    format!(
                        "paid provider {} is not authorised for this run",
                        cand.provider_id
                    ),
                );
            }
        }
        if !cand.model_enforceable {
            add(
                ExclusionReason::ModelUnenforceable,
                "this adapter cannot verifiably enforce the requested model".to_string(),
            );
        }
        if let (Some(min), Some(have)) = (c.min_context, cand.context_limit) {
            if have < min {
                add(
                    ExclusionReason::ContextTooSmall,
                    format!("context {have} < required {min}"),
                );
            }
        }
        if c.locality == LocalityRequirement::LocalOnly && cand.locality != AdapterLocality::Local {
            add(
                ExclusionReason::LocalityForbidden,
                format!("locality is {}, local required", cand.locality.as_str()),
            );
        }
        if let Some(ceiling) = c.max_blended_usd_per_mtok {
            match cand.price.as_ref().and_then(|p| Some(p.input? + p.output?)) {
                Some(blended) if blended > ceiling => add(
                    ExclusionReason::BudgetExceeded,
                    format!("blended {blended:.2} USD/MTok > ceiling {ceiling:.2}"),
                ),
                None if cand.is_paid() => add(
                    ExclusionReason::BudgetExceeded,
                    "price unknown, so cost cannot be shown to fit the ceiling".to_string(),
                ),
                _ => {}
            }
        }
        if c.automatic {
            let price_ok = cand.price_status == PriceStatus::Priced
                || (cand.price_status == PriceStatus::Estimated && c.allow_estimated_price);
            if cand.is_paid() && !price_ok {
                add(
                    ExclusionReason::PriceUnknown,
                    format!("no verified price for {}", cand.label()),
                );
            }
            if let Some(role) = c.role {
                let rated = cand
                    .role_evidence
                    .as_ref()
                    .map(|e| e.rates(role))
                    .unwrap_or(false);
                if !rated {
                    add(
                        ExclusionReason::RoleUnrated,
                        format!(
                            "no evidence or knowledge-base row for role {}",
                            role.as_str()
                        ),
                    );
                }
            }
        }
        out
    }

    /// The considered set for a node: every candidate, with the eligible subset
    /// and an explicit exclusion per failed check. Never drops a candidate.
    pub fn eligible_for(&self, c: &EligibilityConstraints) -> EligibilityResult {
        let mut eligible = Vec::new();
        let mut exclusions = Vec::new();
        let off = crate::config::worker_probe::off_snapshot();
        for cand in &self.candidates {
            let ex = self.exclusions_for_with(cand, c, &off);
            if ex.is_empty() {
                eligible.push(cand.candidate_id.clone());
            } else {
                exclusions.extend(ex);
            }
        }
        EligibilityResult {
            considered: self
                .candidates
                .iter()
                .map(|c| c.candidate_id.clone())
                .collect(),
            eligible,
            exclusions,
        }
    }
}

// ── Precedence: one function ──────────────────────────────────────────────────

/// Where a resolved route came from. Order here is the precedence order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum PinLevel {
    /// An explicit task/run pin.
    RunPin,
    /// An explicit operator role pin (`PERMAGENT_ROLE_*`).
    OperatorPin,
    /// An enabled and promoted per-site policy. Hook only: nothing supplies one
    /// yet.
    SitePolicy,
    /// The frozen deterministic derived role map.
    DerivedMap,
    /// The session model, only where eligible.
    SessionModel,
}

impl PinLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            PinLevel::RunPin => "run_pin",
            PinLevel::OperatorPin => "operator_pin",
            PinLevel::SitePolicy => "site_policy",
            PinLevel::DerivedMap => "derived_map",
            PinLevel::SessionModel => "session_model",
        }
    }

    fn is_explicit(self) -> bool {
        matches!(
            self,
            PinLevel::RunPin | PinLevel::OperatorPin | PinLevel::SitePolicy
        )
    }
}

/// The candidate models offered at each precedence level for one node.
#[derive(Debug, Clone, Default)]
pub struct RolePins {
    pub run_pin: Option<RoleModel>,
    pub operator_pin: Option<RoleModel>,
    pub site_policy: Option<RoleModel>,
    pub derived: Option<RoleModel>,
    pub session: Option<RoleModel>,
    /// An operator-declared fallback, used only when an explicit pin is invalid.
    pub declared_fallback: Option<RoleModel>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedRoute {
    pub level: PinLevel,
    pub model: RoleModel,
    pub candidate_id: String,
    /// True when an invalid explicit pin was replaced by the operator-declared
    /// fallback. Never set by a silent switch.
    pub used_declared_fallback: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RouteError {
    /// An explicit pin could not be honoured. Visible; never a silent switch to
    /// another vendor.
    InvalidPin {
        level: PinLevel,
        model: RoleModel,
        not_in_inventory: bool,
        reasons: Vec<Exclusion>,
    },
    /// Nothing at any level was eligible. Typed; never a fabricated anchor.
    NoRoute { skipped: Vec<(PinLevel, String)> },
}

impl std::fmt::Display for RouteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RouteError::InvalidPin {
                level,
                model,
                not_in_inventory,
                reasons,
            } => {
                write!(
                    f,
                    "{} {}/{} cannot be used",
                    level.as_str(),
                    model.provider,
                    model.model
                )?;
                if *not_in_inventory {
                    write!(f, ": not in the model inventory")?;
                }
                for r in reasons {
                    write!(f, "; {} ({})", r.reason.as_str(), r.detail)?;
                }
                Ok(())
            }
            RouteError::NoRoute { skipped } => {
                write!(f, "no eligible route")?;
                for (level, why) in skipped {
                    write!(f, "; {}: {why}", level.as_str())?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for RouteError {}

/// Precedence, enforced in ONE place: explicit task/run pin, explicit operator
/// role pin, enabled+promoted per-site policy (hook), frozen derived role map,
/// then the session model if eligible. Hard checks (authentication,
/// availability, authorisation, model enforcement, context, locality, budget)
/// apply at every level; the automatic-selection gates (price, role evidence)
/// do not, because each level here is an explicit or frozen choice.
///
/// An invalid explicit pin is `Err(InvalidPin)` unless the operator declared a
/// fallback that passes the same checks, and then the result says so. The derived
/// and session levels fall through when ineligible. An empty result is
/// `Err(NoRoute)`.
pub fn resolve_role_candidate(
    snapshot: &InventorySnapshot,
    constraints: &EligibilityConstraints,
    pins: &RolePins,
) -> Result<ResolvedRoute, RouteError> {
    let hard = constraints.for_explicit_choice();
    let levels = [
        (PinLevel::RunPin, &pins.run_pin),
        (PinLevel::OperatorPin, &pins.operator_pin),
        (PinLevel::SitePolicy, &pins.site_policy),
        (PinLevel::DerivedMap, &pins.derived),
        (PinLevel::SessionModel, &pins.session),
    ];
    let mut skipped: Vec<(PinLevel, String)> = Vec::new();
    for (level, offered) in levels {
        let Some(model) = offered else { continue };
        let found = snapshot.find(&model.provider, &model.model);
        let verdict = match found {
            Some(cand) => {
                let reasons = snapshot.exclusions_for(cand, &hard);
                if reasons.is_empty() {
                    return Ok(ResolvedRoute {
                        level,
                        model: model.clone(),
                        candidate_id: cand.candidate_id.clone(),
                        used_declared_fallback: false,
                    });
                }
                (false, reasons)
            }
            None => (true, Vec::new()),
        };
        let (not_in_inventory, reasons) = verdict;
        if level.is_explicit() {
            if let Some(fallback) = &pins.declared_fallback {
                if let Some(cand) = snapshot.find(&fallback.provider, &fallback.model) {
                    if snapshot.exclusions_for(cand, &hard).is_empty() {
                        return Ok(ResolvedRoute {
                            level,
                            model: fallback.clone(),
                            candidate_id: cand.candidate_id.clone(),
                            used_declared_fallback: true,
                        });
                    }
                }
            }
            return Err(RouteError::InvalidPin {
                level,
                model: model.clone(),
                not_in_inventory,
                reasons,
            });
        }
        let why = if not_in_inventory {
            "not in the model inventory".to_string()
        } else {
            reasons
                .iter()
                .map(|r| r.reason.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        };
        skipped.push((level, why));
    }
    Err(RouteError::NoRoute { skipped })
}

// ── Ladder as a ranking view ──────────────────────────────────────────────────

/// The workload a cost estimate is for, in millions of tokens.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Workload {
    pub input_mtok: f64,
    pub output_mtok: f64,
}

impl Workload {
    /// The legacy 1M-in/1M-out reference. A labelled display heuristic, not a
    /// task-cost objective.
    pub const REFERENCE: Workload = Workload {
        input_mtok: 1.0,
        output_mtok: 1.0,
    };
}

#[derive(Debug, Clone, PartialEq)]
pub struct LadderRung {
    pub candidate_id: String,
    pub provider_id: String,
    pub requested_model: String,
    pub estimated_cost_usd: f64,
    pub billing: BillingClass,
}

/// The ladder as a ranking view over the eligible inventory. Native, local and
/// subscription candidates and models above any anchor's price are all included.
#[derive(Debug, Clone, PartialEq)]
pub struct InventoryLadder {
    pub workload: Workload,
    /// Eligible candidates, cheapest estimated cost first.
    pub rungs: Vec<LadderRung>,
    /// The requested anchor's candidate id, only when that candidate is eligible.
    pub anchor: Option<String>,
    /// Plain statement of the anchor situation (empty when no anchor requested).
    pub anchor_note: String,
    pub exclusions: Vec<Exclusion>,
}

impl InventorySnapshot {
    /// Rank the eligible inventory by estimated cost for `workload`. `anchor` is
    /// an optional `(provider, model)`: it is never assumed available. If it is
    /// not eligible the ladder has no anchor and `anchor_note` says why; nothing
    /// is added to stand in for it.
    pub fn ladder_view(
        &self,
        constraints: &EligibilityConstraints,
        workload: Workload,
        anchor: Option<(&str, &str)>,
    ) -> InventoryLadder {
        let result = self.eligible_for(constraints);
        let mut rungs: Vec<LadderRung> = result
            .eligible
            .iter()
            .filter_map(|id| self.candidate(id))
            .filter_map(|c| {
                Some(LadderRung {
                    candidate_id: c.candidate_id.clone(),
                    provider_id: c.provider_id.clone(),
                    requested_model: c.requested_model.clone(),
                    estimated_cost_usd: c.estimated_cost(&workload)?,
                    billing: c.billing,
                })
            })
            .collect();
        rungs.sort_by(|a, b| {
            a.estimated_cost_usd
                .total_cmp(&b.estimated_cost_usd)
                .then_with(|| a.provider_id.cmp(&b.provider_id))
                .then_with(|| a.requested_model.cmp(&b.requested_model))
        });

        let (anchor_id, anchor_note) = match anchor {
            None => (None, String::new()),
            Some((provider, model)) => match self.find(provider, model) {
                None => (
                    None,
                    format!("no anchor: {provider}/{model} is not in the inventory"),
                ),
                Some(c) if result.eligible.contains(&c.candidate_id) => (
                    Some(c.candidate_id.clone()),
                    format!("anchor {provider}/{model}"),
                ),
                Some(c) => {
                    let why = result
                        .reasons_for(&c.candidate_id)
                        .iter()
                        .map(|r| r.as_str())
                        .collect::<Vec<_>>()
                        .join(", ");
                    (
                        None,
                        format!("no anchor: {provider}/{model} is not eligible ({why})"),
                    )
                }
            },
        };
        InventoryLadder {
            workload,
            rungs,
            anchor: anchor_id,
            anchor_note,
            exclusions: result.exclusions,
        }
    }
}

// ── Capability cards without a knowledge-base row ─────────────────────────────

/// A capability card for a candidate. Unknown strengths are `None`, never zero
/// and never a family guess, so a model with no knowledge-base row is still
/// enumerable and measurable.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InventoryCapabilityCard {
    pub candidate_id: String,
    pub provider: String,
    pub model: String,
    pub orchestration_strength: Option<f64>,
    pub edit_format_reliability: Option<f64>,
    pub context_window: Option<usize>,
    pub evidence_roles: Vec<String>,
    /// True when no knowledge-base row and no evidence back this card.
    pub unrated: bool,
}

impl ModelCandidate {
    pub fn capability_card(&self) -> InventoryCapabilityCard {
        let row = super::knowledge::lookup(&self.provider_id, &self.requested_model);
        let evidence_roles = self
            .role_evidence
            .as_ref()
            .map(|e| e.evidence_roles.clone())
            .unwrap_or_default();
        InventoryCapabilityCard {
            candidate_id: self.candidate_id.clone(),
            provider: self.provider_id.clone(),
            model: self.requested_model.clone(),
            orchestration_strength: row.map(|r| r.orchestration_strength),
            edit_format_reliability: row.map(|r| r.edit_format_reliability),
            context_window: self
                .context_limit
                .or(row.map(|r| r.context_window as usize)),
            unrated: row.is_none() && evidence_roles.is_empty(),
            evidence_roles,
        }
    }
}

impl InventorySnapshot {
    /// One card per candidate: none is dropped for lacking a knowledge-base row.
    pub fn capability_cards(&self) -> Vec<InventoryCapabilityCard> {
        self.candidates
            .iter()
            .map(|c| c.capability_card())
            .collect()
    }
}

// ── Shadow comparison ─────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleDifference {
    pub role: WorkflowRole,
    pub control: Option<RoleModel>,
    pub expanded: Option<RoleModel>,
}

/// What the frozen control role map picks versus what the expanded inventory
/// would pick, plus any control-visible model the inventory failed to carry.
#[derive(Debug, Clone)]
pub struct ShadowRoleReport {
    /// The acting map: derived from `legacy_available` only. The snapshot is not
    /// an input to it.
    pub control: super::derived::DerivedRoleMap,
    /// What the map would be if derived from the inventory's eligible set.
    pub expanded: super::derived::DerivedRoleMap,
    pub differences: Vec<RoleDifference>,
    /// Legacy-available models the inventory does not carry. Must be empty: any
    /// entry is a reconciliation bug.
    pub missing_from_inventory: Vec<AvailableModel>,
}

/// Shadow report. The control map is computed from `legacy_available` alone, so
/// growing the inventory cannot move it. Calls no dispatch path.
pub fn shadow_role_report(
    snapshot: &InventorySnapshot,
    legacy_available: &[AvailableModel],
    constraints: &EligibilityConstraints,
) -> ShadowRoleReport {
    let control = super::derived::derive_role_map(legacy_available);
    let result = snapshot.eligible_for(constraints);
    let mut expanded_available: Vec<AvailableModel> = result
        .eligible
        .iter()
        .filter_map(|id| snapshot.candidate(id))
        .map(|c| AvailableModel::new(&c.provider_id, &c.requested_model))
        .collect();
    expanded_available.sort_by(|a, b| a.provider.cmp(&b.provider).then(a.model.cmp(&b.model)));
    expanded_available.dedup();
    let expanded = super::derived::derive_role_map(&expanded_available);

    let differences = WorkflowRole::all()
        .into_iter()
        .filter_map(|role| {
            let c = control.by_role.get(&role).cloned();
            let e = expanded.by_role.get(&role).cloned();
            (c != e).then_some(RoleDifference {
                role,
                control: c,
                expanded: e,
            })
        })
        .collect();
    let missing_from_inventory = legacy_available
        .iter()
        .filter(|a| snapshot.find(&a.provider, &a.model).is_none())
        .cloned()
        .collect();
    ShadowRoleReport {
        control,
        expanded,
        differences,
        missing_from_inventory,
    }
}

impl InventorySnapshot {
    /// The expanded candidate per role for a run manifest (`permagent-eval
    /// swe-manifest --role-candidates`): provider instance and endpoint,
    /// requested model, billing class and price snapshot. A role whose model is
    /// not in the inventory is recorded with `legacy_alias: true` rather than
    /// dropped, so the manifest says the legacy tier table supplied it.
    pub fn role_candidates_manifest(
        &self,
        roles: &[(WorkflowRole, RoleModel)],
    ) -> serde_json::Value {
        let mut out = serde_json::Map::new();
        for (role, model) in roles {
            let entry = match self.find(&model.provider, &model.model) {
                Some(c) => serde_json::json!({
                    "inventory_snapshot_id": self.snapshot_id,
                    "candidate_id": c.candidate_id,
                    "provider_id": c.provider_id,
                    "endpoint_ref": c.endpoint_ref,
                    "requested_model": c.requested_model,
                    "billing_class": c.billing.as_str(),
                    "locality": c.locality.as_str(),
                    "price_status": c.price_status,
                    "price_snapshot_id": c.price.as_ref().map(|p| p.snapshot_id.clone()),
                    "legacy_alias": false,
                }),
                None => serde_json::json!({
                    "inventory_snapshot_id": self.snapshot_id,
                    "provider_id": model.provider,
                    "requested_model": model.model,
                    "legacy_alias": true,
                    "note": "not in the model inventory; the legacy tier table supplied this model",
                }),
            };
            out.insert(role.as_str().to_string(), entry);
        }
        serde_json::Value::Object(out)
    }
}

// ── Snapshot ids for dispatch and the run manifest ────────────────────────────

/// The ids a dispatch record or run manifest carries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotIds {
    pub inventory_snapshot_id: Option<String>,
    pub price_snapshot_id: String,
}

static CURRENT: LazyLock<RwLock<Option<Arc<InventorySnapshot>>>> =
    LazyLock::new(|| RwLock::new(None));
static INVENTORY_GENERATION: AtomicU64 = AtomicU64::new(1);
static PUBLISHED_GENERATION: AtomicU64 = AtomicU64::new(0);
static INVENTORY_BUILD_LOCK: LazyLock<tokio::sync::Mutex<()>> =
    LazyLock::new(|| tokio::sync::Mutex::const_new(()));

#[derive(Debug, Clone, Copy)]
enum LocalProbeMode {
    Always,
    IfNeeded,
    Never,
}

#[cfg(test)]
#[derive(Clone)]
pub(crate) struct SnapshotStateForTest {
    current: Option<Arc<InventorySnapshot>>,
    generation: u64,
    published_generation: u64,
    contracts: BTreeMap<String, AdapterContract>,
    built_once: bool,
    local_probe: Option<CachedLocalProbe>,
    tool_observations: Vec<OllamaToolSupportObservation>,
}

#[cfg(test)]
pub(crate) fn capture_snapshot_state_for_test() -> SnapshotStateForTest {
    SnapshotStateForTest {
        current: CURRENT.read().ok().and_then(|guard| guard.clone()),
        generation: INVENTORY_GENERATION.load(Ordering::Acquire),
        published_generation: PUBLISHED_GENERATION.load(Ordering::Acquire),
        contracts: CONTRACTS
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_default(),
        built_once: BUILT_ONCE.load(Ordering::Acquire),
        local_probe: LAST_LOCAL_PROBE.read().ok().and_then(|guard| guard.clone()),
        tool_observations: LAST_TOOL_OBSERVATIONS
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_default(),
    }
}

#[cfg(test)]
pub(crate) fn restore_snapshot_state_for_test(state: SnapshotStateForTest) {
    *CURRENT.write().expect("inventory snapshot lock poisoned") = state.current;
    INVENTORY_GENERATION.store(state.generation, Ordering::Release);
    PUBLISHED_GENERATION.store(state.published_generation, Ordering::Release);
    *CONTRACTS.write().expect("inventory contract lock poisoned") = state.contracts;
    BUILT_ONCE.store(state.built_once, Ordering::Release);
    *LAST_LOCAL_PROBE.write().expect("local probe lock poisoned") = state.local_probe;
    *LAST_TOOL_OBSERVATIONS
        .write()
        .expect("tool observation lock poisoned") = state.tool_observations;
}

#[cfg(test)]
pub(crate) fn replace_decision_inputs_for_test(
    snapshot: Arc<InventorySnapshot>,
    endpoint_ref: String,
    local_models: Vec<String>,
    observed_at: DateTime<Utc>,
) -> SnapshotStateForTest {
    install_decision_inputs_for_test(snapshot, endpoint_ref, local_models, observed_at).0
}

/// Publish a fixture's decision inputs under a fresh generation; returns the
/// prior state and that generation.
#[cfg(test)]
fn install_decision_inputs_for_test(
    snapshot: Arc<InventorySnapshot>,
    endpoint_ref: String,
    local_models: Vec<String>,
    observed_at: DateTime<Utc>,
) -> (SnapshotStateForTest, u64) {
    let previous = capture_snapshot_state_for_test();
    let generation = INVENTORY_GENERATION.fetch_add(1, Ordering::AcqRel) + 1;
    *LAST_LOCAL_PROBE.write().expect("local probe lock poisoned") = Some(CachedLocalProbe {
        models: local_models,
        endpoint_ref: endpoint_ref.clone(),
        observed_at,
        succeeded: true,
        last_attempt_endpoint_ref: endpoint_ref,
        last_attempt_at: observed_at,
    });
    *CURRENT.write().expect("inventory snapshot lock poisoned") = Some(snapshot);
    PUBLISHED_GENERATION.store(generation, Ordering::Release);
    (previous, generation)
}

#[cfg(test)]
thread_local! {
    /// This thread's pinned decision snapshot and generation
    /// ([`pin_decision_inputs_for_test`]).
    static PINNED_DECISION_FOR_TEST: std::cell::RefCell<Option<(Arc<InventorySnapshot>, u64)>> =
        const { std::cell::RefCell::new(None) };
    /// How many times THIS thread called [`mark_stale`]. The process-wide
    /// generation moves whenever any test in the binary writes a `Config`
    /// (every writer calls `invalidate_derived_role_map`), so an exact
    /// "moved by N" or "did not move" assertion on it is racy under parallel
    /// tests. A test whose action runs synchronously on its own thread (a
    /// current-thread runtime included) asserts on this count instead.
    static STALE_MARKS_ON_THREAD_FOR_TEST: std::cell::Cell<u64> =
        const { std::cell::Cell::new(0) };
}

/// Test-only: the number of [`mark_stale`] calls made on this thread so far.
/// Other threads' invalidations do not move it.
#[cfg(test)]
pub(crate) fn stale_marks_on_this_thread_for_test() -> u64 {
    STALE_MARKS_ON_THREAD_FOR_TEST.with(|count| count.get())
}

#[cfg(test)]
fn pinned_decision_for_test() -> Option<(Arc<InventorySnapshot>, u64)> {
    PINNED_DECISION_FOR_TEST
        .try_with(|pin| pin.borrow().clone())
        .ok()
        .flatten()
}

/// Test-only: install a fixture's decision inputs as
/// [`replace_decision_inputs_for_test`] does, and pin that snapshot and its
/// generation for THIS thread until the guard drops. On this thread
/// [`current_snapshot`], [`decision_generation`] and
/// [`decision_snapshot_with_generation`] answer from the pin (the local
/// listing recorded with it included, so no re-probe either).
///
/// Why: the decision inventory is process-wide, and tests running at the
/// same time change it without sharing the fixture's serial keys, two ways.
/// A test that dispatches a goal rebuilds the inventory from its own
/// configuration and publishes it at the current generation, replacing the
/// fixture's snapshot with no invalidation at all (seen on the Mac mini:
/// `goal_advance_dispatch_refuses_an_unrecognized_worker_tier_...` did it in
/// the middle of `fixed_local_trial_applies_laya_choice_to_real_ollama_...`).
/// And every real `Config` write calls `derived::invalidate_derived_role_map`,
/// which calls [`mark_stale`]; dozens of unit tests write a config without
/// `env_lock` or `routing_env`. Either left an end-to-end dispatch fixture
/// deciding from the wrong snapshot or a stale generation: it kept the
/// deterministic route
/// (`applied_laya_routes_fake_dag_model_and_lands_through_production_path`:
/// 3 scripted provider calls instead of 0), lost its shadow proposal, or could
/// not qualify its trial permit.
///
/// A [`mark_stale`] on this thread still ends the pin, so the fixture's own
/// flow meets its own invalidations exactly as production would.
/// Thread-local, like `acceptance_landing::ModeGuard`: use it in a
/// current-thread runtime test, whose spawned tasks (a dispatched in-process
/// worker included) run on the same thread.
#[cfg(test)]
pub(crate) fn pin_decision_inputs_for_test(
    snapshot: Arc<InventorySnapshot>,
    endpoint_ref: String,
    local_models: Vec<String>,
    observed_at: DateTime<Utc>,
) -> DecisionPinForTest {
    let (_, generation) =
        install_decision_inputs_for_test(snapshot.clone(), endpoint_ref, local_models, observed_at);
    DecisionPinForTest {
        previous: PINNED_DECISION_FOR_TEST
            .with(|pin| pin.borrow_mut().replace((snapshot, generation))),
    }
}

/// Ends a [`pin_decision_inputs_for_test`] pin when dropped.
#[cfg(test)]
#[must_use = "the pin ends when the guard is dropped"]
pub(crate) struct DecisionPinForTest {
    previous: Option<(Arc<InventorySnapshot>, u64)>,
}

#[cfg(test)]
impl Drop for DecisionPinForTest {
    fn drop(&mut self) {
        let previous = self.previous.take();
        let _ = PINNED_DECISION_FOR_TEST.try_with(|pin| *pin.borrow_mut() = previous);
    }
}

/// The route a host process selected for its session when that choice did not
/// come from `GOOSE_PROVIDER`/`GOOSE_MODEL` (a CLI `--provider/--model` flag, a
/// resumed session, a recipe). It becomes an awareness-only `active_session`
/// pin: visible in the roster, never a spend authorization.
static NOTED_SESSION_ROUTE: LazyLock<RwLock<Option<(String, String)>>> =
    LazyLock::new(|| RwLock::new(None));

/// Record the session route the host resolved. A changed route invalidates the
/// published snapshot so the next decision read rebuilds with it.
pub fn note_session_route(provider: &str, model: &str) {
    let route = (provider.trim().to_string(), model.trim().to_string());
    if route.0.is_empty() || route.1.is_empty() {
        return;
    }
    let changed = NOTED_SESSION_ROUTE
        .write()
        .map(|mut noted| {
            let changed = noted.as_ref() != Some(&route);
            *noted = Some(route);
            changed
        })
        .unwrap_or(false);
    if changed {
        mark_stale();
    }
}

/// Mark the metadata snapshot stale after a provider/model/configuration change.
/// The last published Arc remains available only to explicit forensic holders;
/// decision reads will not return it until the current generation is rebuilt.
pub fn mark_stale() {
    INVENTORY_GENERATION.fetch_add(1, Ordering::AcqRel);
    #[cfg(test)]
    STALE_MARKS_ON_THREAD_FOR_TEST.with(|count| count.set(count.get() + 1));
    // This thread's own invalidation ends its test pin.
    #[cfg(test)]
    let _ = PINNED_DECISION_FOR_TEST.try_with(|pin| pin.borrow_mut().take());
}

/// The most recently published snapshot, if one was built in this process.
pub fn current_snapshot() -> Option<Arc<InventorySnapshot>> {
    #[cfg(test)]
    if let Some((snapshot, _)) = pinned_decision_for_test() {
        return Some(snapshot);
    }
    let generation = INVENTORY_GENERATION.load(Ordering::Acquire);
    if PUBLISHED_GENERATION.load(Ordering::Acquire) != generation {
        return None;
    }
    let snapshot = CURRENT.read().ok().and_then(|g| g.clone());
    (INVENTORY_GENERATION.load(Ordering::Acquire) == generation
        && PUBLISHED_GENERATION.load(Ordering::Acquire) == generation)
        .then_some(snapshot)
        .flatten()
}

/// Publish only a snapshot built from the still-current inventory generation.
fn publish_snapshot_for_generation(
    snapshot: Arc<InventorySnapshot>,
    contracts: BTreeMap<String, AdapterContract>,
    generation: u64,
) -> bool {
    if !generation_is_current(generation, INVENTORY_GENERATION.load(Ordering::Acquire)) {
        return false;
    }
    PUBLISHED_GENERATION.store(0, Ordering::Release);
    *CURRENT.write().expect("inventory snapshot lock poisoned") = Some(snapshot);
    set_contract_cache(contracts);
    if INVENTORY_GENERATION.load(Ordering::Acquire) != generation {
        return false;
    }
    PUBLISHED_GENERATION.store(generation, Ordering::Release);
    INVENTORY_GENERATION.load(Ordering::Acquire) == generation
}

fn generation_is_current(built_generation: u64, current_generation: u64) -> bool {
    built_generation == current_generation
}

/// Obtain the current decision snapshot, lazily rebuilding metadata when it has
/// never been built or was invalidated. It may make one bounded loopback
/// `/api/tags` request when the installed-model listing is missing or stale;
/// it does no model inference and no per-model tool-capability probes.
pub async fn decision_snapshot() -> Arc<InventorySnapshot> {
    decision_snapshot_with_generation().await.0
}

/// The decision inventory and the generation it was validated against. Readers
/// that cache derived data should keep this pair and verify the generation
/// before using a cached result.
pub async fn decision_snapshot_with_generation() -> (Arc<InventorySnapshot>, u64) {
    loop {
        let now = Utc::now();
        #[cfg(test)]
        if let Some((snapshot, generation)) = pinned_decision_for_test() {
            if !snapshot.expired_for_decision(now) {
                return (snapshot, generation);
            }
            // As below; on this thread it also ends the pin.
            mark_stale();
        }
        let endpoint_ref = active_ollama_endpoint_ref();
        let probe_needed = local_listing_needs_probe(&endpoint_ref, now);
        if let Some(snapshot) = current_snapshot() {
            if snapshot.expired_for_decision(now) {
                mark_stale();
            } else if !probe_needed {
                let generation = INVENTORY_GENERATION.load(Ordering::Acquire);
                if current_snapshot()
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &snapshot))
                    && PUBLISHED_GENERATION.load(Ordering::Acquire) == generation
                    && INVENTORY_GENERATION.load(Ordering::Acquire) == generation
                {
                    return (snapshot, generation);
                }
            }
        }
        // Tool evidence is probed only for models this same build just listed
        // (`tool_support_observations_for`), so a headless dispatch can see
        // fresh `/api/show` capabilities without a daemon.
        let snapshot = build_inventory_with(LocalProbeMode::IfNeeded, true).await;
        let generation = INVENTORY_GENERATION.load(Ordering::Acquire);
        if current_snapshot()
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, &snapshot))
            && PUBLISHED_GENERATION.load(Ordering::Acquire) == generation
            && INVENTORY_GENERATION.load(Ordering::Acquire) == generation
        {
            return (snapshot, generation);
        }
    }
}

pub(crate) fn decision_generation() -> u64 {
    #[cfg(test)]
    if let Some((_, generation)) = pinned_decision_for_test() {
        return generation;
    }
    INVENTORY_GENERATION.load(Ordering::Acquire)
}

/// Swap the process snapshot for an isolated routing integration test and restore the prior
/// value afterward. Production callers publish through the generation-checked
/// inventory builder.
#[cfg(test)]
pub(crate) fn replace_snapshot_for_test(
    snapshot: Option<Arc<InventorySnapshot>>,
) -> Option<Arc<InventorySnapshot>> {
    let mut guard = CURRENT
        .write()
        .expect("test inventory snapshot lock poisoned");
    let previous = std::mem::replace(&mut *guard, snapshot);
    PUBLISHED_GENERATION.store(
        if guard.is_some() {
            INVENTORY_GENERATION.load(Ordering::Acquire)
        } else {
            0
        },
        Ordering::Release,
    );
    previous
}

/// The current inventory snapshot id, for the dispatch record / step journal to
/// call. `None` until an inventory has been built in this process.
pub fn inventory_snapshot_id() -> Option<String> {
    current_snapshot().map(|s| s.snapshot_id().to_string())
}

/// Pure: the id of a price table state from its serialized status.
pub fn price_snapshot_id_from_status(status_json: Option<&str>) -> String {
    match status_json {
        Some(s) => format!(
            "price-{}",
            hex_prefix(&format!("{}\u{1e}{s}", env!("CARGO_PKG_VERSION")), 6)
        ),
        None => "price-unavailable".to_string(),
    }
}

/// The id of the price table the price service is serving now (source, fetch
/// date and newest row date, plus this build's version because the hand-kept
/// corrections ship in the binary).
pub fn price_snapshot_id() -> String {
    let status =
        crate::providers::canonical::pricing_status().and_then(|s| serde_json::to_string(&s).ok());
    price_snapshot_id_from_status(status.as_deref())
}

/// Both ids, for a dispatch record or manifest.
pub fn current_snapshot_ids() -> SnapshotIds {
    SnapshotIds {
        inventory_snapshot_id: inventory_snapshot_id(),
        price_snapshot_id: price_snapshot_id(),
    }
}

// ── IO: gather inputs and build ───────────────────────────────────────────────

static BUILT_ONCE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static LAST_LOCAL_PROBE: LazyLock<RwLock<Option<CachedLocalProbe>>> =
    LazyLock::new(|| RwLock::new(None));
const DECISION_SNAPSHOT_MAX_AGE: chrono::Duration = chrono::Duration::minutes(5);
const TOOL_OBSERVATION_MAX_AGE: chrono::Duration = chrono::Duration::minutes(15);
const LOCAL_MODEL_OBSERVATION_MAX_AGE: chrono::Duration = TOOL_OBSERVATION_MAX_AGE;
const LOCAL_PROBE_FAILURE_BACKOFF: chrono::Duration = chrono::Duration::seconds(30);
const MAX_LOCAL_TAGS_RESPONSE_BYTES: usize = 1024 * 1024;
const MAX_TOOL_OBSERVATIONS: usize = 512;
static LAST_TOOL_OBSERVATIONS: LazyLock<RwLock<Vec<OllamaToolSupportObservation>>> =
    LazyLock::new(|| RwLock::new(Vec::new()));

#[derive(Debug, Clone)]
struct CachedLocalProbe {
    models: Vec<String>,
    endpoint_ref: String,
    observed_at: DateTime<Utc>,
    succeeded: bool,
    last_attempt_endpoint_ref: String,
    last_attempt_at: DateTime<Utc>,
}

fn active_ollama_endpoint_ref() -> String {
    let raw_host = crate::config::Config::global()
        .get_param::<String>("OLLAMA_HOST")
        .ok();
    let configured_endpoint = super::recommend::ollama_base_url(raw_host);
    crate::providers::base::normalize_endpoint(&configured_endpoint, None)
        .unwrap_or(configured_endpoint)
}

fn local_listing_needs_probe(endpoint_ref: &str, now: DateTime<Utc>) -> bool {
    let Ok(cache) = LAST_LOCAL_PROBE.read() else {
        return true;
    };
    local_listing_needs_probe_from(cache.as_ref(), endpoint_ref, now)
}

fn local_listing_needs_probe_from(
    cached: Option<&CachedLocalProbe>,
    endpoint_ref: &str,
    now: DateTime<Utc>,
) -> bool {
    let Some(cached) = cached else {
        return true;
    };
    let fresh_at_endpoint = cached.succeeded
        && cached.endpoint_ref == endpoint_ref
        && cached.observed_at <= now
        && now.signed_duration_since(cached.observed_at) <= LOCAL_MODEL_OBSERVATION_MAX_AGE;
    if fresh_at_endpoint {
        return false;
    }
    cached.last_attempt_endpoint_ref != endpoint_ref
        || cached.last_attempt_at > now
        || now.signed_duration_since(cached.last_attempt_at) >= LOCAL_PROBE_FAILURE_BACKOFF
}

fn fresh_cached_tool_observations() -> Vec<OllamaToolSupportObservation> {
    let now = Utc::now();
    LAST_TOOL_OBSERVATIONS
        .read()
        .map(|cache| {
            cache
                .iter()
                .filter(|observation| {
                    observation.observed_at <= now
                        && now.signed_duration_since(observation.observed_at)
                            <= TOOL_OBSERVATION_MAX_AGE
                })
                .take(MAX_TOOL_OBSERVATIONS)
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

/// Tool-support evidence for one inventory build. `/api/show` is probed only
/// when the caller asks for it AND `listed_models` came from an `/api/tags`
/// listing taken in the same build; otherwise the fresh cached observations
/// are reused and no request is made. Every existing bound still applies:
/// `recommend::discover_ollama_tool_support_async` probes literal loopback
/// only, at most eight tags, under one aggregate timeout; this module keeps at
/// most `MAX_TOOL_OBSERVATIONS` and trusts them for `TOOL_OBSERVATION_MAX_AGE`.
async fn tool_support_observations_for(
    probe_tool_support: bool,
    listed_models: Option<&[String]>,
    raw_host: Option<String>,
    contract_endpoint: Option<&str>,
) -> Vec<OllamaToolSupportObservation> {
    let (true, Some(models)) = (probe_tool_support, listed_models) else {
        return fresh_cached_tool_observations();
    };
    let endpoint_ref = super::recommend::ollama_base_url(raw_host.clone());
    let observations = if contract_endpoint == Some(endpoint_ref.as_str()) {
        super::recommend::discover_ollama_tool_support_async(raw_host, models).await
    } else {
        Vec::new()
    };
    if let Ok(mut cache) = LAST_TOOL_OBSERVATIONS.write() {
        *cache = observations
            .iter()
            .take(MAX_TOOL_OBSERVATIONS)
            .cloned()
            .collect();
    }
    observations
}

async fn probe_local_ollama_listing() -> (String, Option<Vec<String>>) {
    let raw_host = crate::config::Config::global()
        .get_param::<String>("OLLAMA_HOST")
        .ok();
    let configured_endpoint = super::recommend::ollama_base_url(raw_host.clone());
    // Match the adapter contract's normalized endpoint identity exactly.
    let endpoint_ref = crate::providers::base::normalize_endpoint(&configured_endpoint, None)
        .unwrap_or(configured_endpoint);
    let Some((transport_base, _)) = super::recommend::local_ollama_probe_urls(raw_host) else {
        return (endpoint_ref, None);
    };
    let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(std::time::Duration::from_secs(1))
        .timeout(super::recommend::OLLAMA_PROBE_TIMEOUT)
        .build()
    else {
        return (endpoint_ref, None);
    };
    let response = match client
        .get(format!("{transport_base}/api/tags"))
        .send()
        .await
    {
        Ok(response) if response.status().is_success() => response,
        _ => return (endpoint_ref, None),
    };
    if response
        .content_length()
        .is_some_and(|length| length > MAX_LOCAL_TAGS_RESPONSE_BYTES as u64)
    {
        return (endpoint_ref, None);
    }
    let mut stream = response.bytes_stream();
    let mut body = Vec::new();
    loop {
        match futures::StreamExt::next(&mut stream).await {
            Some(Ok(chunk))
                if body.len().saturating_add(chunk.len()) <= MAX_LOCAL_TAGS_RESPONSE_BYTES =>
            {
                body.extend_from_slice(&chunk);
            }
            Some(Ok(_)) | Some(Err(_)) => return (endpoint_ref, None),
            None => break,
        }
    }
    (endpoint_ref, super::recommend::local_ollama_tags(&body))
}

/// Whether an inventory snapshot has been built in this process. A CLI may
/// build one lazily when its first decision-time routing request needs it.
pub fn has_been_built() -> bool {
    BUILT_ONCE.load(std::sync::atomic::Ordering::Relaxed)
}

/// Pure: roster version = hash of the shipped knowledge-base roster.
pub fn roster_version_of(rows: &[(String, String)]) -> String {
    let mut sorted: Vec<String> = rows.iter().map(|(p, m)| format!("{p}/{m}")).collect();
    sorted.sort();
    format!("roster-{}", hex_prefix(&sorted.join("\n"), 6))
}

/// Pure: auxiliary coding-role pins from a key reader. Each
/// is a pin only when BOTH its provider and model keys are set and non-empty (a
/// half-configured role is off, like every other role).
pub fn auxiliary_role_pins(read: &dyn Fn(&str) -> Option<String>) -> Vec<PinInput> {
    use super::worker_escalation::{
        WORKER_ESCALATION_MODEL_KEY, WORKER_ESCALATION_PROVIDER_KEY, WORKER_ESCALATION_ROLE,
    };
    use crate::agents::platform_extensions::reproduce_step::{
        REPRODUCER_MODEL_KEY, REPRODUCER_PROVIDER_KEY,
    };
    let non_empty = |key: &str| {
        read(key)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    };
    [
        (
            WORKER_ESCALATION_ROLE,
            WORKER_ESCALATION_PROVIDER_KEY,
            WORKER_ESCALATION_MODEL_KEY,
        ),
        ("reproducer", REPRODUCER_PROVIDER_KEY, REPRODUCER_MODEL_KEY),
        (
            "orchestrator_decomposition",
            "ORCHESTRATOR_DECOMPOSITION_PROVIDER",
            "ORCHESTRATOR_DECOMPOSITION_MODEL",
        ),
    ]
    .into_iter()
    .filter_map(|(label, pk, mk)| {
        Some(PinInput {
            label: label.to_string(),
            provider: non_empty(pk)?,
            model: non_empty(mk)?,
        })
    })
    .collect()
}

/// Additional configured model pairs are kept in the shared inventory so
/// Laya and routing diagnostics can see the user's complete setup. Chat and
/// voice labels intentionally remain awareness-only for coding spend.
fn configured_awareness_pins(read: &dyn Fn(&str) -> Option<String>) -> Vec<PinInput> {
    let pairs = [
        ("chat", "chat_provider", "chat_model"),
        ("harness", "harness_provider", "harness_model"),
        (
            "voice",
            crate::config::voice_model::VOICE_PROVIDER_KEY,
            crate::config::voice_model::VOICE_MODEL_KEY,
        ),
        (
            "pack_edit",
            "PERMAGENT_PACK_EDIT_PROVIDER",
            "PERMAGENT_PACK_EDIT_MODEL",
        ),
        (
            "pack_hard",
            "PERMAGENT_PACK_HARD_PROVIDER",
            "PERMAGENT_PACK_HARD_MODEL",
        ),
        (
            "pack_mechanical",
            "PERMAGENT_PACK_MECHANICAL_PROVIDER",
            "PERMAGENT_PACK_MECHANICAL_MODEL",
        ),
        (
            "pack_local",
            "PERMAGENT_PACK_LOCAL_PROVIDER",
            "PERMAGENT_PACK_LOCAL_MODEL",
        ),
        (
            "pack_review",
            "PERMAGENT_PACK_REVIEW_PROVIDER",
            "PERMAGENT_PACK_REVIEW_MODEL",
        ),
    ];
    let non_empty = |key: &str| {
        read(key)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    };
    pairs
        .into_iter()
        .filter_map(|(label, provider_key, model_key)| {
            Some(PinInput {
                label: label.to_string(),
                provider: non_empty(provider_key)?,
                model: non_empty(model_key)?,
            })
        })
        .collect()
}

/// Pin label for a host-noted session route. Deliberately absent from
/// [`pin_authorizes_coding_spend`]: selecting a model for the session does not
/// by itself authorize automatic paid routing.
const ACTIVE_SESSION_PIN_LABEL: &str = "active_session";

/// Pure: the session pins. A configured `GOOSE_PROVIDER`/`GOOSE_MODEL` pair
/// keeps its `session` label; a host-noted route that differs from it is added
/// as an awareness-only `active_session` pin.
fn session_pins(
    configured: Option<(String, String)>,
    noted: Option<(String, String)>,
) -> Vec<PinInput> {
    let usable =
        |route: &(String, String)| !route.0.trim().is_empty() && !route.1.trim().is_empty();
    let configured = configured.filter(usable);
    let mut pins: Vec<PinInput> = configured
        .iter()
        .map(|(provider, model)| PinInput {
            label: "session".to_string(),
            provider: provider.clone(),
            model: model.clone(),
        })
        .collect();
    if let Some(noted) = noted.filter(usable) {
        if configured.as_ref() != Some(&noted) {
            let (provider, model) = noted;
            pins.push(PinInput {
                label: ACTIVE_SESSION_PIN_LABEL.to_string(),
                provider,
                model,
            });
        }
    }
    pins
}

/// Pure: drop the static catalogue (adapter `known_models` and shipped
/// metadata rows) of every adapter whose catalogue does not describe its active
/// endpoint. Advertised, installed and pinned models are untouched, so they
/// remain candidates.
pub(crate) fn scope_catalogues_to_endpoints(
    inputs: &mut InventoryInputs,
    out_of_scope: &BTreeSet<String>,
) {
    if out_of_scope.is_empty() {
        return;
    }
    for adapter in &mut inputs.adapters {
        if out_of_scope.contains(&adapter.id) {
            adapter.known_models.clear();
        }
    }
    inputs
        .cached_metadata
        .retain(|(provider, _, _)| !out_of_scope.contains(provider));
}

/// Gather the inputs from the live registry, stored discovery, role pins and
/// (optionally) a local Ollama probe. Reads no secret value.
pub async fn gather_inputs(probe_local: bool) -> InventoryInputs {
    gather_inputs_with(probe_local, probe_local).await
}

async fn gather_inputs_with(probe_local: bool, probe_tool_support: bool) -> InventoryInputs {
    let registered = crate::providers::registered_adapters().await;
    let configured_by_default: BTreeSet<String> = registered
        .iter()
        .filter(|a| a.configured_by_default)
        .map(|a| a.id.clone())
        .collect();
    let catalogue_out_of_scope: BTreeSet<String> = registered
        .iter()
        .filter(|a| !a.catalogue_describes_endpoint)
        .map(|a| a.id.clone())
        .collect();
    let adapters: Vec<AdapterInput> = registered
        .into_iter()
        .map(|a| AdapterInput {
            id: a.id,
            provider_type: a.provider_type,
            contract: a.contract,
            configured: a.configured,
            known_models: a
                .known_models
                .into_iter()
                .map(|m| (m.name, Some(m.context_limit)))
                .collect(),
        })
        .collect();

    let discovered = crate::providers::inventory::all_discovered_snapshots().await;

    let mut pins: Vec<PinInput> = Vec::new();
    for role in WorkflowRole::all() {
        if let Some(rm) = super::role_map::role_model(role) {
            pins.push(PinInput {
                label: role.as_str().to_string(),
                provider: rm.provider,
                model: rm.model,
            });
        }
    }
    pins.extend(auxiliary_role_pins(&super::role_map::read_config_scalar));
    pins.extend(configured_awareness_pins(
        &super::role_map::read_config_scalar,
    ));
    let cfg = crate::config::Config::global();
    let configured_session = match (
        cfg.get_param::<String>("GOOSE_PROVIDER"),
        cfg.get_param::<String>("GOOSE_MODEL"),
    ) {
        (Ok(provider), Ok(model)) => Some((provider, model)),
        _ => None,
    };
    let noted_session = NOTED_SESSION_ROUTE
        .read()
        .ok()
        .and_then(|noted| noted.clone());
    pins.extend(session_pins(configured_session, noted_session));

    let attempted_local_probe = if probe_local {
        Some(probe_local_ollama_listing().await)
    } else {
        None
    };
    let discovered_ollama_models = attempted_local_probe
        .as_ref()
        .and_then(|(_, result)| result.as_ref())
        .cloned();
    let (local_models, local_model_listing) = match attempted_local_probe {
        Some((endpoint_ref, result)) => {
            let observed_at = Utc::now();
            LAST_LOCAL_PROBE
                .write()
                .map(|mut guard| {
                    let models = match result {
                        Some(models) => {
                            *guard = Some(CachedLocalProbe {
                                models: models.clone(),
                                endpoint_ref: endpoint_ref.clone(),
                                observed_at,
                                succeeded: true,
                                last_attempt_endpoint_ref: endpoint_ref.clone(),
                                last_attempt_at: observed_at,
                            });
                            models
                        }
                        None => {
                            if let Some(previous) = guard.as_mut() {
                                // Keep the provenance of the retained model
                                // names. The failed attempt never becomes a
                                // fresh listing observation.
                                previous.succeeded = false;
                                previous.last_attempt_endpoint_ref = endpoint_ref.clone();
                                previous.last_attempt_at = observed_at;
                                previous.models.clone()
                            } else {
                                *guard = Some(CachedLocalProbe {
                                    models: Vec::new(),
                                    endpoint_ref: endpoint_ref.clone(),
                                    observed_at,
                                    succeeded: false,
                                    last_attempt_endpoint_ref: endpoint_ref.clone(),
                                    last_attempt_at: observed_at,
                                });
                                Vec::new()
                            }
                        }
                    };
                    let cached = guard.as_ref().expect("probe observation was stored");
                    (
                        models,
                        Some(LocalModelListing {
                            endpoint_ref: cached.endpoint_ref.clone(),
                            observed_at: cached.observed_at,
                            succeeded: cached.succeeded,
                        }),
                    )
                })
                .unwrap_or_else(|_| {
                    (
                        Vec::new(),
                        Some(LocalModelListing {
                            endpoint_ref,
                            observed_at,
                            succeeded: false,
                        }),
                    )
                })
        }
        None => LAST_LOCAL_PROBE
            .read()
            .map(|guard| match guard.as_ref() {
                Some(cached) => (
                    cached.models.clone(),
                    Some(LocalModelListing {
                        endpoint_ref: cached.endpoint_ref.clone(),
                        observed_at: cached.observed_at,
                        succeeded: cached.succeeded,
                    }),
                ),
                None => (Vec::new(), None),
            })
            .unwrap_or((Vec::new(), None)),
    };
    let locally_installed: Vec<(String, String)> = local_models
        .iter()
        .cloned()
        .map(|model| ("ollama".to_string(), model))
        .collect();

    let tool_support_observations = tool_support_observations_for(
        probe_tool_support,
        discovered_ollama_models.as_deref(),
        crate::config::Config::global()
            .get_param::<String>("OLLAMA_HOST")
            .ok(),
        // The active adapter contract is authoritative. Never probe one
        // endpoint and attach the result to another configured route.
        adapters
            .iter()
            .find(|adapter| adapter.id == "ollama")
            .and_then(|adapter| adapter.contract.endpoint.as_deref()),
    )
    .await;

    // Shipped metadata: non-local knowledge-base rows. Local rows name families,
    // not installed tags, so they are not candidates until something installs
    // them.
    let rows: Vec<(String, String)> = super::knowledge::KNOWN_MODELS
        .iter()
        .map(|m| (m.provider.to_string(), m.model.to_string()))
        .collect();
    let cached_metadata: Vec<(String, String, Option<usize>)> = super::knowledge::KNOWN_MODELS
        .iter()
        .filter(|m| !m.is_local)
        .map(|m| {
            (
                m.provider.to_string(),
                m.model.to_string(),
                Some(m.context_window as usize),
            )
        })
        .collect();

    let mut evidence_roles: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
    if let Some(dir) = super::capability_directory::CapabilityDirectory::load_persisted(
        &super::capability_directory::CapabilityDirectory::default_path(),
    ) {
        for card in dir.cards {
            let roles = graduated_role_names(&card.roles);
            if !roles.is_empty() {
                evidence_roles.insert((card.provider, card.model), roles);
            }
        }
    }

    let mut inputs = InventoryInputs {
        adapters,
        discovered,
        pins,
        locally_installed,
        local_model_listing,
        tool_support_observations,
        cached_metadata,
        unavailable_providers: BTreeSet::new(),
        evidence_roles,
        price_snapshot_id: price_snapshot_id(),
        roster_version: roster_version_of(&rows),
        now: None,
        // Q4: routing-only fact, filled above from the registered adapters.
        configured_by_default,
    };
    scope_catalogues_to_endpoints(&mut inputs, &catalogue_out_of_scope);
    inputs
}

async fn build_inventory_with(
    local_probe_mode: LocalProbeMode,
    probe_tool_support: bool,
) -> Arc<InventorySnapshot> {
    let _build_guard = INVENTORY_BUILD_LOCK.lock().await;
    loop {
        let generation = INVENTORY_GENERATION.load(Ordering::Acquire);
        let probe_local = match local_probe_mode {
            LocalProbeMode::Always => true,
            LocalProbeMode::Never => false,
            LocalProbeMode::IfNeeded => {
                let endpoint = active_ollama_endpoint_ref();
                local_listing_needs_probe(&endpoint, Utc::now())
            }
        };
        let inputs = gather_inputs_with(probe_local, probe_tool_support).await;
        let contracts: BTreeMap<String, AdapterContract> = inputs
            .adapters
            .iter()
            .map(|a| (a.id.clone(), a.contract.clone()))
            .collect();
        let snapshot = Arc::new(build_snapshot(inputs, &|provider, model| {
            crate::providers::canonical::maybe_get_pricing(provider, model)
        }));
        if !publish_snapshot_for_generation(snapshot.clone(), contracts, generation) {
            continue;
        }
        BUILT_ONCE.store(true, Ordering::Relaxed);
        if INVENTORY_GENERATION.load(Ordering::Acquire) != generation
            || PUBLISHED_GENERATION.load(Ordering::Acquire) != generation
        {
            continue;
        }
        return snapshot;
    }
}

/// Build and publish a fresh inventory snapshot (with a short local-runtime
/// probe). Call after a discovery pass; also refreshes the adapter-contract
/// cache used alongside the shared decision-time inventory. The inventory feeds
/// candidate routing facts; any Laya shadow proposal remains non-applied.
pub async fn build_inventory() -> Arc<InventorySnapshot> {
    build_inventory_with(LocalProbeMode::Always, true).await
}

/// Rebuild without a network probe, reusing the last local-runtime listing.
/// Used by [`super::discovered::warm_cache`], and only once an inventory exists.
pub async fn rebuild_inventory() -> Arc<InventorySnapshot> {
    build_inventory_with(LocalProbeMode::Never, false).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::inventory::DiscoveredModel;
    use chrono::Duration;

    fn at() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-10-12T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    fn contract(
        billing: BillingClass,
        locality: AdapterLocality,
        auth: AdapterAuth,
        endpoint: Option<&str>,
    ) -> AdapterContract {
        AdapterContract {
            billing,
            locality,
            auth,
            is_cli: false,
            endpoint: endpoint.map(str::to_string),
        }
    }

    fn adapter(
        id: &str,
        provider_type: ProviderType,
        c: AdapterContract,
        configured: bool,
        models: &[&str],
    ) -> AdapterInput {
        AdapterInput {
            id: id.to_string(),
            provider_type,
            contract: c,
            configured,
            known_models: models.iter().map(|m| (m.to_string(), None)).collect(),
        }
    }

    fn metered() -> AdapterContract {
        contract(
            BillingClass::MeteredApi,
            AdapterLocality::Remote,
            AdapterAuth::ApiKey,
            None,
        )
    }

    fn price_table(provider: &str, model: &str) -> Option<Pricing> {
        // Test fixture rates; not real prices.
        let (i, o) = match (provider, model) {
            ("anthropic", "claude-sonnet-5") => (2.0, 10.0),
            ("anthropic", "claude-haiku-4-5-20251001") => (1.0, 5.0),
            ("openai", "gpt-5.6") => (4.0, 20.0),
            ("zai", "glm-5.3") => (1.4, 4.4),
            ("custom_deepseek", "deepseek-flash") => (0.3, 1.2),
            ("minimax", "MiniMax-M2.7") => (0.3, 1.2),
            ("moonshot", "kimi-k2.6") => (0.95, 4.0),
            ("ollama_cloud", "kimi-k2.6") => (0.95, 4.0),
            _ => return None,
        };
        Some(Pricing {
            input: Some(i),
            output: Some(o),
            cache_read: None,
            cache_write: None,
        })
    }

    /// The fixture roster the ruling's gate names: native Anthropic/OpenAI/Z.Ai,
    /// declarative DeepSeek/MiniMax/Kimi, local Qwen/MiniCPM, a configured model
    /// absent from the KB, and a subscription/OAuth instance.
    fn fixture_inputs() -> InventoryInputs {
        let mut inputs = InventoryInputs {
            price_snapshot_id: "price-fixture".to_string(),
            roster_version: "roster-fixture".to_string(),
            now: Some(at()),
            ..Default::default()
        };
        inputs.adapters = vec![
            adapter(
                "anthropic",
                ProviderType::Preferred,
                metered(),
                true,
                &["claude-sonnet-5"],
            ),
            adapter(
                "openai",
                ProviderType::Preferred,
                metered(),
                true,
                &["gpt-5.6"],
            ),
            adapter("zai", ProviderType::Builtin, metered(), true, &["glm-5.3"]),
            adapter(
                "custom_deepseek",
                ProviderType::Custom,
                contract(
                    BillingClass::MeteredApi,
                    AdapterLocality::Remote,
                    AdapterAuth::ApiKey,
                    Some("https://api.deepseek.invalid:443"),
                ),
                true,
                &["deepseek-flash"],
            ),
            adapter(
                "minimax",
                ProviderType::Declarative,
                contract(
                    BillingClass::MeteredApi,
                    AdapterLocality::Remote,
                    AdapterAuth::ApiKey,
                    Some("https://api.minimax.invalid:443"),
                ),
                true,
                &["MiniMax-M2.7"],
            ),
            adapter(
                "moonshot",
                ProviderType::Declarative,
                contract(
                    BillingClass::MeteredApi,
                    AdapterLocality::Remote,
                    AdapterAuth::ApiKey,
                    Some("https://api.moonshot.invalid:443"),
                ),
                true,
                &["kimi-k2.6"],
            ),
            adapter(
                "ollama",
                ProviderType::Preferred,
                contract(
                    BillingClass::SelfHosted,
                    AdapterLocality::Local,
                    AdapterAuth::Keyless,
                    Some("http://localhost:11434"),
                ),
                true,
                &[],
            ),
            adapter(
                "kimi_code",
                ProviderType::Preferred,
                contract(
                    BillingClass::Subscription,
                    AdapterLocality::Remote,
                    AdapterAuth::Session,
                    None,
                ),
                false, // no API key variable, by design
                &["kimi-for-coding"],
            ),
            adapter(
                "ollama_cloud",
                ProviderType::Declarative,
                contract(
                    BillingClass::MeteredApi,
                    AdapterLocality::Remote,
                    AdapterAuth::ApiKey,
                    Some("https://ollama.invalid:443"),
                ),
                true,
                &[],
            ),
        ];
        inputs.locally_installed = vec![
            ("ollama".to_string(), "qwen3-coder:30b".to_string()),
            ("ollama".to_string(), "minicpm5-2b-q8".to_string()),
        ];
        // A configured model absent from the knowledge base, via a role pin.
        inputs.pins = vec![PinInput {
            label: "edit".to_string(),
            provider: "anthropic".to_string(),
            model: "acme-novel-1".to_string(),
        }];
        inputs
    }

    fn build(inputs: InventoryInputs) -> InventorySnapshot {
        build_snapshot(inputs, &price_table)
    }

    fn has(s: &InventorySnapshot, provider: &str, model: &str) -> bool {
        s.find(provider, model).is_some()
    }

    fn local_listing_snapshot(
        now: DateTime<Utc>,
        endpoint: &str,
        listing_endpoint: &str,
        observed_at: DateTime<Utc>,
        succeeded: bool,
    ) -> InventorySnapshot {
        let mut inputs = InventoryInputs {
            price_snapshot_id: "p".into(),
            roster_version: "r".into(),
            now: Some(now),
            locally_installed: vec![("ollama".into(), "qwen3-coder:30b".into())],
            local_model_listing: Some(LocalModelListing {
                endpoint_ref: listing_endpoint.into(),
                observed_at,
                succeeded,
            }),
            ..Default::default()
        };
        inputs.adapters.push(adapter(
            "ollama",
            ProviderType::Preferred,
            contract(
                BillingClass::SelfHosted,
                AdapterLocality::Local,
                AdapterAuth::Keyless,
                Some(endpoint),
            ),
            true,
            &[],
        ));
        build(inputs)
    }

    #[test]
    fn local_listing_freshness_requires_recent_success_at_active_endpoint() {
        let endpoint = "http://localhost:11434";
        let fresh = local_listing_snapshot(at(), endpoint, endpoint, at(), true);
        assert_eq!(
            fresh
                .find("ollama", "qwen3-coder:30b")
                .unwrap()
                .availability,
            Availability::Available
        );

        let expired = local_listing_snapshot(
            at(),
            endpoint,
            endpoint,
            at() - chrono::Duration::minutes(LOCAL_MODEL_OBSERVATION_MAX_AGE.num_minutes() + 1),
            true,
        );
        let expired_model = expired.find("ollama", "qwen3-coder:30b").unwrap();
        assert_eq!(expired_model.availability, Availability::Unknown);
        assert!(expired_model
            .sources
            .contains(&CandidateSource::LocallyInstalled));

        let switched_endpoint =
            local_listing_snapshot(at(), "http://127.0.0.1:11435", endpoint, at(), true);
        let switched_model = switched_endpoint.find("ollama", "qwen3-coder:30b").unwrap();
        assert_eq!(switched_model.availability, Availability::Unknown);
        assert!(switched_model
            .sources
            .contains(&CandidateSource::LocallyInstalled));

        // A recent stored provider listing is not endpoint-bound, so it cannot
        // restore Available after the local route changes or its tags probe
        // expires.
        let mut mixed_inputs = InventoryInputs {
            price_snapshot_id: "p".into(),
            roster_version: "r".into(),
            now: Some(at()),
            locally_installed: vec![("ollama".into(), "qwen3-coder:30b".into())],
            local_model_listing: Some(LocalModelListing {
                endpoint_ref: endpoint.into(),
                observed_at: at() - chrono::Duration::minutes(16),
                succeeded: true,
            }),
            ..Default::default()
        };
        mixed_inputs.adapters.push(adapter(
            "ollama",
            ProviderType::Preferred,
            contract(
                BillingClass::SelfHosted,
                AdapterLocality::Local,
                AdapterAuth::Keyless,
                Some("http://127.0.0.1:11435"),
            ),
            true,
            &[],
        ));
        mixed_inputs.discovered.insert(
            "ollama".into(),
            DiscoveredSnapshot {
                models: vec![DiscoveredModel {
                    id: "qwen3-coder:30b".into(),
                    context_limit: Some(32_000),
                    recommended: true,
                    priced: true,
                    first_seen: Some(at()),
                    last_seen: Some(at()),
                }],
                last_updated_at: at(),
            },
        );
        let mixed = build(mixed_inputs);
        let mixed_model = mixed.find("ollama", "qwen3-coder:30b").unwrap();
        assert_eq!(mixed_model.availability, Availability::Unknown);
        assert!(mixed_model
            .sources
            .contains(&CandidateSource::ProviderAdvertised));
        assert!(mixed_model
            .sources
            .contains(&CandidateSource::LocallyInstalled));

        let failed_refresh = local_listing_snapshot(at(), endpoint, endpoint, at(), false);
        let failed_model = failed_refresh.find("ollama", "qwen3-coder:30b").unwrap();
        assert_eq!(failed_model.availability, Availability::Unknown);
        assert!(failed_model
            .sources
            .contains(&CandidateSource::LocallyInstalled));

        // A metadata-only refresh cannot make the last successful listing new
        // again; only an explicitly newer successful probe does that.
        let old_observation = at() - chrono::Duration::minutes(16);
        let metadata_rebuild =
            local_listing_snapshot(at(), endpoint, endpoint, old_observation, true);
        assert_eq!(
            metadata_rebuild
                .find("ollama", "qwen3-coder:30b")
                .unwrap()
                .availability,
            Availability::Unknown
        );
        let refreshed = local_listing_snapshot(at(), endpoint, endpoint, at(), true);
        assert_eq!(
            refreshed
                .find("ollama", "qwen3-coder:30b")
                .unwrap()
                .availability,
            Availability::Available
        );
    }

    #[test]
    fn a_local_adapters_own_catalogue_does_not_configure_a_route() {
        let mut inputs = fixture_inputs();
        inputs.adapters.push(adapter(
            "local_runtime",
            ProviderType::Preferred,
            contract(
                BillingClass::SelfHosted,
                AdapterLocality::Local,
                AdapterAuth::Keyless,
                Some("http://127.0.0.1:18080"),
            ),
            true,
            &["catalogue-only", "listed", "pinned"],
        ));
        inputs
            .locally_installed
            .push(("local_runtime".into(), "listed".into()));
        inputs.pins.push(PinInput {
            label: "local".into(),
            provider: "local_runtime".into(),
            model: "pinned".into(),
        });
        let s = build(inputs);

        let catalogue_only = s
            .find("local_runtime", "catalogue-only")
            .expect("a catalogue-only local model stays visible");
        assert!(!catalogue_only.configured);
        assert!(s.find("local_runtime", "listed").unwrap().configured);
        assert!(s.find("local_runtime", "pinned").unwrap().configured);
        assert!(
            s.find("openai", "gpt-5.6").unwrap().configured,
            "a remote adapter's catalogue is not affected by the local presence rule"
        );
    }

    #[test]
    fn local_listing_probe_refresh_is_bounded_and_backed_off() {
        let now = at();
        let endpoint = "http://localhost:11434";
        let fresh = CachedLocalProbe {
            models: vec!["m".into()],
            endpoint_ref: endpoint.into(),
            observed_at: now,
            succeeded: true,
            last_attempt_endpoint_ref: endpoint.into(),
            last_attempt_at: now,
        };
        assert!(!local_listing_needs_probe_from(Some(&fresh), endpoint, now));
        assert!(local_listing_needs_probe_from(
            Some(&fresh),
            endpoint,
            now + LOCAL_MODEL_OBSERVATION_MAX_AGE + chrono::Duration::seconds(1)
        ));
        assert!(local_listing_needs_probe_from(
            Some(&fresh),
            "http://127.0.0.1:11435",
            now
        ));

        let failed = CachedLocalProbe {
            succeeded: false,
            observed_at: now - chrono::Duration::hours(1),
            last_attempt_at: now,
            ..fresh
        };
        assert!(!local_listing_needs_probe_from(
            Some(&failed),
            endpoint,
            now + chrono::Duration::seconds(5)
        ));
        assert!(local_listing_needs_probe_from(
            Some(&failed),
            endpoint,
            now + LOCAL_PROBE_FAILURE_BACKOFF + chrono::Duration::seconds(1)
        ));
        assert!(local_listing_needs_probe_from(None, endpoint, now));
    }

    /// A loopback stand-in for `/api/show`: answers every connection with `body`
    /// until it has been idle for 500 ms, then reports how many it served.
    async fn show_server(body: &'static str) -> (String, tokio::task::JoinHandle<usize>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let mut served = 0usize;
            while let Ok(Ok((mut socket, _))) =
                tokio::time::timeout(std::time::Duration::from_millis(500), listener.accept()).await
            {
                let mut request = Vec::new();
                let mut scratch = [0u8; 4096];
                loop {
                    let read = socket.read(&mut scratch).await.unwrap_or(0);
                    if read == 0 {
                        break;
                    }
                    request.extend_from_slice(&scratch[..read]);
                    if let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                        let headers = String::from_utf8_lossy(&request[..end]).to_ascii_lowercase();
                        let length = headers
                            .lines()
                            .find_map(|line| {
                                line.strip_prefix("content-length:")
                                    .and_then(|value| value.trim().parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if request.len() >= end + 4 + length {
                            break;
                        }
                    }
                }
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
                served += 1;
            }
            served
        });
        (endpoint, task)
    }

    #[tokio::test]
    #[serial_test::serial(routing_env)]
    async fn tool_evidence_is_probed_for_models_listed_in_the_same_build() {
        let saved = capture_snapshot_state_for_test();
        let (endpoint, server) = show_server(r#"{"capabilities":["completion","tools"]}"#).await;
        let endpoint_ref = crate::cost_router::recommend::ollama_base_url(Some(endpoint.clone()));
        let models = vec!["listed-model:7b".to_string()];
        let observations = tool_support_observations_for(
            true,
            Some(models.as_slice()),
            Some(endpoint.clone()),
            Some(endpoint_ref.as_str()),
        )
        .await;
        let served = server.await.unwrap();
        restore_snapshot_state_for_test(saved);

        assert_eq!(
            served, 1,
            "exactly one /api/show request for one listed model"
        );
        assert_eq!(observations.len(), 1);
        assert_eq!(observations[0].requested_model, "listed-model:7b");
        assert_eq!(observations[0].source, "ollama_api_show_capabilities");
        assert_eq!(observations[0].endpoint_ref, endpoint_ref);
    }

    #[tokio::test]
    #[serial_test::serial(routing_env)]
    async fn no_tool_probe_without_a_listing_from_the_same_build() {
        let saved = capture_snapshot_state_for_test();
        if let Ok(mut cache) = LAST_TOOL_OBSERVATIONS.write() {
            cache.clear();
        }
        let (endpoint, server) = show_server(r#"{"capabilities":["tools"]}"#).await;
        let endpoint_ref = crate::cost_router::recommend::ollama_base_url(Some(endpoint.clone()));
        let models = vec!["listed-model:7b".to_string()];
        let without_listing = tool_support_observations_for(
            true,
            None,
            Some(endpoint.clone()),
            Some(endpoint_ref.as_str()),
        )
        .await;
        let not_requested = tool_support_observations_for(
            false,
            Some(models.as_slice()),
            Some(endpoint.clone()),
            Some(endpoint_ref.as_str()),
        )
        .await;
        let served = server.await.unwrap();
        restore_snapshot_state_for_test(saved);

        assert_eq!(
            served, 0,
            "no listing in this build means no /api/show request"
        );
        assert!(without_listing.is_empty());
        assert!(not_requested.is_empty());
    }

    #[serial_test::serial(routing_env)]
    #[test]
    fn stale_generation_cannot_publish_snapshot() {
        assert!(!generation_is_current(7, 8));
        assert!(generation_is_current(8, 8));
    }

    #[test]
    fn metadata_snapshot_expires_with_no_local_listing() {
        let now = at();
        let snapshot = build_snapshot(
            InventoryInputs {
                now: Some(now - DECISION_SNAPSHOT_MAX_AGE - chrono::Duration::seconds(1)),
                local_model_listing: None,
                ..fixture_inputs()
            },
            &price_table,
        );
        assert!(snapshot.expired_for_decision(now));
        let fresh = build_snapshot(
            InventoryInputs {
                now: Some(now),
                local_model_listing: None,
                ..fixture_inputs()
            },
            &price_table,
        );
        assert!(!fresh.expired_for_decision(now));
    }

    #[serial_test::serial(routing_env)]
    #[test]
    fn decision_snapshot_rebuilds_when_local_listing_expires() {
        struct Restore(SnapshotStateForTest);
        impl Drop for Restore {
            fn drop(&mut self) {
                restore_snapshot_state_for_test(self.0.clone());
            }
        }

        let restore = Restore(capture_snapshot_state_for_test());
        assert!(
            std::env::var_os("PERMAGENT_PATH_ROOT").is_some_and(|root| {
                std::path::Path::new(&crate::config::Config::global().path())
                    .starts_with(std::path::PathBuf::from(root))
            }),
            "test config must be isolated under a temporary root"
        );
        let now = Utc::now();
        let endpoint = active_ollama_endpoint_ref();
        let observed_at = now - chrono::Duration::minutes(16);
        let expired = Arc::new(local_listing_snapshot(
            observed_at,
            &endpoint,
            &endpoint,
            observed_at,
            true,
        ));
        replace_decision_inputs_for_test(
            expired.clone(),
            endpoint.clone(),
            vec!["qwen3-coder:30b".into()],
            observed_at,
        );
        *LAST_LOCAL_PROBE.write().expect("local probe lock poisoned") = Some(CachedLocalProbe {
            models: vec!["qwen3-coder:30b".into()],
            endpoint_ref: endpoint.clone(),
            observed_at,
            succeeded: false,
            last_attempt_endpoint_ref: endpoint,
            last_attempt_at: now,
        });

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime");
        let (refreshed, generation) = runtime.block_on(decision_snapshot_with_generation());
        assert!(!Arc::ptr_eq(&expired, &refreshed));
        assert_eq!(
            refreshed
                .find("ollama", "qwen3-coder:30b")
                .unwrap()
                .availability,
            Availability::Unknown
        );
        assert_eq!(PUBLISHED_GENERATION.load(Ordering::Acquire), generation);
        drop(restore);
    }

    #[serial_test::serial(routing_env)]
    #[test]
    fn decision_snapshot_rebuilds_metadata_after_five_minutes_without_local_models() {
        struct Restore(SnapshotStateForTest);
        impl Drop for Restore {
            fn drop(&mut self) {
                restore_snapshot_state_for_test(self.0.clone());
            }
        }
        let restore = Restore(capture_snapshot_state_for_test());
        assert!(
            std::env::var_os("PERMAGENT_PATH_ROOT").is_some_and(|root| {
                std::path::Path::new(&crate::config::Config::global().path())
                    .starts_with(std::path::PathBuf::from(root))
            }),
            "test config must be isolated under a temporary root"
        );
        let now = Utc::now();
        let endpoint = active_ollama_endpoint_ref();
        let old_snapshot = Arc::new(build_snapshot(
            InventoryInputs {
                now: Some(now - DECISION_SNAPSHOT_MAX_AGE - chrono::Duration::seconds(1)),
                local_model_listing: None,
                ..fixture_inputs()
            },
            &price_table,
        ));
        replace_decision_inputs_for_test(old_snapshot.clone(), endpoint.clone(), Vec::new(), now);
        // Suppress a live probe while still exercising the public refresh path.
        *LAST_LOCAL_PROBE.write().expect("local probe lock poisoned") = Some(CachedLocalProbe {
            models: Vec::new(),
            endpoint_ref: endpoint.clone(),
            observed_at: now,
            succeeded: false,
            last_attempt_endpoint_ref: endpoint,
            last_attempt_at: now,
        });
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime");
        let (refreshed, generation) = runtime.block_on(decision_snapshot_with_generation());
        assert!(!Arc::ptr_eq(&old_snapshot, &refreshed));
        assert!(Utc::now().signed_duration_since(refreshed.built_at()) < DECISION_SNAPSHOT_MAX_AGE);
        assert_eq!(PUBLISHED_GENERATION.load(Ordering::Acquire), generation);
        drop(restore);
    }

    #[test]
    fn every_provider_type_appears_in_one_inventory() {
        let s = build(fixture_inputs());
        for (p, m) in [
            ("anthropic", "claude-sonnet-5"),
            ("openai", "gpt-5.6"),
            ("zai", "glm-5.3"),
            ("custom_deepseek", "deepseek-flash"),
            ("minimax", "MiniMax-M2.7"),
            ("moonshot", "kimi-k2.6"),
            ("ollama", "qwen3-coder:30b"),
            ("ollama", "minicpm5-2b-q8"),
            ("kimi_code", "kimi-for-coding"),
            ("anthropic", "acme-novel-1"),
        ] {
            assert!(has(&s, p, m), "{p}/{m} must be in the inventory");
        }
        let kinds: BTreeSet<ProviderKind> =
            s.candidates().iter().map(|c| c.provider_kind).collect();
        assert!(kinds.contains(&ProviderKind::Native));
        assert!(kinds.contains(&ProviderKind::Declarative));
        assert!(kinds.contains(&ProviderKind::Local));
        assert!(kinds.contains(&ProviderKind::Subscription));
    }

    #[test]
    fn a_configured_model_with_no_kb_row_is_kept_with_a_null_capability_card() {
        let s = build(fixture_inputs());
        let c = s.find("anthropic", "acme-novel-1").unwrap();
        assert!(c.sources.contains(&CandidateSource::RolePin));
        let card = c.capability_card();
        assert_eq!(card.orchestration_strength, None, "unknown, not zero");
        assert_eq!(card.edit_format_reliability, None);
        assert!(card.unrated);
        assert_eq!(s.capability_cards().len(), s.candidates().len());
    }

    #[test]
    fn a_missing_api_key_does_not_exclude_a_subscription_instance() {
        let s = build(fixture_inputs());
        let kimi = s.find("kimi_code", "kimi-for-coding").unwrap();
        assert!(!kimi.configured);
        assert_eq!(
            kimi.authenticated, None,
            "session auth is not key-detectable"
        );
        let c = EligibilityConstraints {
            automatic: false,
            ..Default::default()
        };
        assert!(!s
            .eligible_for(&c)
            .reasons_for(&kimi.candidate_id)
            .contains(&ExclusionReason::AuthMissing));
    }

    #[test]
    fn an_unconfigured_key_adapter_is_excluded_as_auth_missing_but_stays_visible() {
        let mut inputs = fixture_inputs();
        inputs.adapters[1].configured = false; // openai without a key
        let s = build(inputs);
        let c = s.find("openai", "gpt-5.6").unwrap();
        let r = s.eligible_for(&EligibilityConstraints {
            automatic: false,
            paid: PaidAuthorization::AllowAll,
            ..Default::default()
        });
        assert!(r
            .reasons_for(&c.candidate_id)
            .contains(&ExclusionReason::AuthMissing));
        assert!(r.considered.contains(&c.candidate_id));
    }

    #[test]
    fn configured_route_identities_are_preserved_across_equivalent_endpoints() {
        let mut inputs = fixture_inputs();
        // A declarative Ollama-engine provider pointing at the SAME deployment
        // as the native adapter. Its configured identity remains distinct.
        inputs.adapters.push(adapter(
            "custom_ollama_alias",
            ProviderType::Custom,
            contract(
                BillingClass::SelfHosted,
                AdapterLocality::Local,
                AdapterAuth::Keyless,
                Some("http://localhost:11434"),
            ),
            true,
            &["qwen3-coder:30b"],
        ));
        // A different deployment (another port) serving the same tag.
        inputs.adapters.push(adapter(
            "custom_ollama_other",
            ProviderType::Custom,
            contract(
                BillingClass::SelfHosted,
                AdapterLocality::Local,
                AdapterAuth::Keyless,
                Some("http://localhost:11500"),
            ),
            true,
            &["qwen3-coder:30b"],
        ));
        // A third-party host serving a similarly named model.
        inputs.adapters.push(adapter(
            "custom_thirdparty",
            ProviderType::Custom,
            contract(
                BillingClass::MeteredApi,
                AdapterLocality::Remote,
                AdapterAuth::ApiKey,
                Some("https://host.invalid:443"),
            ),
            true,
            &["qwen3-coder:30b"],
        ));
        let s = build(inputs);

        let same_tag: Vec<&ModelCandidate> = s
            .candidates()
            .iter()
            .filter(|c| c.requested_model == "qwen3-coder:30b")
            .collect();
        assert_eq!(
            same_tag.len(),
            4,
            "configured provider/model identities stay separate even at the same endpoint"
        );
        let native = s.find("ollama", "qwen3-coder:30b").unwrap();
        let configured_alias = s
            .find("custom_ollama_alias", "qwen3-coder:30b")
            .expect("configured alias remains an exact inventory route");
        assert_ne!(native.candidate_id, configured_alias.candidate_id);
        assert!(native.aliases.is_empty());
        assert!(configured_alias.aliases.is_empty());
        assert!(same_tag
            .iter()
            .any(|c| c.provider_id == "custom_ollama_other"));
        assert!(same_tag
            .iter()
            .any(|c| c.provider_id == "custom_thirdparty"));
    }

    #[test]
    fn paid_pin_authorizes_only_the_exact_configured_provider_identity() {
        let mut inputs = fixture_inputs();
        inputs.adapters.push(adapter(
            "custom_deepseek_alias",
            ProviderType::Custom,
            contract(
                BillingClass::MeteredApi,
                AdapterLocality::Remote,
                AdapterAuth::ApiKey,
                Some("https://api.deepseek.invalid:443"),
            ),
            true,
            &["deepseek-flash"],
        ));
        inputs.pins = vec![PinInput {
            label: "edit".into(),
            provider: "custom_deepseek_alias".into(),
            model: "deepseek-flash".into(),
        }];
        let snapshot = build(inputs);
        let canonical = snapshot.find("custom_deepseek", "deepseek-flash").unwrap();
        let pinned_alias = snapshot
            .find("custom_deepseek_alias", "deepseek-flash")
            .expect("same endpoint does not erase a configured alias route");
        assert_ne!(canonical.candidate_id, pinned_alias.candidate_id);
        assert!(snapshot
            .pinned_providers()
            .contains("custom_deepseek_alias"));
        assert!(!snapshot.pinned_providers().contains("custom_deepseek"));

        let constraints = EligibilityConstraints {
            automatic: false,
            paid: PaidAuthorization::PinnedRolesOnly,
            ..Default::default()
        };
        assert!(!snapshot
            .exclusions_for(pinned_alias, &constraints)
            .iter()
            .any(|exclusion| exclusion.reason == ExclusionReason::NotAuthorized));
        assert!(snapshot
            .exclusions_for(canonical, &constraints)
            .iter()
            .any(|exclusion| exclusion.reason == ExclusionReason::NotAuthorized));
    }

    #[test]
    fn candidates_with_no_concrete_endpoint_are_never_merged_by_name() {
        let mut inputs = fixture_inputs();
        inputs.adapters.push(adapter(
            "custom_anthropic_mirror",
            ProviderType::Custom,
            metered(),
            true,
            &["claude-sonnet-5"],
        ));
        let s = build(inputs);
        let n = s
            .candidates()
            .iter()
            .filter(|c| c.requested_model == "claude-sonnet-5")
            .count();
        assert_eq!(n, 2);
    }

    #[test]
    fn unknown_and_offline_entries_are_retained_with_reasons() {
        let mut inputs = fixture_inputs();
        inputs.unavailable_providers.insert("zai".to_string());
        let s = build(inputs);
        let zai = s.find("zai", "glm-5.3").unwrap();
        assert_eq!(zai.availability, Availability::Unavailable);
        let r = s.eligible_for(&EligibilityConstraints {
            automatic: false,
            paid: PaidAuthorization::AllowAll,
            ..Default::default()
        });
        assert!(r
            .reasons_for(&zai.candidate_id)
            .contains(&ExclusionReason::Unavailable));
        assert!(r.considered.contains(&zai.candidate_id), "still present");

        // Unknown availability is not success when the run requires confirmation.
        let sonnet = s.find("anthropic", "claude-sonnet-5").unwrap();
        assert_eq!(sonnet.availability, Availability::Unknown);
        let strict = s.eligible_for(&EligibilityConstraints {
            automatic: false,
            paid: PaidAuthorization::AllowAll,
            require_confirmed_availability: true,
            ..Default::default()
        });
        let ex = strict
            .exclusions
            .iter()
            .find(|e| {
                e.candidate_id == sonnet.candidate_id && e.reason == ExclusionReason::Unavailable
            })
            .expect("unconfirmed availability is excluded under a strict run");
        assert!(ex.detail.starts_with("availability_unconfirmed"));
    }

    #[test]
    fn fresh_provider_discovery_marks_available_and_stale_does_not() {
        let mut inputs = fixture_inputs();
        let model = |id: &str| DiscoveredModel {
            id: id.to_string(),
            context_limit: Some(200_000),
            recommended: false,
            priced: true,
            first_seen: None,
            last_seen: None,
        };
        inputs.discovered.insert(
            "anthropic".to_string(),
            DiscoveredSnapshot {
                models: vec![model("claude-sonnet-5")],
                last_updated_at: at() - Duration::hours(1),
            },
        );
        inputs.discovered.insert(
            "openai".to_string(),
            DiscoveredSnapshot {
                models: vec![model("gpt-5.6")],
                last_updated_at: at() - Duration::days(30),
            },
        );
        let s = build(inputs);
        assert_eq!(
            s.find("anthropic", "claude-sonnet-5").unwrap().availability,
            Availability::Available
        );
        assert_eq!(
            s.find("openai", "gpt-5.6").unwrap().availability,
            Availability::Unknown
        );
        assert_eq!(
            s.find("anthropic", "claude-sonnet-5")
                .unwrap()
                .context_limit,
            Some(200_000)
        );
    }

    #[test]
    fn paid_ollama_cloud_is_metered_never_local() {
        let s = build(fixture_inputs());
        let c = AdapterContract {
            billing: BillingClass::MeteredApi,
            locality: AdapterLocality::Remote,
            auth: AdapterAuth::ApiKey,
            is_cli: false,
            endpoint: Some("https://ollama.invalid:443".to_string()),
        };
        assert!(!contract_is_local(&c));
        let mut contracts = BTreeMap::new();
        contracts.insert("ollama_cloud".to_string(), c);
        contracts.insert(
            "ollama".to_string(),
            contract(
                BillingClass::SelfHosted,
                AdapterLocality::Local,
                AdapterAuth::Keyless,
                Some("http://localhost:11434"),
            ),
        );
        let legacy = |p: &str| p.contains("ollama"); // the bug the contract replaces
        assert_eq!(
            provider_is_local_with(&contracts, "ollama_cloud", legacy),
            (false, ClassificationBasis::AdapterContract)
        );
        assert_eq!(
            provider_is_local_with(&contracts, "ollama", legacy),
            (true, ClassificationBasis::AdapterContract)
        );
        // Inventory side: an ollama_cloud candidate is billed metered.
        let mut inputs = fixture_inputs();
        inputs.pins.push(PinInput {
            label: "review".to_string(),
            provider: "ollama_cloud".to_string(),
            model: "kimi-k2.6".to_string(),
        });
        let s2 = build(inputs);
        let cloud = s2.find("ollama_cloud", "kimi-k2.6").unwrap();
        assert_eq!(cloud.billing, BillingClass::MeteredApi);
        assert_eq!(cloud.price_status, PriceStatus::Priced);
        assert_ne!(cloud.price.as_ref().unwrap().input, Some(0.0));
        drop(s);
    }

    #[test]
    fn ollama_cloud_route_pin_does_not_inherit_the_local_adapter_price() {
        let mut inputs = fixture_inputs();
        inputs.pins.push(PinInput {
            label: "edit".into(),
            provider: "ollama".into(),
            model: "qwen3-coder:480b-cloud".into(),
        });
        let snapshot = build(inputs);
        let cloud = snapshot.find("ollama", "qwen3-coder:480b-cloud").unwrap();
        assert_eq!(cloud.locality, AdapterLocality::Remote);
        assert!(cloud.is_paid());
        assert_eq!(cloud.price_status, PriceStatus::Unpriced);
        assert!(cloud.price.is_none());
        let auto = snapshot.eligible_for(&EligibilityConstraints::default());
        assert!(auto
            .reasons_for(&cloud.candidate_id)
            .contains(&ExclusionReason::PriceUnknown));
        let local = snapshot.find("ollama", "qwen3-coder:30b").unwrap();
        assert_eq!(local.locality, AdapterLocality::Local);
        assert!(!local.is_paid());
    }

    #[test]
    fn remote_ollama_host_is_not_local_and_not_free() {
        let remote = contract(
            BillingClass::Unknown,
            AdapterLocality::Remote,
            AdapterAuth::Keyless,
            Some("http://gpu.invalid:11434"),
        );
        assert!(!contract_is_local(&remote));
        // Loopback claim without a self-hosted billing class is not local either.
        let proxy = contract(
            BillingClass::MeteredApi,
            AdapterLocality::Local,
            AdapterAuth::Keyless,
            Some("http://127.0.0.1:8080"),
        );
        assert!(!contract_is_local(&proxy));
    }

    #[test]
    fn name_fallback_is_used_only_when_no_adapter_is_registered() {
        let mut contracts = BTreeMap::new();
        contracts.insert(
            "custom_x".to_string(),
            contract(
                BillingClass::MeteredApi,
                AdapterLocality::Remote,
                AdapterAuth::ApiKey,
                None,
            ),
        );
        let always_local = |_: &str| true;
        assert_eq!(
            provider_is_local_with(&contracts, "custom_x", always_local),
            (false, ClassificationBasis::AdapterContract),
            "a registered adapter's contract wins over the name rule"
        );
        assert_eq!(
            provider_is_local_with(&contracts, "unregistered", always_local),
            (true, ClassificationBasis::NameFallback)
        );
        assert_eq!(
            provider_is_local_with(&BTreeMap::new(), "Anthropic", |_| false),
            (false, ClassificationBasis::NameFallback)
        );
    }

    #[test]
    fn unauthorized_and_unpriced_candidates_are_excluded_from_automatic_selection_but_visible() {
        let mut inputs = fixture_inputs();
        // An unpriced model on a registered paid provider the KB knows nothing about.
        inputs.adapters.push(adapter(
            "acme_cloud",
            ProviderType::Custom,
            metered(),
            true,
            &["acme-unlisted"],
        ));
        let s = build(inputs);

        let auto = EligibilityConstraints {
            role: Some(WorkflowRole::Edit),
            ..Default::default()
        };
        let r = s.eligible_for(&auto);

        let unpriced = s.find("acme_cloud", "acme-unlisted").unwrap();
        assert_eq!(unpriced.price_status, PriceStatus::Unpriced);
        let reasons = r.reasons_for(&unpriced.candidate_id);
        assert!(reasons.contains(&ExclusionReason::PriceUnknown));
        assert!(
            reasons.contains(&ExclusionReason::NotAuthorized),
            "default authorisation is pinned-role providers only"
        );
        assert!(reasons.contains(&ExclusionReason::RoleUnrated));
        assert!(r.considered.contains(&unpriced.candidate_id), "visible");

        // Authorised via the allow-list: the price/role gates still hold it back
        // from automatic selection, while an explicit choice may select it.
        let allow = EligibilityConstraints {
            paid: parse_paid_authorization(Some("acme_cloud, zai")),
            ..auto.clone()
        };
        let r2 = s.eligible_for(&allow);
        assert!(!r2
            .reasons_for(&unpriced.candidate_id)
            .contains(&ExclusionReason::NotAuthorized));
        assert!(r2
            .reasons_for(&unpriced.candidate_id)
            .contains(&ExclusionReason::PriceUnknown));
        let explicit = s.eligible_for(&allow.for_explicit_choice());
        assert!(explicit.eligible.contains(&unpriced.candidate_id));

        // A self-hosted candidate needs no paid authorisation and no price.
        let local = s.find("ollama", "qwen3-coder:30b").unwrap();
        assert!(r.eligible.contains(&local.candidate_id));
    }

    #[test]
    fn parse_paid_authorization_handles_unset_list_and_wildcard() {
        assert_eq!(
            parse_paid_authorization(None),
            PaidAuthorization::PinnedRolesOnly
        );
        assert_eq!(
            parse_paid_authorization(Some("  ")),
            PaidAuthorization::PinnedRolesOnly
        );
        assert_eq!(
            parse_paid_authorization(Some("*")),
            PaidAuthorization::AllowAll
        );
        assert_eq!(
            parse_paid_authorization(Some("a, b,,")),
            PaidAuthorization::AllowList(["a", "b"].iter().map(|s| s.to_string()).collect())
        );
    }

    #[test]
    fn model_enforcement_refusal_is_an_exclusion_and_an_invalid_pin() {
        let mut inputs = fixture_inputs();
        inputs.adapters.push(adapter(
            "cursor-agent",
            ProviderType::Builtin,
            AdapterContract {
                billing: BillingClass::Subscription,
                locality: AdapterLocality::Remote,
                auth: AdapterAuth::Session,
                is_cli: true,
                endpoint: None,
            },
            true,
            &["composer-2"],
        ));
        let s = build(inputs);
        let c = s.find("cursor-agent", "composer-2").unwrap();
        assert!(!c.model_enforceable);
        assert_eq!(c.provider_kind, ProviderKind::Cli);
        let r = s.eligible_for(&EligibilityConstraints {
            automatic: false,
            ..Default::default()
        });
        assert!(r
            .reasons_for(&c.candidate_id)
            .contains(&ExclusionReason::ModelUnenforceable));
        let err = resolve_role_candidate(
            &s,
            &EligibilityConstraints::default(),
            &RolePins {
                operator_pin: Some(RoleModel {
                    provider: "cursor-agent".to_string(),
                    model: "composer-2".to_string(),
                }),
                ..Default::default()
            },
        )
        .unwrap_err();
        match err {
            RouteError::InvalidPin { reasons, .. } => {
                assert!(reasons
                    .iter()
                    .any(|e| e.reason == ExclusionReason::ModelUnenforceable));
            }
            other => panic!("expected InvalidPin, got {other:?}"),
        }
    }

    fn rm(p: &str, m: &str) -> RoleModel {
        RoleModel {
            provider: p.to_string(),
            model: m.to_string(),
        }
    }

    #[test]
    fn explicit_pin_precedence_is_run_then_operator_then_site_then_derived_then_session() {
        let s = build(fixture_inputs());
        let c = EligibilityConstraints {
            paid: PaidAuthorization::AllowAll,
            ..Default::default()
        };
        let all = RolePins {
            run_pin: Some(rm("anthropic", "claude-sonnet-5")),
            operator_pin: Some(rm("openai", "gpt-5.6")),
            site_policy: Some(rm("zai", "glm-5.3")),
            derived: Some(rm("minimax", "MiniMax-M2.7")),
            session: Some(rm("moonshot", "kimi-k2.6")),
            declared_fallback: None,
        };
        let got = resolve_role_candidate(&s, &c, &all).unwrap();
        assert_eq!(
            (got.level, got.model.provider.as_str()),
            (PinLevel::RunPin, "anthropic")
        );

        let mut p = all.clone();
        p.run_pin = None;
        assert_eq!(
            resolve_role_candidate(&s, &c, &p).unwrap().level,
            PinLevel::OperatorPin
        );
        p.operator_pin = None;
        assert_eq!(
            resolve_role_candidate(&s, &c, &p).unwrap().level,
            PinLevel::SitePolicy
        );
        p.site_policy = None;
        assert_eq!(
            resolve_role_candidate(&s, &c, &p).unwrap().level,
            PinLevel::DerivedMap
        );
        p.derived = None;
        assert_eq!(
            resolve_role_candidate(&s, &c, &p).unwrap().level,
            PinLevel::SessionModel
        );
    }

    #[test]
    fn an_invalid_explicit_pin_errors_instead_of_switching_vendor() {
        let mut inputs = fixture_inputs();
        inputs.unavailable_providers.insert("openai".to_string());
        let s = build(inputs);
        let c = EligibilityConstraints {
            paid: PaidAuthorization::AllowAll,
            ..Default::default()
        };
        let pins = RolePins {
            operator_pin: Some(rm("openai", "gpt-5.6")),
            derived: Some(rm("anthropic", "claude-sonnet-5")),
            session: Some(rm("anthropic", "claude-sonnet-5")),
            ..Default::default()
        };
        let err = resolve_role_candidate(&s, &c, &pins).unwrap_err();
        assert!(matches!(
            err,
            RouteError::InvalidPin {
                level: PinLevel::OperatorPin,
                not_in_inventory: false,
                ..
            }
        ));
        // A pin to a model the inventory has never heard of is visible too.
        let err = resolve_role_candidate(
            &s,
            &c,
            &RolePins {
                run_pin: Some(rm("nobody", "nothing")),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(matches!(
            err,
            RouteError::InvalidPin {
                not_in_inventory: true,
                ..
            }
        ));
        // Only an operator-DECLARED fallback may replace it, and it says so.
        let with_fallback = RolePins {
            declared_fallback: Some(rm("anthropic", "claude-sonnet-5")),
            ..pins.clone()
        };
        let got = resolve_role_candidate(&s, &c, &with_fallback).unwrap();
        assert!(got.used_declared_fallback);
        assert_eq!(got.level, PinLevel::OperatorPin);
    }

    #[test]
    fn an_empty_route_is_typed_no_route_not_a_fabricated_anchor() {
        let s = build(fixture_inputs());
        let c = EligibilityConstraints {
            paid: PaidAuthorization::AllowAll,
            ..Default::default()
        };
        let err = resolve_role_candidate(
            &s,
            &c,
            &RolePins {
                derived: Some(rm("nobody", "nothing")),
                ..Default::default()
            },
        )
        .unwrap_err();
        match err {
            RouteError::NoRoute { skipped } => {
                assert_eq!(skipped.len(), 1);
                assert_eq!(skipped[0].0, PinLevel::DerivedMap);
            }
            other => panic!("expected NoRoute, got {other:?}"),
        }
    }

    #[test]
    fn the_ladder_has_no_anchor_when_the_anchor_is_not_eligible() {
        // Anthropic is present but unconfigured, so the Haiku-class anchor is
        // not eligible and nothing stands in for it.
        let mut inputs = fixture_inputs();
        inputs.adapters[0].configured = false;
        inputs.adapters[0]
            .known_models
            .push(("claude-haiku-4-5-20251001".to_string(), None));
        let s = build(inputs);
        let ladder = s.ladder_view(
            &EligibilityConstraints {
                paid: PaidAuthorization::AllowAll,
                automatic: false,
                ..Default::default()
            },
            Workload::REFERENCE,
            Some(("anthropic", "claude-haiku-4-5-20251001")),
        );
        assert_eq!(ladder.anchor, None);
        assert!(ladder.anchor_note.starts_with("no anchor:"));
        assert!(ladder.anchor_note.contains("auth_missing"));
        assert!(ladder.rungs.iter().all(|r| r.provider_id != "anthropic"));

        // Absent from the inventory entirely: also no anchor.
        let ladder = s.ladder_view(
            &EligibilityConstraints::default(),
            Workload::REFERENCE,
            Some(("not-registered", "x")),
        );
        assert_eq!(ladder.anchor, None);
        assert!(ladder.anchor_note.contains("not in the inventory"));
    }

    #[test]
    fn the_ladder_ranks_native_local_and_models_above_any_anchor_by_workload_cost() {
        let s = build(fixture_inputs());
        let c = EligibilityConstraints {
            paid: PaidAuthorization::AllowAll,
            automatic: false,
            ..Default::default()
        };
        let ladder = s.ladder_view(&c, Workload::REFERENCE, None);
        let costs: Vec<f64> = ladder.rungs.iter().map(|r| r.estimated_cost_usd).collect();
        assert!(
            costs.windows(2).all(|w| w[0] <= w[1]),
            "sorted cheapest first"
        );
        let providers: BTreeSet<&str> = ladder
            .rungs
            .iter()
            .map(|r| r.provider_id.as_str())
            .collect();
        for p in ["anthropic", "openai", "zai", "ollama", "kimi_code"] {
            assert!(
                providers.contains(p),
                "{p} is a rung regardless of implementation type"
            );
        }
        // gpt-5.6 (24 USD per 1M in + 1M out here) is above a 6 USD anchor and still ranked.
        assert!(ladder.rungs.iter().any(|r| r.requested_model == "gpt-5.6"));
        // The workload is a parameter: output-heavy ordering can differ.
        let out_heavy = s.ladder_view(
            &c,
            Workload {
                input_mtok: 0.1,
                output_mtok: 5.0,
            },
            None,
        );
        let sonnet = |l: &InventoryLadder| {
            l.rungs
                .iter()
                .find(|r| r.requested_model == "claude-sonnet-5")
                .unwrap()
                .estimated_cost_usd
        };
        assert!((sonnet(&ladder) - 12.0).abs() < 1e-9);
        assert!((sonnet(&out_heavy) - 50.2).abs() < 1e-9);
    }

    #[test]
    fn snapshot_ids_are_deterministic_and_change_with_the_facts() {
        let a = build(fixture_inputs());
        let b = build(fixture_inputs());
        assert_eq!(a.snapshot_id(), b.snapshot_id());

        let mut later = fixture_inputs();
        later.now = Some(at() + Duration::minutes(5));
        assert_eq!(
            build(later).snapshot_id(),
            a.snapshot_id(),
            "observation time alone is not a change"
        );

        let mut billing = fixture_inputs();
        billing.adapters[6].contract.billing = BillingClass::Unknown;
        assert_ne!(build(billing).snapshot_id(), a.snapshot_id());

        let mut priced = fixture_inputs();
        priced.price_snapshot_id = "price-other".to_string();
        assert_ne!(build(priced).snapshot_id(), a.snapshot_id());

        let mut model_list = fixture_inputs();
        model_list.adapters[0]
            .known_models
            .push(("claude-new".to_string(), None));
        assert_ne!(build(model_list).snapshot_id(), a.snapshot_id());
        assert_eq!(a.price_snapshot_id(), "price-fixture");
        assert_eq!(a.roster_version(), "roster-fixture");
    }

    #[test]
    fn snapshot_identity_tracks_tool_support_but_not_observation_refresh_time() {
        let now = at();
        let mut fresh = fixture_inputs();
        fresh
            .tool_support_observations
            .push(OllamaToolSupportObservation {
                provider_id: "ollama".to_string(),
                endpoint_ref: "http://localhost:11434".to_string(),
                requested_model: "qwen3-coder:30b".to_string(),
                source: "ollama_api_show_capabilities".to_string(),
                observed_at: now,
            });
        let fresh_snapshot = build(fresh.clone());
        assert_eq!(
            fresh_snapshot
                .find("ollama", "qwen3-coder:30b")
                .unwrap()
                .supports_tools,
            Some(true)
        );

        let mut refreshed = fresh.clone();
        refreshed.now = Some(now + Duration::minutes(5));
        refreshed.tool_support_observations[0].observed_at = now + Duration::minutes(5);
        assert_eq!(
            build(refreshed).snapshot_id(),
            fresh_snapshot.snapshot_id(),
            "refreshing the same endpoint/model/source evidence does not change semantic identity"
        );

        let mut unknown = fixture_inputs();
        unknown.now = Some(now + Duration::minutes(16));
        let unknown_snapshot = build(unknown);
        let mut expired = fresh;
        expired.now = Some(now + Duration::minutes(16));
        let expired_snapshot = build(expired);
        assert_eq!(
            expired_snapshot
                .find("ollama", "qwen3-coder:30b")
                .unwrap()
                .supports_tools,
            None,
            "expired evidence becomes unknown"
        );
        assert_eq!(
            expired_snapshot.snapshot_id(),
            unknown_snapshot.snapshot_id(),
            "expired evidence has the same identity as no evidence"
        );
        assert_ne!(
            expired_snapshot.snapshot_id(),
            fresh_snapshot.snapshot_id(),
            "expiry changes the snapshot identity"
        );
    }

    #[test]
    fn price_snapshot_id_tracks_the_table_state() {
        let a = price_snapshot_id_from_status(Some("{\"source\":\"bundled\"}"));
        let b = price_snapshot_id_from_status(Some("{\"source\":\"cached\"}"));
        assert_ne!(a, b);
        assert_eq!(
            a,
            price_snapshot_id_from_status(Some("{\"source\":\"bundled\"}"))
        );
        assert_eq!(price_snapshot_id_from_status(None), "price-unavailable");
    }

    #[test]
    fn candidate_ids_separate_endpoint_billing_and_model() {
        let base = candidate_id_for(
            "p",
            Some("http://a:1"),
            "m",
            BillingClass::SelfHosted,
            AdapterLocality::Local,
        );
        assert_eq!(
            base,
            candidate_id_for(
                "p",
                Some("http://a:1"),
                "m",
                BillingClass::SelfHosted,
                AdapterLocality::Local
            )
        );
        assert_ne!(
            base,
            candidate_id_for(
                "p",
                Some("http://a:2"),
                "m",
                BillingClass::SelfHosted,
                AdapterLocality::Local
            )
        );
        assert_ne!(
            base,
            candidate_id_for(
                "p",
                Some("http://a:1"),
                "m2",
                BillingClass::SelfHosted,
                AdapterLocality::Local
            )
        );
        assert_ne!(
            base,
            candidate_id_for(
                "p",
                Some("http://a:1"),
                "m",
                BillingClass::MeteredApi,
                AdapterLocality::Local
            )
        );
        assert_ne!(
            base,
            candidate_id_for(
                "q",
                Some("http://a:1"),
                "m",
                BillingClass::SelfHosted,
                AdapterLocality::Local
            )
        );
    }

    /// SHADOW GATE. Expanding the inventory (native, declarative, subscription,
    /// a configured model absent from the KB) must not change which model any
    /// role uses in the current default configuration: the control map is
    /// derived from the legacy available set alone.
    #[test]
    fn shadow_default_role_map_is_unchanged_by_inventory_expansion() {
        let legacy = vec![
            AvailableModel::new("openai", "gpt-5.6"),
            AvailableModel::new("openai", "gpt-5.6-mini"),
            AvailableModel::new("ollama", "qwen3-coder"),
        ];
        let before = super::super::derived::derive_role_map(&legacy);
        assert!(
            !before.is_empty(),
            "the default configuration derives something"
        );

        // A minimal inventory carrying exactly the legacy models.
        let mut small = InventoryInputs {
            price_snapshot_id: "p".to_string(),
            roster_version: "r".to_string(),
            now: Some(at()),
            ..Default::default()
        };
        small.adapters = vec![
            adapter(
                "openai",
                ProviderType::Preferred,
                metered(),
                true,
                &["gpt-5.6", "gpt-5.6-mini"],
            ),
            adapter(
                "ollama",
                ProviderType::Preferred,
                contract(
                    BillingClass::SelfHosted,
                    AdapterLocality::Local,
                    AdapterAuth::Keyless,
                    Some("http://localhost:11434"),
                ),
                true,
                &["qwen3-coder"],
            ),
        ];
        let small_snapshot = build(small);
        let constraints = EligibilityConstraints {
            paid: PaidAuthorization::AllowAll,
            ..Default::default()
        };
        let small_report = shadow_role_report(&small_snapshot, &legacy, &constraints);
        assert!(small_report.missing_from_inventory.is_empty());

        // The fully expanded inventory, which also carries every legacy model.
        let mut big_inputs = fixture_inputs();
        for m in &legacy {
            big_inputs.pins.push(PinInput {
                label: "shadow".to_string(),
                provider: m.provider.clone(),
                model: m.model.clone(),
            });
        }
        big_inputs.adapters[1]
            .known_models
            .push(("gpt-5.6-mini".to_string(), None));
        let big = build(big_inputs);
        let report = shadow_role_report(&big, &legacy, &constraints);
        assert!(report.missing_from_inventory.is_empty());
        assert!(
            big.candidates().len() > small_snapshot.candidates().len(),
            "the expanded inventory really is larger"
        );

        assert_eq!(
            report.control.by_role, before.by_role,
            "the acting map must not move when the inventory grows"
        );
        assert_eq!(report.control.by_role, small_report.control.by_role);
        // The expanded view is allowed to differ; it is only a comparison.
        let _ = &report.differences;
        let _ = &report.expanded;
    }

    #[test]
    fn shadow_report_flags_a_legacy_model_the_inventory_does_not_carry() {
        let s = build(fixture_inputs());
        let legacy = vec![AvailableModel::new("anthropic", "claude-never-listed")];
        let report = shadow_role_report(&s, &legacy, &EligibilityConstraints::default());
        assert_eq!(report.missing_from_inventory, legacy);
    }

    #[test]
    fn provider_kind_comes_from_the_adapter_contract() {
        let sub = contract(
            BillingClass::Subscription,
            AdapterLocality::Remote,
            AdapterAuth::Session,
            None,
        );
        assert_eq!(
            provider_kind(ProviderType::Preferred, &sub),
            ProviderKind::Subscription
        );
        let mut cli = sub.clone();
        cli.is_cli = true;
        assert_eq!(
            provider_kind(ProviderType::Builtin, &cli),
            ProviderKind::Cli
        );
        let local = contract(
            BillingClass::SelfHosted,
            AdapterLocality::Local,
            AdapterAuth::Keyless,
            None,
        );
        assert_eq!(
            provider_kind(ProviderType::Declarative, &local),
            ProviderKind::Local
        );
        assert_eq!(
            provider_kind(ProviderType::Declarative, &metered()),
            ProviderKind::Declarative
        );
        assert_eq!(
            provider_kind(ProviderType::Preferred, &metered()),
            ProviderKind::Native
        );
    }

    #[test]
    fn real_native_adapters_declare_metered_remote_by_default() {
        use crate::providers::base::ProviderDef;
        for c in [
            crate::providers::anthropic::AnthropicProvider::adapter_contract(),
            crate::providers::openai::OpenAiProvider::adapter_contract(),
            crate::providers::zai::ZaiProvider::adapter_contract(),
        ] {
            assert_eq!(c.billing, BillingClass::MeteredApi);
            assert_eq!(c.locality, AdapterLocality::Remote);
            assert!(!contract_is_local(&c));
        }
        let kimi = crate::providers::kimicode::KimiCodeProvider::adapter_contract();
        assert_eq!(kimi.billing, BillingClass::Subscription);
        assert_eq!(kimi.auth, AdapterAuth::Session);
    }

    #[test]
    fn role_candidates_manifest_expands_roles_and_marks_legacy_aliases() {
        let s = build(fixture_inputs());
        let m = s.role_candidates_manifest(&[
            (WorkflowRole::Edit, rm("anthropic", "claude-sonnet-5")),
            (WorkflowRole::Review, rm("nobody", "nothing")),
        ]);
        assert_eq!(m["edit"]["provider_id"], "anthropic");
        assert_eq!(m["edit"]["billing_class"], "metered_api");
        assert_eq!(m["edit"]["price_snapshot_id"], "price-fixture");
        assert_eq!(m["edit"]["inventory_snapshot_id"], s.snapshot_id());
        assert_eq!(m["edit"]["legacy_alias"], false);
        assert_eq!(m["review"]["legacy_alias"], true);
    }

    #[test]
    fn escalation_and_reproducer_pins_are_gathered_as_role_pins() {
        let cfg: BTreeMap<&str, &str> = [
            ("PERMAGENT_ROLE_WORKER_ESCALATION_PROVIDER", "zai"),
            ("PERMAGENT_ROLE_WORKER_ESCALATION_MODEL", "glm-5.3"),
            ("PERMAGENT_ROLE_REPRODUCER_PROVIDER", "openai"),
            ("PERMAGENT_ROLE_REPRODUCER_MODEL", "  "),
            ("ORCHESTRATOR_DECOMPOSITION_PROVIDER", "openai"),
            ("ORCHESTRATOR_DECOMPOSITION_MODEL", "gpt-5.6"),
        ]
        .into_iter()
        .collect();
        let read = |k: &str| cfg.get(k).map(|v| v.to_string());
        let pins = auxiliary_role_pins(&read);
        assert_eq!(pins.len(), 2, "a half-configured reproducer is off");
        assert_eq!(
            (pins[0].provider.as_str(), pins[0].model.as_str()),
            ("zai", "glm-5.3")
        );

        // As inventory pins they are RolePin candidates, so their providers
        // are in the default paid authorisation.
        let mut inputs = fixture_inputs();
        inputs.pins.extend(pins);
        let s = build(inputs);
        let c = s.find("zai", "glm-5.3").unwrap();
        assert!(c.sources.contains(&CandidateSource::RolePin));
        assert!(s.pinned_providers().contains("zai"));
        assert!(s.pins().iter().any(|pin| {
            pin.label == "orchestrator_decomposition"
                && pin.provider == "openai"
                && pin.model == "gpt-5.6"
        }));
    }

    #[test]
    fn configured_model_awareness_is_separate_from_coding_spend_authority() {
        let cfg: BTreeMap<&str, &str> = [
            ("chat_provider", "chat_vendor"),
            ("chat_model", "chat-model"),
            ("harness_provider", "harness_vendor"),
            ("harness_model", "harness-model"),
            ("voice_provider", "voice_vendor"),
            ("voice_model", "voice-model"),
            ("PERMAGENT_PACK_EDIT_PROVIDER", "pack_vendor"),
            ("PERMAGENT_PACK_EDIT_MODEL", "pack-model"),
        ]
        .into_iter()
        .collect();
        let read = |key: &str| cfg.get(key).map(|value| value.to_string());
        let pins = configured_awareness_pins(&read);
        assert_eq!(pins.len(), 4);

        let mut inputs = fixture_inputs();
        inputs.pins = pins;
        let snapshot = build(inputs);
        for (provider, model) in [
            ("chat_vendor", "chat-model"),
            ("harness_vendor", "harness-model"),
            ("voice_vendor", "voice-model"),
            ("pack_vendor", "pack-model"),
        ] {
            let candidate = snapshot
                .find(provider, model)
                .expect("every configured pair remains visible");
            assert!(candidate.sources.contains(&CandidateSource::RolePin));
        }

        let authorized = snapshot.pinned_providers();
        assert!(!authorized.contains("chat_vendor"));
        assert!(!authorized.contains("voice_vendor"));
        assert!(authorized.contains("harness_vendor"));
        assert!(authorized.contains("pack_vendor"));
    }

    #[test]
    fn changing_a_pin_label_changes_snapshot_identity_without_changing_candidates() {
        let mut edit_pin = fixture_inputs();
        edit_pin.pins = vec![PinInput {
            label: "edit".into(),
            provider: "openai".into(),
            model: "gpt-5.6".into(),
        }];
        let mut chat_pin = edit_pin.clone();
        chat_pin.pins[0].label = "chat".into();
        let edit = build(edit_pin);
        let chat = build(chat_pin);
        assert_eq!(
            edit.candidates()
                .iter()
                .map(|candidate| candidate.candidate_id.clone())
                .collect::<BTreeSet<_>>(),
            chat.candidates()
                .iter()
                .map(|candidate| candidate.candidate_id.clone())
                .collect::<BTreeSet<_>>()
        );
        assert_ne!(edit.snapshot_id(), chat.snapshot_id());
        assert_eq!(edit.pins()[0].label, "edit");
        assert_eq!(chat.pins()[0].label, "chat");
    }

    #[test]
    fn only_validated_graduation_enters_routing_role_evidence() {
        use super::super::capability_directory::RoleEvidence;
        let today = Utc::now().date_naive();
        let failed_with_run = RoleEvidence::new(
            false,
            false,
            None,
            None,
            vec!["real-failed-run".into()],
            None,
            None,
            None,
            today,
        )
        .expect("a failed run may be recorded without claiming graduation");
        let graduated = RoleEvidence::new(
            true,
            true,
            Some(1.0),
            Some(1.0),
            vec!["validated-run".into()],
            None,
            None,
            Some(today),
            today,
        )
        .expect("graduation must pass the persisted quality contract");
        let roles = BTreeMap::from([
            ("edit".to_string(), failed_with_run),
            ("review".to_string(), graduated),
        ]);
        assert_eq!(
            graduated_role_names(&roles),
            vec!["review".to_string()],
            "run IDs alone must not make a failed role eligible for Laya graduation"
        );
    }

    #[test]
    fn roster_version_is_order_independent_and_content_sensitive() {
        let a = vec![
            ("p".to_string(), "a".to_string()),
            ("p".to_string(), "b".to_string()),
        ];
        let b = vec![
            ("p".to_string(), "b".to_string()),
            ("p".to_string(), "a".to_string()),
        ];
        assert_eq!(roster_version_of(&a), roster_version_of(&b));
        assert_ne!(roster_version_of(&a), roster_version_of(&a[..1]));
    }

    #[test]
    fn a_custom_endpoint_keeps_only_advertised_pinned_and_session_models() {
        let mut inputs = fixture_inputs();
        inputs
            .cached_metadata
            .push(("openai".into(), "catalogue-row".into(), Some(128_000)));
        inputs.discovered.insert(
            "openai".into(),
            DiscoveredSnapshot {
                models: vec![DiscoveredModel {
                    id: "served-by-endpoint".into(),
                    context_limit: Some(64_000),
                    recommended: false,
                    priced: false,
                    first_seen: Some(at()),
                    last_seen: Some(at()),
                }],
                last_updated_at: at(),
            },
        );
        inputs.pins.extend(session_pins(
            None,
            Some(("openai".into(), "session-model".into())),
        ));
        scope_catalogues_to_endpoints(&mut inputs, &BTreeSet::from(["openai".to_string()]));
        let s = build(inputs);

        assert!(
            !has(&s, "openai", "gpt-5.6"),
            "adapter catalogue is out of scope"
        );
        assert!(
            !has(&s, "openai", "catalogue-row"),
            "shipped metadata rows are out of scope"
        );
        assert!(s.find("openai", "served-by-endpoint").unwrap().configured);
        assert!(s.find("openai", "session-model").unwrap().configured);
        assert!(
            has(&s, "anthropic", "claude-sonnet-5"),
            "an adapter on its default endpoint keeps its catalogue"
        );
    }

    #[test]
    fn a_host_noted_session_route_is_awareness_only_and_config_keeps_its_label() {
        let configured = Some(("p".to_string(), "m".to_string()));
        let pins = session_pins(configured.clone(), Some(("p".into(), "m".into())));
        assert_eq!(pins.len(), 1, "the same route is not pinned twice");
        assert_eq!(pins[0].label, "session");

        let pins = session_pins(configured, Some(("q".into(), "n".into())));
        assert_eq!(pins.len(), 2);
        assert_eq!(pins[1].label, ACTIVE_SESSION_PIN_LABEL);
        assert!(!pin_authorizes_coding_spend(ACTIVE_SESSION_PIN_LABEL));
        assert!(pin_authorizes_coding_spend("session"));

        assert!(session_pins(None, Some((" ".into(), "m".into()))).is_empty());
    }

    /// Routing-only backstop: an adapter configured only by compiled defaults
    /// routes a model only where an observation or a pin names it; its catalogue
    /// entries stay visible but are not configured for routing.
    #[test]
    fn a_default_only_adapter_routes_only_what_an_observation_or_a_pin_names() {
        let mut inputs = fixture_inputs();
        inputs.adapters.push(adapter(
            "keyless_default",
            ProviderType::Declarative,
            contract(
                BillingClass::SelfHosted,
                AdapterLocality::Remote,
                AdapterAuth::Keyless,
                Some("http://10.0.0.5:8080"),
            ),
            true,
            &["catalogue-only", "advertised", "pinned"],
        ));
        inputs.discovered.insert(
            "keyless_default".into(),
            DiscoveredSnapshot {
                models: vec![DiscoveredModel {
                    id: "advertised".into(),
                    context_limit: Some(32_000),
                    recommended: false,
                    priced: false,
                    first_seen: Some(at()),
                    last_seen: Some(at()),
                }],
                last_updated_at: at(),
            },
        );
        inputs.pins.push(PinInput {
            label: "local".into(),
            provider: "keyless_default".into(),
            model: "pinned".into(),
        });
        inputs.configured_by_default =
            BTreeSet::from(["keyless_default".to_string(), "ollama".to_string()]);
        let s = build(inputs);

        let catalogue_only = s
            .find("keyless_default", "catalogue-only")
            .expect("still visible");
        assert!(!catalogue_only.configured);
        assert!(s.find("keyless_default", "advertised").unwrap().configured);
        assert!(s.find("keyless_default", "pinned").unwrap().configured);
        assert!(
            s.find("ollama", "qwen3-coder:30b").unwrap().configured,
            "a fresh local listing is an observation"
        );
    }

    /// The same adapter with its endpoint explicitly set (not in the
    /// configured-by-default set) keeps every catalogue route, as before.
    #[test]
    fn an_explicitly_configured_keyless_adapter_keeps_its_catalogue_routes() {
        let mut inputs = fixture_inputs();
        inputs.adapters.push(adapter(
            "keyless_default",
            ProviderType::Declarative,
            contract(
                BillingClass::SelfHosted,
                AdapterLocality::Remote,
                AdapterAuth::Keyless,
                Some("http://10.0.0.5:8080"),
            ),
            true,
            &["catalogue-only"],
        ));
        let s = build(inputs);
        assert!(
            s.find("keyless_default", "catalogue-only")
                .unwrap()
                .configured
        );
    }

    /// The owner turned a coding tool off: the router's inventory no longer offers
    /// its CLI-backed providers, for an automatic pick or a pin alike, and a role
    /// pinned to it fails with a message that says why (or takes its declared
    /// fallback), never switching silently.
    #[test]
    fn a_turned_off_coding_tool_leaves_the_router_inventory() {
        let mut inputs = fixture_inputs();
        let mut cli = contract(
            BillingClass::Subscription,
            AdapterLocality::Remote,
            AdapterAuth::Session,
            None,
        );
        cli.is_cli = true;
        inputs.adapters.push(adapter(
            "codex-acp",
            ProviderType::Builtin,
            cli,
            true,
            &["current"],
        ));
        let snapshot = build(inputs);
        let cand = snapshot
            .find("codex-acp", "current")
            .expect("candidate present");
        let constraints = EligibilityConstraints {
            automatic: false,
            paid: PaidAuthorization::AllowAll,
            ..Default::default()
        };
        let turned_off = |ex: &[Exclusion]| ex.iter().any(|e| e.detail.contains("turned off"));

        // On: nothing about it is turned off.
        crate::config::worker_probe::with_disabled_workers(&[], || {
            assert!(!turned_off(&snapshot.exclusions_for(cand, &constraints)));
        });
        // Off: excluded from the eligible set, with the reason recorded.
        crate::config::worker_probe::with_disabled_workers(&["codex"], || {
            let ex = snapshot.exclusions_for(cand, &constraints);
            assert!(turned_off(&ex), "{ex:?}");
            let result = snapshot.eligible_for(&constraints);
            assert!(!result.eligible.contains(&cand.candidate_id));
            assert!(result.considered.contains(&cand.candidate_id));
            // A role pinned to it fails loudly, naming the reason.
            let pins = RolePins {
                operator_pin: Some(RoleModel {
                    provider: "codex-acp".into(),
                    model: "current".into(),
                }),
                ..Default::default()
            };
            let err = resolve_role_candidate(&snapshot, &constraints, &pins).unwrap_err();
            assert!(err.to_string().contains("turned off"), "{err}");
            // Other tools are unaffected.
            let other = snapshot.find("anthropic", "claude-sonnet-5").unwrap();
            assert!(!turned_off(&snapshot.exclusions_for(other, &constraints)));
        });
    }
}
