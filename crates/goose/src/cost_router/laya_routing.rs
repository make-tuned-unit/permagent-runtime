//! Local Laya shadow decisions for individual DAG-node dispatches.
//!
//! A proposal is recorded beside the deterministic route. It never changes that route. The
//! endpoint is opt-in and the client enforces literal-loopback HTTP, so there is no hosted or
//! paid fallback. Durable records contain hashes and routing facts, never task text.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::Write;
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex as StdMutex};
use std::time::{Duration, Instant};

use serde::Serialize;
use sha2::{Digest, Sha256};
use tokio::sync::{watch, Mutex as AsyncMutex};

use super::inventory::{EligibilityConstraints, LocalityRequirement, PaidAuthorization};
use super::laya_client::{LayaClient, LayaClientConfig, LayaDecision, LayaError};
use super::laya_policy::{
    build_laya_decision_view, LayaDecisionView, LayaRosterEntry, LayaShortlist, LocalPreference,
    QualityRequirement, MAX_LAYA_ROSTER_ENTRIES, MAX_LAYA_SHORTLIST,
};
use super::recommend::WorkflowRole;

pub const LAYA_ROUTING_LOG_FILE: &str = "laya-routing.jsonl";
const MAX_STATE_CHARS: usize = 4_000;
const MAX_CACHED_DECISIONS: usize = 128;
const MAX_RECORDED_EXCLUSIONS: usize = 128;
const FAILED_DECISION_TTL: Duration = Duration::from_secs(5);

/// The route already selected by the normal dispatch path. This is recorded as an observation;
/// Laya is never allowed to mutate it in shadow mode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AppliedRoute {
    pub role: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub source: Option<String>,
}

/// Minimal in-memory input for one node. The task text is sent only to the explicitly configured
/// local Laya service; it is reduced and hashed before anything is persisted.
#[derive(Debug, Clone)]
pub struct NodeDispatchInput<'a> {
    pub node_id: &'a str,
    pub role: Option<WorkflowRole>,
    pub title: &'a str,
    pub description: &'a str,
    pub applied_route: AppliedRoute,
    pub min_context_tokens: Option<usize>,
    pub require_tools: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CandidateLabel {
    pub label: String,
    pub candidate_id: String,
    pub provider: String,
    pub model: String,
    pub provider_kind: String,
    pub billing: String,
    pub locality: String,
    pub evidence: String,
    #[serde(default)]
    pub tool_support_evidence: Option<super::inventory::ToolSupportEvidence>,
    pub cost_basis: String,
    pub comparison_cost_usd: Option<f64>,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LayaProposal {
    pub label: String,
    pub candidate_id: String,
    pub provider: String,
    pub model: String,
    pub answer_confidence: f64,
    pub probabilities: BTreeMap<String, f64>,
    pub inference_model: String,
    pub checkpoint: String,
    pub checkpoint_repo: Option<String>,
    pub checkpoint_revision: Option<String>,
    pub calibration_identity: Option<String>,
    pub routing_reason_hash: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub state_tokens: u64,
    pub abstention_threshold: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LayaRoutingReceipt {
    pub schema_version: u32,
    pub recorded_at: String,
    pub node_id: String,
    pub mode: String,
    pub status: String,
    pub applied_route: AppliedRoute,
    /// The deterministic route before a fixed development-trial proposal was
    /// applied. Ordinary shadow receipts leave this absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub counterfactual_route: Option<AppliedRoute>,
    pub proposal: Option<LayaProposal>,
    /// The reported routing alias is not a verified artifact revision; errors and abstentions
    /// remain explicitly unknown rather than inheriting provenance from a previous decision.
    pub laya_provenance_status: String,
    pub fallback_provenance: String,
    pub inventory_snapshot_id: Option<String>,
    pub price_snapshot_id: Option<String>,
    pub policy_version: Option<String>,
    pub policy_hash: Option<String>,
    /// False only under the explicit shadow-only relaxation environment setting.
    pub graduation_required: Option<bool>,
    pub required_context_tokens: Option<usize>,
    pub context_gate_status: String,
    pub tool_support_required: bool,
    pub input_hash: String,
    pub question_hash: Option<String>,
    pub client_config_hash: Option<String>,
    pub decision_cache_reused: bool,
    pub labels: Vec<CandidateLabel>,
    pub omitted_candidate_ids: Vec<String>,
    pub exclusions: Vec<super::laya_policy::LayaExclusion>,
    pub exclusions_omitted: usize,
    /// Complete configured/source-qualified model awareness facts. Choice
    /// membership is separately constrained by `labels`.
    #[serde(default)]
    pub configured_roster: Vec<LayaRosterEntry>,
    #[serde(default)]
    pub roster_complete: bool,
    #[serde(default)]
    pub roster_omitted_count: usize,
    #[serde(default)]
    pub roster_digest: Option<String>,
}

#[derive(Debug, Clone)]
struct RoutingSettings {
    mode: RoutingMode,
    client: LayaClientConfig,
    allow_ungraduated_shadow: bool,
    strict_local_trial: bool,
    config_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RoutingMode {
    Off,
    Shadow,
    Applied,
    Unsupported(String),
}

impl RoutingSettings {
    fn from_env() -> Self {
        let mode = parse_mode(env_value("PERMAGENT_LAYA_MODE").as_deref());
        let mut config_errors = Vec::new();
        let base_url = env_string(
            "PERMAGENT_LAYA_URL",
            "http://127.0.0.1:8000/",
            &mut config_errors,
        );
        let checkpoint_alias =
            env_string("PERMAGENT_LAYA_CHECKPOINT", "english", &mut config_errors);
        let timeout_ms = env_number("PERMAGENT_LAYA_TIMEOUT_MS", 1_500u64, &mut config_errors);
        let max_len = env_number("PERMAGENT_LAYA_MAX_LEN", 512usize, &mut config_errors);
        let head_max_len = env_number("PERMAGENT_LAYA_HEAD_MAX_LEN", 192usize, &mut config_errors);
        let confidence = env_number(
            "PERMAGENT_LAYA_SHADOW_MIN_ANSWER_CONFIDENCE",
            0.90f64,
            &mut config_errors,
        );
        let allow_ungraduated_shadow = match env_value("PERMAGENT_LAYA_ALLOW_UNGRADUATED_SHADOW") {
            None => false,
            Some(value) if value.is_empty() || value == "false" => false,
            Some(value) if value == "true" => true,
            Some(_) => {
                config_errors.push(
                    "PERMAGENT_LAYA_ALLOW_UNGRADUATED_SHADOW must be true or false".to_string(),
                );
                false
            }
        };
        Self {
            mode,
            client: LayaClientConfig {
                base_url,
                checkpoint_alias,
                timeout: Duration::from_millis(timeout_ms),
                max_len,
                head_max_len,
                shadow_min_answer_confidence: confidence,
            },
            allow_ungraduated_shadow,
            strict_local_trial: false,
            config_error: (!config_errors.is_empty()).then(|| config_errors.join("; ")),
        }
    }
}

fn parse_mode(value: Option<&str>) -> RoutingMode {
    match value {
        None | Some("") | Some("off") => RoutingMode::Off,
        Some("shadow") => RoutingMode::Shadow,
        Some("applied") => RoutingMode::Applied,
        Some(other) => RoutingMode::Unsupported(other.to_string()),
    }
}

fn env_value(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|value| value.trim().to_string())
}

fn env_string(key: &str, default: &str, errors: &mut Vec<String>) -> String {
    match env_value(key) {
        Some(value) if !value.is_empty() => value,
        Some(_) => {
            errors.push(format!("{key} must not be empty"));
            default.to_string()
        }
        None => default.to_string(),
    }
}

fn env_number<T: std::str::FromStr>(key: &str, default: T, errors: &mut Vec<String>) -> T {
    match env_value(key) {
        Some(value) => match value.parse() {
            Ok(parsed) => parsed,
            Err(_) => {
                errors.push(format!("{key} has an invalid value"));
                default
            }
        },
        None => default,
    }
}

#[derive(Debug, Clone)]
struct CachedDecision {
    receiver: watch::Receiver<Option<Result<LayaDecision, String>>>,
    created_at: Instant,
}

#[derive(Debug, Default)]
struct DecisionCache {
    entries: HashMap<String, CachedDecision>,
    order: VecDeque<String>,
}

static DECISIONS: LazyLock<AsyncMutex<DecisionCache>> =
    LazyLock::new(|| AsyncMutex::new(DecisionCache::default()));
static RECEIPT_LOCK: StdMutex<()> = StdMutex::new(());

/// Evaluate and record one node's Laya proposal. The caller continues with `input.applied_route`
/// regardless of this function's result; even receipt I/O errors are non-fatal to dispatch.
/// `path_override` exists for isolated tests; production passes `None`.
pub async fn shadow_node_dispatch(
    input: NodeDispatchInput<'_>,
    path_override: Option<&Path>,
) -> Option<LayaRoutingReceipt> {
    let settings = RoutingSettings::from_env();
    match &settings.mode {
        RoutingMode::Off | RoutingMode::Applied => return None,
        RoutingMode::Shadow | RoutingMode::Unsupported(_) => {}
    }
    let snapshot = if settings.mode == RoutingMode::Shadow && settings.config_error.is_none() {
        Some(super::inventory::decision_snapshot().await)
    } else {
        None
    };
    shadow_node_dispatch_with_settings(input, settings, snapshot, path_override).await
}

/// Evaluate a node against the exact inventory snapshot used by its applied
/// route decision. The caller owns that immutable snapshot; this wrapper only
/// reads Laya mode/configuration and never refreshes or substitutes inventory.
pub(crate) async fn shadow_node_dispatch_with_snapshot(
    input: NodeDispatchInput<'_>,
    decision_snapshot: Arc<super::inventory::InventorySnapshot>,
) -> Option<LayaRoutingReceipt> {
    let settings = RoutingSettings::from_env();
    match &settings.mode {
        RoutingMode::Off | RoutingMode::Applied => return None,
        RoutingMode::Shadow | RoutingMode::Unsupported(_) => {}
    }
    let snapshot = (settings.mode == RoutingMode::Shadow && settings.config_error.is_none())
        .then_some(decision_snapshot);
    shadow_node_dispatch_with_settings(input, settings, snapshot, None).await
}

/// Evaluate one production Applied-mode decision against the exact inventory
/// generation used to resolve this dispatch. The caller still owns the final
/// context-fit and explicit-pin checks before applying the returned route.
pub(crate) async fn applied_node_dispatch_with_snapshot(
    input: NodeDispatchInput<'_>,
    decision_snapshot: Arc<super::inventory::InventorySnapshot>,
    expected_generation: u64,
) -> Option<(LayaRoutingReceipt, Option<super::role_map::RoleModel>)> {
    let settings = RoutingSettings::from_env();
    if settings.mode != RoutingMode::Applied {
        return None;
    }
    if settings.config_error.is_some() {
        let receipt = applied_config_error_receipt(&input, &decision_snapshot, &settings)?;
        return Some((receipt, None));
    }
    if super::inventory::decision_generation() != expected_generation {
        return Some((
            {
                let mut receipt = receipt_with_hashes(
                    &input,
                    "rejected",
                    "inventory generation changed before Laya decision; deterministic route retained".into(),
                    semantic_input_hash(&input),
                    Some(decision_snapshot.snapshot_id().to_string()),
                    Some(decision_snapshot.price_snapshot_id().to_string()),
                    None,
                    None,
                    Some(true),
                    None,
                    None,
                    Vec::new(),
                    Vec::new(),
                );
                receipt.mode = "applied".into();
                persist_receipt(receipt, None)?
            },
            None,
        ));
    }

    let mut applied_settings = settings.clone();
    applied_settings.allow_ungraduated_shadow = false;
    applied_settings.strict_local_trial = false;
    let receipt = shadow_node_dispatch_with_settings(
        input,
        applied_settings,
        Some(Arc::clone(&decision_snapshot)),
        None,
    )
    .await?;
    let mut receipt = receipt;
    receipt.counterfactual_route = Some(receipt.applied_route.clone());
    if super::inventory::decision_generation() != expected_generation
        || receipt.inventory_snapshot_id.as_deref() != Some(decision_snapshot.snapshot_id())
    {
        receipt.status = "rejected".into();
        receipt.fallback_provenance =
            "inventory generation changed during Laya decision; deterministic route retained"
                .into();
        receipt = persist_receipt(receipt, None)?;
        return Some((receipt, None));
    }
    if receipt.status != "proposed"
        || !receipt.graduation_required.unwrap_or(false)
        || receipt.inventory_snapshot_id.as_deref() != Some(decision_snapshot.snapshot_id())
    {
        return Some((receipt, None));
    }
    let Some(proposal) = receipt.proposal.as_ref() else {
        return Some((receipt, None));
    };
    let Some(candidate) = decision_snapshot.candidate(&proposal.candidate_id) else {
        receipt.status = "rejected".into();
        receipt.fallback_provenance =
            "Laya candidate is absent from the current inventory; deterministic route retained"
                .into();
        receipt = persist_receipt(receipt, None)?;
        return Some((receipt, None));
    };
    let role = receipt.applied_route.role.as_deref();
    let graduated = role.is_some_and(|role| {
        candidate
            .role_evidence
            .as_ref()
            .is_some_and(|e| e.evidence_roles.iter().any(|r| r == role))
    });
    let valid = candidate.adapter_registered
        && candidate.configured
        && candidate.availability == super::inventory::Availability::Available
        && graduated
        && (!receipt.tool_support_required
            || candidate.has_fresh_tool_support_at(chrono::Utc::now()))
        && proposal.provider == candidate.provider_id
        && proposal.model == candidate.requested_model;
    if !valid {
        receipt.status = "rejected".into();
        receipt.fallback_provenance =
            "Laya candidate identity or evidence is no longer eligible; deterministic route retained".into();
        receipt = persist_receipt(receipt, None)?;
        return Some((receipt, None));
    }
    let selected = super::role_map::RoleModel {
        provider: candidate.provider_id.clone(),
        model: candidate.requested_model.clone(),
    };
    Some((receipt, Some(selected)))
}

pub(crate) fn applied_mode_enabled() -> bool {
    let settings = RoutingSettings::from_env();
    applied_mode_enabled_for_settings(&settings)
}

fn applied_mode_enabled_for_settings(settings: &RoutingSettings) -> bool {
    settings.mode == RoutingMode::Applied
}

fn applied_config_error_receipt(
    input: &NodeDispatchInput<'_>,
    snapshot: &super::inventory::InventorySnapshot,
    settings: &RoutingSettings,
) -> Option<LayaRoutingReceipt> {
    let error = settings.config_error.as_deref()?;
    let mut receipt = receipt_base(
        input,
        "rejected",
        format!("invalid Laya configuration: {error}; deterministic route retained"),
    );
    receipt.mode = "applied".into();
    receipt.counterfactual_route = Some(input.applied_route.clone());
    receipt.inventory_snapshot_id = Some(snapshot.snapshot_id().to_string());
    receipt.price_snapshot_id = Some(snapshot.price_snapshot_id().to_string());
    receipt.graduation_required = Some(true);
    receipt.client_config_hash = Some(digest_json(&(
        settings.client_digest_view(),
        settings.config_error.as_deref(),
    )));
    persist_receipt(receipt, None)
}

pub(crate) fn record_applied_skip(
    input: NodeDispatchInput<'_>,
    snapshot: &super::inventory::InventorySnapshot,
    reason: &str,
) -> Option<LayaRoutingReceipt> {
    let settings = RoutingSettings::from_env();
    if settings.mode != RoutingMode::Applied {
        return None;
    }
    let mut receipt = receipt_base(
        &input,
        "skipped",
        format!("{reason}; deterministic route retained"),
    );
    receipt.mode = "applied".into();
    receipt.inventory_snapshot_id = Some(snapshot.snapshot_id().to_string());
    receipt.price_snapshot_id = Some(snapshot.price_snapshot_id().to_string());
    receipt.graduation_required = Some(true);
    persist_receipt(receipt, None)
}

pub(crate) fn finalize_applied_route(
    mut receipt: LayaRoutingReceipt,
    selected: Option<&super::role_map::RoleModel>,
    refusal_reason: Option<&str>,
) -> Option<LayaRoutingReceipt> {
    receipt.mode = "applied".into();
    if let Some(selected) = selected {
        receipt.status = "applied".into();
        receipt.applied_route = AppliedRoute {
            role: receipt.applied_route.role.clone(),
            provider: Some(selected.provider.clone()),
            model: Some(selected.model.clone()),
            source: Some("laya_applied".into()),
        };
        receipt.fallback_provenance =
            "Laya route applied after pin, generation, eligibility, and context-fit checks".into();
    } else {
        receipt.status = "rejected".into();
        if let Some(deterministic_route) = receipt.counterfactual_route.clone() {
            receipt.applied_route = deterministic_route;
        }
        receipt.fallback_provenance = format!(
            "{}; deterministic route retained",
            refusal_reason.unwrap_or("Laya route failed caller-side preflight")
        );
    }
    persist_receipt(receipt, None)
}

/// Record that a route passed preflight but became stale before a worker
/// request could start. Keep the selected route and deterministic
/// counterfactual distinct, and state explicitly that neither was sent.
pub(crate) fn refuse_applied_route_before_send(
    mut receipt: LayaRoutingReceipt,
    reason: &str,
) -> Option<LayaRoutingReceipt> {
    receipt.mode = "applied".into();
    receipt.status = "refused_before_send".into();
    receipt.fallback_provenance = format!(
        "{reason}; selected route was not sent and deterministic fallback was not dispatched"
    );
    persist_receipt(receipt, None)
}

#[cfg(test)]
pub(crate) fn applied_route_guard_test_receipt() -> LayaRoutingReceipt {
    let input = NodeDispatchInput {
        node_id: "generation-gate-test",
        role: Some(WorkflowRole::Edit),
        title: "fixture",
        description: "fixture",
        applied_route: AppliedRoute {
            role: Some("edit".into()),
            provider: Some("scripted-dag-local".into()),
            model: Some("scripted-dag-model".into()),
            source: Some("session_fallback".into()),
        },
        min_context_tokens: None,
        require_tools: true,
    };
    let mut receipt = receipt_base(&input, "applied", "preflight passed".into());
    receipt.mode = "applied".into();
    receipt.counterfactual_route = Some(input.applied_route);
    receipt.applied_route = AppliedRoute {
        role: Some("edit".into()),
        provider: Some("ollama".into()),
        model: Some("qwen3".into()),
        source: Some("laya_applied".into()),
    };
    receipt
}

/// Evaluate a fixed development-trial proposal against the dispatch snapshot. This is not
/// enabled by `PERMAGENT_LAYA_MODE`; only a caller holding the separate task-scoped trial permit
/// may apply the returned mapping. The shortlist requires exact-role graduation, fresh tool
/// evidence, confirmed availability, and self-hosted local execution.
pub(crate) async fn local_trial_node_dispatch_with_snapshot(
    input: NodeDispatchInput<'_>,
    snapshot: Arc<super::inventory::InventorySnapshot>,
) -> Option<(LayaRoutingReceipt, Option<super::role_map::RoleModel>)> {
    let mut settings = RoutingSettings::from_env();
    settings.mode = RoutingMode::Shadow;
    settings.allow_ungraduated_shadow = false;
    settings.strict_local_trial = true;
    let receipt =
        shadow_node_dispatch_with_settings(input, settings, Some(Arc::clone(&snapshot)), None)
            .await?;
    let mut receipt = receipt;
    receipt.counterfactual_route = Some(receipt.applied_route.clone());
    let Some(proposal) = receipt.proposal.as_ref() else {
        return Some((receipt, None));
    };
    if receipt.status != "proposed"
        || !receipt.graduation_required.unwrap_or(false)
        || receipt.inventory_snapshot_id.as_deref() != Some(snapshot.snapshot_id())
    {
        return Some((receipt, None));
    }
    let candidate = snapshot.candidate(&proposal.candidate_id)?;
    let role = receipt.applied_route.role.as_deref()?;
    let graduated = candidate
        .role_evidence
        .as_ref()
        .is_some_and(|e| e.evidence_roles.iter().any(|r| r == role));
    let local = candidate.locality == crate::providers::base::AdapterLocality::Local
        && candidate.billing == crate::providers::base::BillingClass::SelfHosted
        && candidate.endpoint_ref.as_deref().is_some_and(|endpoint| {
            let Ok(url) = url::Url::parse(endpoint) else {
                return false;
            };
            url.scheme() == "http"
                && match url.host() {
                    Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
                    Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
                    Some(url::Host::Domain(name)) => name.eq_ignore_ascii_case("localhost"),
                    None => false,
                }
        });
    let tools = candidate.has_fresh_tool_support_at(chrono::Utc::now());
    let valid = candidate.adapter_registered
        && candidate.configured
        && candidate.availability == super::inventory::Availability::Available
        && local
        && graduated
        && tools
        && proposal.provider == candidate.provider_id
        && proposal.model == candidate.requested_model;
    if !valid {
        let mut rejected = receipt;
        rejected.status = "rejected".into();
        rejected.fallback_provenance =
            "development trial rejected candidate identity or evidence; no route applied".into();
        return Some((rejected, None));
    }
    Some((
        receipt,
        Some(super::role_map::RoleModel {
            provider: candidate.provider_id.clone(),
            model: candidate.requested_model.clone(),
        }),
    ))
}

async fn shadow_node_dispatch_with_settings(
    input: NodeDispatchInput<'_>,
    settings: RoutingSettings,
    snapshot: Option<Arc<super::inventory::InventorySnapshot>>,
    path_override: Option<&Path>,
) -> Option<LayaRoutingReceipt> {
    let require_graduation = settings.strict_local_trial
        || settings.mode == RoutingMode::Applied
        || !settings.allow_ungraduated_shadow;
    match &settings.mode {
        RoutingMode::Off => return None,
        RoutingMode::Unsupported(mode) => {
            return persist_receipt(
                receipt_base(&input, "rejected", format!("unsupported mode `{mode}`")),
                path_override,
            );
        }
        RoutingMode::Shadow | RoutingMode::Applied => {}
    }

    if let Some(error) = settings.config_error.as_deref() {
        let mut receipt = receipt_base(
            &input,
            "rejected",
            format!("invalid Laya configuration: {error}"),
        );
        receipt.client_config_hash = Some(digest_json(&(
            settings.client_digest_view(),
            settings.config_error.as_deref(),
        )));
        return persist_for_settings(receipt, &settings, path_override);
    }
    let client = match LayaClient::new(settings.client.clone()) {
        Ok(client) => client,
        Err(error) => {
            let mut receipt = receipt_base(
                &input,
                "rejected",
                format!("{}; deterministic route retained", laya_error_class(&error)),
            );
            receipt.client_config_hash = Some(digest_json(&settings.client_digest_view()));
            return persist_for_settings(receipt, &settings, path_override);
        }
    };

    // Hash every semantic input field before constructing the bounded request. The request is
    // rejected if too large; silently truncating would make distinct tasks share a fingerprint.
    let input_hash = semantic_input_hash(&input);
    let client_config_hash = digest_json(&settings.client_digest_view());
    let Some(role) = input.role else {
        return persist_for_settings(
            receipt_with_hashes(
                &input,
                "abstained",
                "workflow role is unresolved; deterministic session route retained".into(),
                input_hash,
                None,
                None,
                Some(super::laya_policy::LAYA_POLICY_VERSION.to_string()),
                None,
                Some(require_graduation),
                None,
                Some(client_config_hash),
                Vec::new(),
                Vec::new(),
            ),
            &settings,
            path_override,
        );
    };
    let Some(snapshot) = snapshot else {
        return persist_for_settings(
            receipt_with_hashes(
                &input,
                "abstained",
                "no current model inventory snapshot; deterministic route retained".into(),
                input_hash,
                None,
                None,
                Some(super::laya_policy::LAYA_POLICY_VERSION.to_string()),
                Some(digest_json(&(
                    super::laya_policy::LAYA_POLICY_VERSION,
                    role,
                    LocalPreference::LocalPreferred,
                    input.min_context_tokens,
                    input.require_tools,
                    require_graduation,
                ))),
                Some(require_graduation),
                None,
                Some(client_config_hash),
                Vec::new(),
                Vec::new(),
            ),
            &settings,
            path_override,
        );
    };

    let constraints = EligibilityConstraints {
        automatic: true,
        role: Some(role),
        min_context: input.min_context_tokens,
        // Local preference is applied after hard eligibility; it never expands
        // the supplied paid authorization or relaxes task-quality constraints.
        locality: if settings.strict_local_trial {
            LocalityRequirement::LocalOnly
        } else {
            LocalityRequirement::Any
        },
        paid: if settings.mode == RoutingMode::Applied {
            super::inventory::load_paid_authorization()
        } else {
            PaidAuthorization::PinnedRolesOnly
        },
        max_blended_usd_per_mtok: None,
        require_confirmed_availability: true,
        allow_estimated_price: false,
    };
    let view = build_laya_decision_view(
        &snapshot,
        &constraints,
        role,
        QualityRequirement {
            // Relaxing exact-role graduation requires a second explicit opt-in and remains
            // visibly marked on the shortlist. It is never a dispatch eligibility claim.
            require_graduation,
            min_context_tokens: input.min_context_tokens,
            require_tools: input.require_tools,
        },
        if settings.strict_local_trial {
            LocalPreference::LocalOnly
        } else {
            LocalPreference::LocalPreferred
        },
        &BTreeMap::new(),
        MAX_LAYA_SHORTLIST,
        chrono::Utc::now(),
    );
    let shortlist = view.shortlist.clone();
    let (labels, criteria) = labels_and_criteria(&shortlist);
    let snapshot_id = snapshot.snapshot_id().to_string();
    let price_snapshot_id = snapshot.price_snapshot_id().to_string();
    let roster_digest = decision_roster_digest(snapshot.snapshot_id(), &view);
    let policy_hash = decision_policy_hash(&shortlist, &view, &roster_digest);

    let compact_state = match compact_node_state(&input, settings.mode == RoutingMode::Applied) {
        Ok(state) => state,
        Err(()) => {
            let receipt = receipt_with_hashes(
                &input,
                "abstained",
                "node task state exceeds the local 4000-character bound; deterministic route retained".into(),
                input_hash,
                Some(snapshot_id),
                Some(price_snapshot_id),
                Some(shortlist.policy_version.clone()),
                Some(policy_hash),
                Some(shortlist.graduation_required),
                None,
                Some(client_config_hash),
                labels,
                shortlist.exclusions.clone(),
            );
            return persist_for_settings(
                attach_roster(receipt, &view, roster_digest, false),
                &settings,
                path_override,
            );
        }
    };

    if !view.roster_complete {
        let receipt = receipt_with_hashes(
            &input,
            "abstained",
            format!(
                "configured model roster exceeds the {}-entry bound; deterministic route retained",
                MAX_LAYA_ROSTER_ENTRIES
            ),
            input_hash,
            Some(snapshot_id),
            Some(price_snapshot_id),
            Some(shortlist.policy_version.clone()),
            Some(policy_hash),
            Some(shortlist.graduation_required),
            None,
            Some(client_config_hash),
            labels,
            shortlist.exclusions.clone(),
        );
        return persist_for_settings(
            attach_roster(receipt, &view, roster_digest, false),
            &settings,
            path_override,
        );
    }

    let request_state = match append_roster_context(&compact_state, &view) {
        Some(state) => state,
        None => {
            let receipt = receipt_with_hashes(
                &input,
                "abstained",
                "complete configured roster plus task state exceeds the local 4000-character bound; deterministic route retained".into(),
                input_hash,
                Some(snapshot_id),
                Some(price_snapshot_id),
                Some(shortlist.policy_version.clone()),
                Some(policy_hash),
                Some(shortlist.graduation_required),
                None,
                Some(client_config_hash),
                labels,
                shortlist.exclusions.clone(),
            );
            return persist_for_settings(
                attach_roster(receipt, &view, roster_digest, false),
                &settings,
                path_override,
            );
        }
    };

    if let Some(reason) = shortlist.abstention.as_deref() {
        let receipt = receipt_with_hashes(
            &input,
            "abstained",
            format!("{reason}; deterministic route retained"),
            input_hash,
            Some(snapshot_id),
            Some(price_snapshot_id),
            Some(shortlist.policy_version.clone()),
            Some(policy_hash),
            Some(shortlist.graduation_required),
            None,
            Some(client_config_hash),
            labels,
            shortlist.exclusions.clone(),
        );
        return persist_for_settings(
            attach_roster(receipt, &view, roster_digest, view.roster_complete),
            &settings,
            path_override,
        );
    }
    // The choice endpoint requires at least two options. A single candidate is not an Laya
    // decision and is recorded as a deterministic shortlist abstention.
    if criteria.len() < 2 {
        let receipt = receipt_with_hashes(
            &input,
            "abstained",
            "fewer than two eligible candidates; deterministic route retained".into(),
            input_hash,
            Some(snapshot_id),
            Some(price_snapshot_id),
            Some(shortlist.policy_version.clone()),
            Some(policy_hash),
            Some(shortlist.graduation_required),
            None,
            Some(client_config_hash),
            labels,
            shortlist.exclusions.clone(),
        );
        return persist_for_settings(
            attach_roster(receipt, &view, roster_digest, view.roster_complete),
            &settings,
            path_override,
        );
    }

    let question_hash = match client.request_fingerprint(&request_state, &criteria) {
        Ok(fingerprint) => fingerprint,
        Err(error) => {
            let receipt = receipt_with_hashes(
                &input,
                "abstained",
                format!("{}; deterministic route retained", laya_error_class(&error)),
                input_hash,
                Some(snapshot.snapshot_id().to_string()),
                Some(snapshot.price_snapshot_id().to_string()),
                Some(shortlist.policy_version.clone()),
                Some(policy_hash),
                Some(shortlist.graduation_required),
                None,
                Some(client_config_hash),
                labels,
                shortlist.exclusions.clone(),
            );
            return persist_for_settings(
                attach_roster(receipt, &view, roster_digest, view.roster_complete),
                &settings,
                path_override,
            );
        }
    };
    let cache_key = digest_json(&(
        input.node_id,
        &input_hash,
        &snapshot_id,
        &shortlist.policy_version,
        &policy_hash,
        routing_mode_name(&settings.mode),
        settings.strict_local_trial,
        &question_hash,
        &client_config_hash,
    ));
    let (decision, decision_cache_reused) =
        cached_decision(cache_key, client, request_state, criteria).await;
    let (status, provenance, proposal) = match decision {
        Ok(decision) => match proposal_from_decision(&shortlist, &labels, &decision) {
            Some(proposal) => (
                "proposed",
                "Laya proposal only; deterministic route retained".to_string(),
                Some(proposal),
            ),
            None => (
                "error",
                "Laya choice did not map to the bounded shortlist; deterministic route retained"
                    .to_string(),
                None,
            ),
        },
        Err(error) => (
            "error",
            format!("{error}; deterministic route retained"),
            None,
        ),
    };
    let exclusions_omitted = shortlist
        .exclusions
        .len()
        .saturating_sub(MAX_RECORDED_EXCLUSIONS);
    persist_for_settings(
        LayaRoutingReceipt {
            schema_version: 2,
            recorded_at: chrono::Utc::now().to_rfc3339(),
            node_id: input.node_id.to_string(),
            mode: if settings.strict_local_trial {
                "local_development_trial".to_string()
            } else {
                routing_mode_name(&settings.mode).to_string()
            },
            status: status.to_string(),
            applied_route: input.applied_route,
            counterfactual_route: None,
            proposal,
            laya_provenance_status: if status == "proposed" {
                "reported_checkpoint_alias_unverified_artifact".to_string()
            } else {
                "unknown".to_string()
            },
            fallback_provenance: provenance,
            inventory_snapshot_id: Some(snapshot_id),
            price_snapshot_id: Some(price_snapshot_id),
            policy_version: Some(shortlist.policy_version),
            policy_hash: Some(policy_hash),
            graduation_required: Some(shortlist.graduation_required),
            required_context_tokens: input.min_context_tokens,
            context_gate_status: context_gate_status(input.min_context_tokens).into(),
            tool_support_required: input.require_tools,
            input_hash,
            question_hash: Some(question_hash),
            client_config_hash: Some(client_config_hash),
            decision_cache_reused,
            labels,
            omitted_candidate_ids: shortlist.omitted_candidate_ids,
            exclusions: shortlist
                .exclusions
                .into_iter()
                .take(MAX_RECORDED_EXCLUSIONS)
                .collect(),
            exclusions_omitted,
            configured_roster: view.roster,
            roster_complete: view.roster_complete,
            roster_omitted_count: view.roster_omitted_count,
            roster_digest: Some(roster_digest),
        },
        &settings,
        path_override,
    )
}

impl RoutingSettings {
    fn client_digest_view(&self) -> (&str, &str, u128, usize, usize, u64) {
        (
            self.client.base_url.as_str(),
            self.client.checkpoint_alias.as_str(),
            self.client.timeout.as_millis(),
            self.client.max_len,
            self.client.head_max_len,
            self.client.shadow_min_answer_confidence.to_bits(),
        )
    }
}

fn labels_and_criteria(
    shortlist: &LayaShortlist,
) -> (Vec<CandidateLabel>, BTreeMap<String, String>) {
    let mut labels = Vec::with_capacity(shortlist.candidates.len());
    let mut criteria = BTreeMap::new();
    for (index, candidate) in shortlist.candidates.iter().enumerate() {
        let label = format!("c{index}");
        criteria.insert(label.clone(), candidate.description.clone());
        labels.push(CandidateLabel {
            label,
            candidate_id: candidate.candidate_id.clone(),
            provider: candidate.provider.clone(),
            model: candidate.model.clone(),
            provider_kind: format!("{:?}", candidate.provider_kind),
            billing: format!("{:?}", candidate.billing),
            locality: format!("{:?}", candidate.locality),
            evidence: match candidate.role_evidence {
                super::laya_policy::RoleEvidence::Graduated => "graduated",
                super::laya_policy::RoleEvidence::KnowledgeBaseOnly => "knowledge_base_only",
                super::laya_policy::RoleEvidence::None => "none",
            }
            .to_string(),
            tool_support_evidence: candidate.tool_support_evidence.clone(),
            cost_basis: match candidate.cost_basis {
                super::laya_policy::CostBasis::ObservedTaskCost => "observed_task_cost",
                super::laya_policy::CostBasis::InputOutputTokenPriceProxy => {
                    "input_output_token_price_proxy"
                }
                super::laya_policy::CostBasis::ZeroMarginalByContract => {
                    "zero_marginal_by_contract"
                }
                super::laya_policy::CostBasis::Unknown => "unknown",
            }
            .to_string(),
            comparison_cost_usd: candidate.comparison_cost_usd,
            description: candidate.description.clone(),
        });
    }
    (labels, criteria)
}

fn proposal_from_decision(
    shortlist: &LayaShortlist,
    labels: &[CandidateLabel],
    decision: &LayaDecision,
) -> Option<LayaProposal> {
    let label = labels.iter().find(|entry| entry.label == decision.choice)?;
    if !shortlist
        .candidates
        .iter()
        .any(|candidate| candidate.candidate_id == label.candidate_id)
    {
        return None;
    }
    Some(LayaProposal {
        label: label.label.clone(),
        candidate_id: label.candidate_id.clone(),
        provider: label.provider.clone(),
        model: label.model.clone(),
        answer_confidence: decision.answer_confidence,
        probabilities: decision.probabilities.clone(),
        inference_model: decision.inference_model.clone(),
        checkpoint: decision.checkpoint.clone(),
        checkpoint_repo: decision.checkpoint_repo.clone(),
        checkpoint_revision: decision.checkpoint_revision.clone(),
        calibration_identity: decision.calibration_identity.clone(),
        routing_reason_hash: digest(&decision.routing_reason),
        input_tokens: decision.usage.input_tokens,
        output_tokens: decision.usage.output_tokens,
        state_tokens: decision.usage.state_tokens,
        abstention_threshold: decision.abstention_threshold,
    })
}

async fn cached_decision(
    key: String,
    client: LayaClient,
    state: String,
    criteria: BTreeMap<String, String>,
) -> (Result<LayaDecision, String>, bool) {
    let (mut receiver, sender, existed_before_lookup) = {
        let mut cache = DECISIONS.lock().await;
        let existing = cache.entries.get(&key).map(|entry| {
            (
                entry.receiver.clone(),
                entry.created_at.elapsed() >= FAILED_DECISION_TTL
                    && cache_entry_failed(&entry.receiver),
            )
        });
        match existing {
            Some((receiver, false)) => (receiver, None, true),
            Some((_receiver, true)) => {
                cache.entries.remove(&key);
                cache.order.retain(|existing| existing != &key);
                match insert_cache_channel(&mut cache, key.clone()) {
                    Some((receiver, sender)) => (receiver, Some(sender), false),
                    None => {
                        return (
                            Err("decision cache is full of in-flight requests".into()),
                            false,
                        );
                    }
                }
            }
            None => match insert_cache_channel(&mut cache, key.clone()) {
                Some((receiver, sender)) => (receiver, Some(sender), false),
                None => {
                    return (
                        Err("decision cache is full of in-flight requests".into()),
                        false,
                    );
                }
            },
        }
    };
    if let Some(sender) = sender {
        start_shared_request(sender, async move {
            client
                .decide(&state, &criteria)
                .await
                .map_err(|error| laya_error_class(&error))
        });
    }
    let decision = wait_shared(&mut receiver).await.and_then(|result| result);
    (decision, existed_before_lookup)
}

fn start_shared_request<T, Fut>(sender: watch::Sender<Option<T>>, request: Fut)
where
    T: Clone + Send + Sync + 'static,
    Fut: std::future::Future<Output = T> + Send + 'static,
{
    tokio::spawn(async move {
        let _ = sender.send(Some(request.await));
    });
}

async fn wait_shared<T: Clone>(receiver: &mut watch::Receiver<Option<T>>) -> Result<T, String> {
    loop {
        let value = receiver.borrow().clone();
        if let Some(value) = value {
            return Ok(value);
        }
        if receiver.changed().await.is_err() {
            return Err("local Laya request task ended without a result".into());
        }
    }
}

/// Return `None` when every bounded slot is still in-flight. In that case, declining a request
/// avoids evicting a live request task and issuing a duplicate local inference request.
#[allow(clippy::type_complexity)]
fn insert_cache_channel(
    cache: &mut DecisionCache,
    key: String,
) -> Option<(
    watch::Receiver<Option<Result<LayaDecision, String>>>,
    watch::Sender<Option<Result<LayaDecision, String>>>,
)> {
    if cache.entries.len() >= MAX_CACHED_DECISIONS {
        let removable = cache.order.iter().position(|candidate_key| {
            cache
                .entries
                .get(candidate_key)
                .is_some_and(|entry| cache_entry_finished(&entry.receiver))
        });
        let index = removable?;
        if let Some(evicted) = cache.order.remove(index) {
            cache.entries.remove(&evicted);
        }
    }
    let (sender, receiver) = watch::channel(None);
    cache.entries.insert(
        key.clone(),
        CachedDecision {
            receiver: receiver.clone(),
            created_at: Instant::now(),
        },
    );
    cache.order.push_back(key);
    Some((receiver, sender))
}

fn cache_entry_finished(receiver: &watch::Receiver<Option<Result<LayaDecision, String>>>) -> bool {
    receiver.borrow().is_some() || receiver.has_changed().is_err()
}

fn cache_entry_failed(receiver: &watch::Receiver<Option<Result<LayaDecision, String>>>) -> bool {
    match receiver.borrow().as_ref() {
        Some(Err(_)) => true,
        Some(Ok(_)) => false,
        None => receiver.has_changed().is_err(),
    }
}

fn laya_error_class(error: &LayaError) -> String {
    match error {
        LayaError::InvalidConfig(_) => "invalid local endpoint or client configuration".into(),
        LayaError::InvalidInput(_) => "invalid bounded decision input".into(),
        LayaError::Transport(_) => "local Laya transport unavailable".into(),
        LayaError::HttpStatus(status) => format!("local Laya HTTP status {status}"),
        LayaError::ResponseTooLarge => "local Laya response exceeded the size bound".into(),
        LayaError::Protocol => "local Laya response failed strict schema validation".into(),
        LayaError::Abstained => "local Laya abstained".into(),
        LayaError::LowConfidence { .. } => {
            "local Laya answer fell below the confidence floor".into()
        }
        LayaError::IneligibleChoice => "local Laya selected an ineligible option".into(),
        LayaError::Truncated => "local Laya reported truncated decision input".into(),
        LayaError::CollapsedOptions => "local Laya collapsed distinct candidate options".into(),
        LayaError::CheckpointMismatch { .. } => {
            "local Laya checkpoint did not match the pin".into()
        }
    }
}

fn compact_node_state(input: &NodeDispatchInput<'_>, applying: bool) -> Result<String, ()> {
    let role = input
        .role
        .map_or("unresolved".to_string(), |role| role.as_str().to_string());
    let min_context = input
        .min_context_tokens
        .map_or_else(|| "unspecified".to_string(), |value| value.to_string());
    let route_provider = input.applied_route.provider.as_deref().unwrap_or("unknown");
    let route_model = input.applied_route.model.as_deref().unwrap_or("unknown");
    let route_source = input.applied_route.source.as_deref().unwrap_or("unknown");
    let raw_components_len = [
        role.chars().count(),
        input.node_id.chars().count(),
        input.title.trim().chars().count(),
        input.description.trim().chars().count(),
        min_context.chars().count(),
        route_provider.chars().count(),
        route_model.chars().count(),
        route_source.chars().count(),
    ]
    .into_iter()
    .fold(0usize, usize::saturating_add);
    if raw_components_len > MAX_STATE_CHARS.saturating_sub(320) {
        return Err(());
    }
    let decision_instruction = if applying {
        "This choice may be applied only after caller-side pin, context, inventory-generation and spend checks pass."
    } else {
        "This is a shadow proposal; keep the applied route unchanged."
    };
    let raw = format!(
        "Role: {}\nNode: {}\nTask title: {}\nTask description: {}\nMinimum context tokens: {}\nTool support required: {}\nCurrently applied route: provider={}, model={}, source={}\nUse only eligible options in the choice criteria. The configured roster that follows is awareness-only and includes excluded models; never select a roster-only entry. Prefer qualified local/self-hosted options before remote fallbacks. Respect shortlist order: role evidence outranks cost; compare numeric prices only within the same stated cost basis. {}",
        role,
        input.node_id,
        input.title.trim(),
        input.description.trim(),
        min_context,
        input.require_tools,
        route_provider,
        route_model,
        route_source,
        decision_instruction,
    );
    if raw.chars().count() > MAX_STATE_CHARS {
        Err(())
    } else {
        Ok(raw)
    }
}

fn semantic_input_hash(input: &NodeDispatchInput<'_>) -> String {
    let mut hasher = Sha256::new();
    for value in [
        input.node_id,
        input.role.map_or("unresolved", |role| role.as_str()),
        input.title,
        input.description,
        input.applied_route.role.as_deref().unwrap_or("unknown"),
        input.applied_route.provider.as_deref().unwrap_or("unknown"),
        input.applied_route.model.as_deref().unwrap_or("unknown"),
        input.applied_route.source.as_deref().unwrap_or("unknown"),
    ] {
        hash_part(&mut hasher, value.as_bytes());
    }
    if let Some(required_context) = input.min_context_tokens {
        hash_part(&mut hasher, b"context:required");
        hash_part(&mut hasher, &(required_context as u64).to_be_bytes());
    } else {
        hash_part(&mut hasher, b"context:unspecified");
    }
    hash_part(&mut hasher, &[u8::from(input.require_tools)]);
    let digest = hasher.finalize();
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn hash_part(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_be_bytes());
    hasher.update(bytes);
}

fn digest(input: &str) -> String {
    hex_digest(input.as_bytes())
}

fn digest_json(value: &impl Serialize) -> String {
    match serde_json::to_vec(value) {
        Ok(bytes) => hex_digest(&bytes),
        Err(_) => hex_digest(b"serialization-error"),
    }
}

fn decision_roster_digest(snapshot_id: &str, view: &LayaDecisionView) -> String {
    let roster_semantics: Vec<_> = view
        .roster
        .iter()
        .map(|entry| {
            (
                (
                    &entry.candidate_id,
                    &entry.provider,
                    &entry.model,
                    entry.endpoint_ref.as_deref(),
                    entry.served_model_observed.as_deref(),
                    &entry.sources,
                    entry.configured,
                    entry.authenticated,
                    entry.provider_kind,
                    entry.billing,
                    entry.locality,
                ),
                (
                    entry.availability,
                    entry.context_limit,
                    entry.price_status,
                    entry.input_usd_per_mtok,
                    entry.output_usd_per_mtok,
                    entry.role_evidence,
                    &entry.graduated_evidence_roles,
                    entry.cost_basis,
                    entry.comparison_cost_usd,
                ),
                (
                    entry.supports_tools,
                    entry.tool_support_fresh,
                    entry.tool_support_evidence.as_ref().map(|evidence| {
                        (
                            evidence.source.as_str(),
                            evidence.endpoint_ref.as_str(),
                            evidence.requested_model.as_str(),
                        )
                    }),
                    entry.eligible,
                    entry.choice_option,
                    entry.choice_label.as_deref(),
                    entry.choice_status,
                ),
                entry
                    .exclusions
                    .iter()
                    .map(|exclusion| (&exclusion.reason, &exclusion.detail))
                    .collect::<Vec<_>>(),
            )
        })
        .collect();
    digest_json(&(
        snapshot_id,
        view.roster_complete,
        view.roster_omitted_count,
        roster_semantics,
    ))
}

fn decision_policy_hash(
    shortlist: &LayaShortlist,
    view: &LayaDecisionView,
    roster_digest: &str,
) -> String {
    let choices: Vec<_> = shortlist
        .candidates
        .iter()
        .map(|candidate| {
            (
                &candidate.candidate_id,
                &candidate.provider,
                &candidate.model,
                candidate.role_evidence,
                candidate.cost_basis,
                candidate.comparison_cost_usd,
                &candidate.description,
            )
        })
        .collect();
    let exclusions: Vec<_> = shortlist
        .exclusions
        .iter()
        .map(|exclusion| {
            (
                &exclusion.candidate_id,
                &exclusion.reason,
                &exclusion.detail,
            )
        })
        .collect();
    digest_json(&(
        shortlist.policy_version.as_str(),
        shortlist.role,
        shortlist.preference,
        shortlist.graduation_required,
        choices,
        shortlist.primary_candidate_id.as_deref(),
        shortlist.fallback_candidate_id.as_deref(),
        shortlist.omitted_candidate_ids.as_slice(),
        exclusions,
        shortlist.abstention.as_deref(),
        roster_digest,
        view.roster_complete,
        view.roster_omitted_count,
    ))
}

fn hex_digest(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn receipt_base(
    input: &NodeDispatchInput<'_>,
    status: &str,
    fallback_provenance: String,
) -> LayaRoutingReceipt {
    LayaRoutingReceipt {
        schema_version: 2,
        recorded_at: chrono::Utc::now().to_rfc3339(),
        node_id: input.node_id.to_string(),
        mode: "rejected".to_string(),
        status: status.to_string(),
        applied_route: input.applied_route.clone(),
        counterfactual_route: None,
        proposal: None,
        laya_provenance_status: "unknown".to_string(),
        fallback_provenance,
        inventory_snapshot_id: None,
        price_snapshot_id: None,
        policy_version: None,
        policy_hash: None,
        graduation_required: None,
        required_context_tokens: input.min_context_tokens,
        context_gate_status: context_gate_status(input.min_context_tokens).into(),
        tool_support_required: input.require_tools,
        input_hash: semantic_input_hash(input),
        question_hash: None,
        client_config_hash: None,
        decision_cache_reused: false,
        labels: Vec::new(),
        omitted_candidate_ids: Vec::new(),
        exclusions: Vec::new(),
        exclusions_omitted: 0,
        configured_roster: Vec::new(),
        roster_complete: false,
        roster_omitted_count: 0,
        roster_digest: None,
    }
}

#[allow(clippy::too_many_arguments)]
fn receipt_with_hashes(
    input: &NodeDispatchInput<'_>,
    status: &str,
    fallback_provenance: String,
    input_hash: String,
    inventory_snapshot_id: Option<String>,
    price_snapshot_id: Option<String>,
    policy_version: Option<String>,
    policy_hash: Option<String>,
    graduation_required: Option<bool>,
    question_hash: Option<String>,
    client_config_hash: Option<String>,
    labels: Vec<CandidateLabel>,
    exclusions: Vec<super::laya_policy::LayaExclusion>,
) -> LayaRoutingReceipt {
    LayaRoutingReceipt {
        schema_version: 2,
        recorded_at: chrono::Utc::now().to_rfc3339(),
        node_id: input.node_id.to_string(),
        mode: "shadow".to_string(),
        status: status.to_string(),
        applied_route: input.applied_route.clone(),
        counterfactual_route: None,
        proposal: None,
        laya_provenance_status: "unknown".to_string(),
        fallback_provenance,
        inventory_snapshot_id,
        price_snapshot_id,
        policy_version,
        policy_hash,
        graduation_required,
        required_context_tokens: input.min_context_tokens,
        context_gate_status: context_gate_status(input.min_context_tokens).into(),
        tool_support_required: input.require_tools,
        input_hash,
        question_hash,
        client_config_hash,
        decision_cache_reused: false,
        labels,
        omitted_candidate_ids: Vec::new(),
        exclusions_omitted: exclusions.len().saturating_sub(MAX_RECORDED_EXCLUSIONS),
        exclusions: exclusions
            .into_iter()
            .take(MAX_RECORDED_EXCLUSIONS)
            .collect(),
        configured_roster: Vec::new(),
        roster_complete: false,
        roster_omitted_count: 0,
        roster_digest: None,
    }
}

fn attach_roster(
    mut receipt: LayaRoutingReceipt,
    view: &LayaDecisionView,
    roster_digest: String,
    context_complete: bool,
) -> LayaRoutingReceipt {
    receipt.configured_roster = view.roster.clone();
    receipt.roster_complete = view.roster_complete && context_complete;
    receipt.roster_omitted_count = view.roster_omitted_count;
    receipt.roster_digest = Some(roster_digest);
    receipt
}

/// Append every bounded configured roster fact to the exact Laya state. If
/// the complete awareness context does not fit the routing character budget,
/// the caller abstains rather than silently shortening it.
fn append_roster_context(state: &str, view: &LayaDecisionView) -> Option<String> {
    if !view.roster_complete {
        return None;
    }
    let mut combined = state.to_string();
    combined.push_str(
        "\nConfigured roster (awareness only). Legend: label;route[endpoint tag if same provider/model repeats];sources U=user/P=pin/A=advertised/L=installed/M=metadata;pins=labels(informational,not authorization);configured;locality L/R/? and billing SH/M/S/?;availability +/-/?;context tokens;price status P/E/? input/output USD per MTok;cost basis/value;role evidence graduated/kb-only/none;tool status +fresh/+stale/-/?;eligibility cN/cap/no;exclusion codes. Only cN labels are selectable; cap means eligible outside the shortlist.",
    );

    let mut duplicate_routes = std::collections::BTreeMap::<String, usize>::new();
    for entry in &view.roster {
        let route = serde_json::to_string(&(&entry.provider, &entry.model)).ok()?;
        *duplicate_routes.entry(route).or_default() += 1;
    }

    for entry in &view.roster {
        let mut route = serde_json::to_string(&(&entry.provider, &entry.model)).ok()?;
        if duplicate_routes.get(&route).copied().unwrap_or_default() > 1 {
            let endpoint_tag = entry.endpoint_ref.as_deref().map_or_else(
                || "none".to_string(),
                |endpoint| {
                    hex_digest(endpoint.as_bytes())
                        .get(..8)
                        .unwrap_or("")
                        .to_string()
                },
            );
            route.push('@');
            route.push_str(&endpoint_tag);
        }
        let sources = entry
            .sources
            .iter()
            .map(|source| match source {
                super::inventory::CandidateSource::UserEntry => "U",
                super::inventory::CandidateSource::RolePin => "P",
                super::inventory::CandidateSource::ProviderAdvertised => "A",
                super::inventory::CandidateSource::LocallyInstalled => "L",
                super::inventory::CandidateSource::CachedMetadata => "M",
            })
            .collect::<Vec<_>>()
            .join("");
        let locality = match entry.locality {
            crate::providers::base::AdapterLocality::Local => "L",
            crate::providers::base::AdapterLocality::Remote => "R",
            crate::providers::base::AdapterLocality::Unknown => "?",
        };
        let billing = match entry.billing {
            crate::providers::base::BillingClass::SelfHosted => "SH",
            crate::providers::base::BillingClass::MeteredApi => "M",
            crate::providers::base::BillingClass::Subscription => "S",
            crate::providers::base::BillingClass::Unknown => "?",
        };
        let availability = match entry.availability {
            super::inventory::Availability::Available => "+",
            super::inventory::Availability::Unavailable => "-",
            super::inventory::Availability::Unknown => "?",
        };
        let price_status = match entry.price_status {
            super::inventory::PriceStatus::Priced => "P",
            super::inventory::PriceStatus::Estimated => "E",
            super::inventory::PriceStatus::Unpriced => "?",
        };
        let price = match (entry.input_usd_per_mtok, entry.output_usd_per_mtok) {
            (Some(input), Some(output)) => format!("{price_status}{input}/{output}"),
            _ => price_status.to_string(),
        };
        let cost_basis = match entry.cost_basis {
            super::laya_policy::CostBasis::ObservedTaskCost => "obs",
            super::laya_policy::CostBasis::InputOutputTokenPriceProxy => "proxy",
            super::laya_policy::CostBasis::ZeroMarginalByContract => "contract-zero",
            super::laya_policy::CostBasis::Unknown => "unknown",
        };
        let cost = entry
            .comparison_cost_usd
            .map_or_else(|| "?".to_string(), |value| value.to_string());
        let role = match entry.role_evidence {
            super::laya_policy::RoleEvidence::Graduated => "graduated",
            super::laya_policy::RoleEvidence::KnowledgeBaseOnly => "kb-only",
            super::laya_policy::RoleEvidence::None => "none",
        };
        let tools = match (entry.supports_tools, entry.tool_support_fresh) {
            (Some(true), true) => "+fresh",
            (Some(true), false) => "+stale",
            (Some(false), _) => "-",
            (None, _) => "?",
        };
        let eligibility = match entry.choice_status {
            super::laya_policy::RosterChoiceStatus::SelectableChoice => {
                entry.choice_label.as_deref().unwrap_or("choice")
            }
            super::laya_policy::RosterChoiceStatus::EligibleOutsideShortlistLimit => "cap",
            super::laya_policy::RosterChoiceStatus::Ineligible => "no",
        };
        let exclusions = entry
            .exclusions
            .iter()
            .map(|exclusion| exclusion.reason.as_str())
            .collect::<Vec<_>>()
            .join(",");
        let row = format!(
            "\n{};{};{};pins={};{};{}/{};{};{};{};{}:{};{};{};{};{}",
            entry.choice_label.as_deref().unwrap_or("-"),
            route,
            sources,
            entry.pin_labels.join("|"),
            if entry.configured { "Y" } else { "N" },
            locality,
            billing,
            availability,
            entry
                .context_limit
                .map_or_else(|| "?".to_string(), |value| value.to_string()),
            price,
            cost_basis,
            cost,
            role,
            tools,
            eligibility,
            exclusions,
        );
        combined.push_str(&row);
        if combined.chars().count() > MAX_STATE_CHARS {
            return None;
        }
    }
    (combined.chars().count() <= MAX_STATE_CHARS).then_some(combined)
}

fn context_gate_status(required_context_tokens: Option<usize>) -> &'static str {
    if required_context_tokens.is_some() {
        "required_capacity_filtered"
    } else {
        "unspecified_capacity_unverified"
    }
}

fn routing_mode_name(mode: &RoutingMode) -> &'static str {
    match mode {
        RoutingMode::Off => "off",
        RoutingMode::Shadow => "shadow",
        RoutingMode::Applied => "applied",
        RoutingMode::Unsupported(_) => "unsupported",
    }
}

fn persist_for_settings(
    mut receipt: LayaRoutingReceipt,
    settings: &RoutingSettings,
    path_override: Option<&Path>,
) -> Option<LayaRoutingReceipt> {
    if !settings.strict_local_trial {
        receipt.mode = routing_mode_name(&settings.mode).to_string();
    }
    persist_receipt(receipt, path_override)
}

fn persist_receipt(
    mut receipt: LayaRoutingReceipt,
    path_override: Option<&Path>,
) -> Option<LayaRoutingReceipt> {
    if receipt.status == "rejected" && receipt.mode != "applied" {
        receipt.mode = "rejected".to_string();
    }
    let path = path_override
        .map(Path::to_path_buf)
        .unwrap_or_else(|| crate::config::paths::Paths::in_state_dir(LAYA_ROUTING_LOG_FILE));
    if let Err(error) = append_receipt_at(&path, &receipt) {
        tracing::warn!(target: "permagentd::brain", %error, "could not persist Laya routing receipt");
    }
    Some(receipt)
}

/// Append one durable JSONL receipt. Exposed for deterministic persistence tests.
pub fn append_receipt_at(path: &Path, receipt: &LayaRoutingReceipt) -> std::io::Result<()> {
    let _guard = RECEIPT_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    let mut line = serde_json::to_vec(receipt).map_err(std::io::Error::other)?;
    line.push(b'\n');
    file.write_all(&line)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn input<'a>(title: &'a str, description: &'a str) -> NodeDispatchInput<'a> {
        NodeDispatchInput {
            node_id: "node-1",
            role: Some(WorkflowRole::Edit),
            title,
            description,
            applied_route: AppliedRoute {
                role: Some("edit".into()),
                provider: Some("ollama".into()),
                model: Some("qwen2.5-coder:7b".into()),
                source: Some("derived".into()),
            },
            min_context_tokens: None,
            require_tools: true,
        }
    }

    #[test]
    fn mode_is_off_by_default_and_rejects_unsupported_values() {
        assert_eq!(parse_mode(None), RoutingMode::Off);
        assert_eq!(parse_mode(Some("")), RoutingMode::Off);
        assert_eq!(parse_mode(Some("shadow")), RoutingMode::Shadow);
        assert_eq!(parse_mode(Some("applied")), RoutingMode::Applied);
        assert_eq!(
            parse_mode(Some("active")),
            RoutingMode::Unsupported("active".into())
        );
    }

    #[tokio::test]
    #[serial_test::serial(routing_env)]
    async fn applied_configuration_error_records_rejection_without_constructing_client() {
        let node = input("Repair parser", "Preserve the existing syntax behavior.");
        let dir = tempfile::tempdir().unwrap();
        let _env = env_lock::lock_env([
            ("PERMAGENT_PATH_ROOT", Some(dir.path().to_str().unwrap())),
            ("PERMAGENT_LAYA_MODE", Some("applied")),
            ("PERMAGENT_LAYA_URL", Some("")),
            ("PERMAGENT_LAYA_CHECKPOINT", Some("english")),
            ("PERMAGENT_LAYA_TIMEOUT_MS", Some("1500")),
            ("PERMAGENT_LAYA_MAX_LEN", Some("512")),
            ("PERMAGENT_LAYA_HEAD_MAX_LEN", Some("192")),
            ("PERMAGENT_LAYA_SHADOW_MIN_ANSWER_CONFIDENCE", Some("0.9")),
            ("PERMAGENT_LAYA_ALLOW_UNGRADUATED_SHADOW", Some("false")),
        ]);
        let snapshot = Arc::new(super::super::inventory::build_snapshot(
            Default::default(),
            &|_, _| None,
        ));

        assert!(applied_mode_enabled());
        let (receipt, selected) = applied_node_dispatch_with_snapshot(
            node.clone(),
            Arc::clone(&snapshot),
            super::super::inventory::decision_generation(),
        )
        .await
        .expect("invalid opt-in config should return a rejection receipt");
        let receipt_path = crate::config::paths::Paths::in_state_dir(LAYA_ROUTING_LOG_FILE);
        assert_eq!(receipt.mode, "applied");
        assert_eq!(receipt.status, "rejected");
        assert_eq!(receipt.applied_route, node.applied_route);
        assert_eq!(
            receipt.inventory_snapshot_id.as_deref(),
            Some(snapshot.snapshot_id())
        );
        assert!(receipt.counterfactual_route.is_some());
        assert!(selected.is_none());
        assert!(receipt
            .fallback_provenance
            .contains("PERMAGENT_LAYA_URL must not be empty"));
        let persisted: Value = serde_json::from_str(
            std::fs::read_to_string(receipt_path)
                .unwrap()
                .lines()
                .next()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(persisted["mode"], "applied");
        assert_eq!(persisted["status"], "rejected");
    }

    #[test]
    fn compact_state_hash_changes_with_node_input_but_receipt_does_not_store_text() {
        let a = input("Repair parser", "Preserve the existing syntax behavior.");
        let b = input("Repair parser", "Change the public API.");
        assert_ne!(semantic_input_hash(&a), semantic_input_hash(&b));

        let receipt = receipt_base(&a, "rejected", "unsupported mode".into());
        let serialized = serde_json::to_string(&receipt).unwrap();
        let value: Value = serde_json::from_str(&serialized).unwrap();
        assert!(!serialized.contains("Preserve the existing syntax behavior"));
        assert!(value.get("input_hash").is_some());
        assert_eq!(value["applied_route"]["model"], "qwen2.5-coder:7b");
    }

    #[test]
    fn candidate_labels_are_short_and_map_back_to_full_inventory_ids() {
        let mut shortlist = sample_shortlist();
        let (labels, criteria) = labels_and_criteria(&shortlist);
        assert!(criteria.contains_key("c0") && criteria.contains_key("c1"));
        assert!(labels.iter().all(|item| item.label.len() <= 3));
        assert!(labels
            .iter()
            .all(|item| item.candidate_id.starts_with("cand-")));
        assert_eq!(labels[0].candidate_id, shortlist.candidates[0].candidate_id);
        assert_eq!(
            labels[0].tool_support_evidence,
            shortlist.candidates[0].tool_support_evidence
        );
        shortlist.candidates.clear();
    }

    #[test]
    fn receipt_append_is_one_parseable_json_line() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(LAYA_ROUTING_LOG_FILE);
        let receipt = receipt_base(
            &input("title", "private description"),
            "rejected",
            "test".into(),
        );
        append_receipt_at(&path, &receipt).unwrap();
        let contents = std::fs::read_to_string(path).unwrap();
        assert_eq!(contents.lines().count(), 1);
        let parsed: Value = serde_json::from_str(contents.trim()).unwrap();
        assert_eq!(parsed["node_id"], "node-1");
        assert!(!contents.contains("private description"));
    }

    #[tokio::test]
    async fn off_mode_skips_receipt_and_missing_inventory_abstains_with_baseline() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(LAYA_ROUTING_LOG_FILE);
        let node = input("node title", "private node description");
        assert!(shadow_node_dispatch_with_settings(
            node.clone(),
            test_settings(RoutingMode::Off),
            None,
            Some(&path),
        )
        .await
        .is_none());
        assert!(!path.exists());

        let receipt = shadow_node_dispatch_with_settings(
            node,
            test_settings(RoutingMode::Shadow),
            None,
            Some(&path),
        )
        .await
        .expect("shadow mode records an abstention");
        assert_eq!(receipt.status, "abstained");
        assert_eq!(
            receipt.applied_route.model.as_deref(),
            Some("qwen2.5-coder:7b")
        );
        assert!(receipt.inventory_snapshot_id.is_none());
        assert!(!receipt.roster_complete);
        assert_eq!(
            receipt.policy_version.as_deref(),
            Some(super::super::laya_policy::LAYA_POLICY_VERSION)
        );
        assert_eq!(
            receipt.context_gate_status,
            "unspecified_capacity_unverified"
        );
        assert!(receipt.tool_support_required);
        let line = std::fs::read_to_string(path).unwrap();
        assert!(!line.contains("private node description"));
    }

    #[tokio::test]
    async fn oversized_task_is_rejected_without_silent_truncation_or_laya_request() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let request_count = Arc::new(AtomicUsize::new(0));
        let server_count = Arc::clone(&request_count);
        let server = tokio::spawn(async move {
            if tokio::time::timeout(Duration::from_millis(250), listener.accept())
                .await
                .is_ok_and(|accepted| accepted.is_ok())
            {
                server_count.fetch_add(1, Ordering::SeqCst);
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(LAYA_ROUTING_LOG_FILE);
        let long = "x".repeat(MAX_STATE_CHARS + 1);
        let mut settings = test_settings(RoutingMode::Shadow);
        settings.client.base_url = format!("http://{address}/");
        let receipt = shadow_node_dispatch_with_settings(
            input("title", &long),
            settings,
            Some(Arc::new(oversized_configured_snapshot())),
            Some(&path),
        )
        .await
        .unwrap();
        server.await.unwrap();

        assert_eq!(receipt.status, "abstained");
        assert!(receipt.fallback_provenance.contains("exceeds"));
        assert_eq!(request_count.load(Ordering::SeqCst), 0);
        assert!(!std::fs::read_to_string(path).unwrap().contains(&long));
    }

    #[tokio::test]
    async fn non_loopback_endpoint_is_rejected_before_dispatch_or_network_io() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(LAYA_ROUTING_LOG_FILE);
        let mut settings = test_settings(RoutingMode::Shadow);
        settings.client.base_url = "https://example.com/".into();
        let receipt = shadow_node_dispatch_with_settings(
            input("title", "task description"),
            settings,
            None,
            Some(&path),
        )
        .await
        .unwrap();
        assert_eq!(receipt.status, "rejected");
        assert_eq!(
            receipt.applied_route.model.as_deref(),
            Some("qwen2.5-coder:7b")
        );
        assert!(receipt.fallback_provenance.contains("local endpoint"));
    }

    #[tokio::test]
    async fn cancelled_waiter_does_not_restart_shared_local_inference() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let (sender, receiver) = watch::channel(None);
        let invocation_count = Arc::new(AtomicUsize::new(0));
        let task_count = Arc::clone(&invocation_count);
        let (started, started_rx) = tokio::sync::oneshot::channel();
        start_shared_request(sender, async move {
            task_count.fetch_add(1, Ordering::SeqCst);
            let _ = started.send(());
            tokio::time::sleep(Duration::from_millis(20)).await;
            Ok::<_, String>(73usize)
        });

        let mut first_receiver = receiver.clone();
        let first = tokio::spawn(async move { wait_shared(&mut first_receiver).await });
        started_rx.await.unwrap();

        let (joined, joined_rx) = tokio::sync::oneshot::channel();
        let mut second_receiver = receiver;
        let second = tokio::spawn(async move {
            let _ = joined.send(());
            wait_shared(&mut second_receiver).await
        });
        joined_rx.await.unwrap();
        first.abort();
        let _ = first.await;
        assert_eq!(second.await.unwrap().unwrap().unwrap(), 73);
        assert_eq!(invocation_count.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn closed_request_sender_is_finished_and_can_be_evicted() {
        let (sender, receiver) = watch::channel(None::<Result<LayaDecision, String>>);
        drop(sender);
        assert!(cache_entry_finished(&receiver));
        assert!(cache_entry_failed(&receiver));
    }

    fn test_settings(mode: RoutingMode) -> RoutingSettings {
        RoutingSettings {
            mode,
            client: LayaClientConfig {
                base_url: "http://127.0.0.1:8000/".into(),
                checkpoint_alias: "english".into(),
                timeout: Duration::from_millis(100),
                max_len: 32,
                head_max_len: 16,
                shadow_min_answer_confidence: 0.9,
            },
            allow_ungraduated_shadow: false,
            strict_local_trial: false,
            config_error: None,
        }
    }

    fn sample_shortlist() -> LayaShortlist {
        // The descriptor fields are intentionally constructed by serializing only through the
        // test helper that mirrors the policy's public shape. The policy's real selector is
        // exercised by its own inventory tests.
        use super::super::laya_policy::{CostBasis, LayaCandidate, RoleEvidence};
        LayaShortlist {
            policy_version: "policy-v1".into(),
            role: WorkflowRole::Edit,
            preference: LocalPreference::LocalPreferred,
            graduation_required: false,
            candidates: vec!["a", "b"]
                .into_iter()
                .enumerate()
                .map(|(i, suffix)| LayaCandidate {
                    candidate_id: format!("cand-{suffix}-{}", "a".repeat(48)),
                    provider: "ollama".into(),
                    model: format!("local-{i}"),
                    provider_kind: super::super::inventory::ProviderKind::Native,
                    billing: crate::providers::base::BillingClass::SelfHosted,
                    locality: crate::providers::base::AdapterLocality::Local,
                    role_evidence: RoleEvidence::KnowledgeBaseOnly,
                    tool_support_evidence: (i == 0).then(|| {
                        super::super::inventory::ToolSupportEvidence {
                            source: "ollama_api_show_capabilities".into(),
                            endpoint_ref: "http://localhost:11434".into(),
                            requested_model: format!("local-{i}"),
                            observed_at: chrono::DateTime::parse_from_rfc3339(
                                "2026-10-15T12:00:00Z",
                            )
                            .unwrap()
                            .with_timezone(&chrono::Utc),
                        }
                    }),
                    cost_basis: CostBasis::ZeroMarginalByContract,
                    comparison_cost_usd: Some(0.0),
                    description: format!("local model {i}; role evidence available"),
                })
                .collect(),
            primary_candidate_id: Some("cand-a".into()),
            fallback_candidate_id: Some("cand-b".into()),
            exclusions: Vec::new(),
            omitted_candidate_ids: Vec::new(),
            abstention: None,
        }
    }

    fn sample_decision_view() -> LayaDecisionView {
        use super::super::inventory::{Availability, CandidateSource, PriceStatus};
        use super::super::laya_policy::{CostBasis, LayaExclusion, LayaRosterEntry, RoleEvidence};

        let shortlist = sample_shortlist();
        let mut roster: Vec<LayaRosterEntry> = shortlist
            .candidates
            .iter()
            .enumerate()
            .map(|(index, candidate)| LayaRosterEntry {
                candidate_id: candidate.candidate_id.clone(),
                provider: candidate.provider.clone(),
                model: candidate.model.clone(),
                endpoint_ref: Some("http://127.0.0.1:11434".into()),
                served_model_observed: None,
                sources: vec![CandidateSource::RolePin],
                pin_labels: vec!["edit".into()],
                configured: true,
                authenticated: Some(true),
                provider_kind: candidate.provider_kind,
                billing: candidate.billing,
                locality: candidate.locality,
                availability: Availability::Available,
                availability_observed_at: Some(chrono::Utc::now()),
                context_limit: Some(32_000),
                price_status: PriceStatus::Priced,
                input_usd_per_mtok: Some(0.0),
                output_usd_per_mtok: Some(0.0),
                role_evidence: candidate.role_evidence,
                graduated_evidence_roles: vec!["edit".into()],
                cost_basis: candidate.cost_basis,
                comparison_cost_usd: candidate.comparison_cost_usd,
                supports_tools: candidate.tool_support_evidence.as_ref().map(|_| true),
                tool_support_fresh: candidate.tool_support_evidence.as_ref().is_some_and(|e| {
                    e.observed_at <= chrono::Utc::now()
                        && chrono::Utc::now().signed_duration_since(e.observed_at)
                            <= chrono::Duration::minutes(15)
                }),
                tool_support_evidence: candidate.tool_support_evidence.clone(),
                eligible: true,
                choice_option: true,
                choice_label: Some(format!("c{index}")),
                choice_status: super::super::laya_policy::RosterChoiceStatus::SelectableChoice,
                exclusions: Vec::new(),
            })
            .collect();
        roster.push(LayaRosterEntry {
            candidate_id: "cand-roster-only-unauthorized".into(),
            provider: "metered-unpinned".into(),
            model: "configured-paid-model".into(),
            endpoint_ref: Some("https://api.example.invalid".into()),
            served_model_observed: None,
            sources: vec![CandidateSource::UserEntry],
            pin_labels: Vec::new(),
            configured: true,
            authenticated: Some(false),
            provider_kind: super::super::inventory::ProviderKind::Native,
            billing: crate::providers::base::BillingClass::MeteredApi,
            locality: crate::providers::base::AdapterLocality::Remote,
            availability: Availability::Available,
            availability_observed_at: Some(chrono::Utc::now()),
            context_limit: Some(32_000),
            price_status: PriceStatus::Priced,
            input_usd_per_mtok: Some(1.0),
            output_usd_per_mtok: Some(2.0),
            role_evidence: RoleEvidence::Graduated,
            graduated_evidence_roles: vec!["edit".into()],
            cost_basis: CostBasis::InputOutputTokenPriceProxy,
            comparison_cost_usd: Some(3.0),
            supports_tools: None,
            tool_support_fresh: false,
            tool_support_evidence: None,
            eligible: false,
            choice_option: false,
            choice_label: None,
            choice_status: super::super::laya_policy::RosterChoiceStatus::Ineligible,
            exclusions: vec![LayaExclusion {
                candidate_id: "cand-roster-only-unauthorized".into(),
                reason: "not_authorized".into(),
                detail: "metered provider is not pinned or otherwise authorized".into(),
            }],
        });
        LayaDecisionView {
            roster,
            roster_complete: true,
            roster_omitted_count: 0,
            shortlist,
        }
    }

    fn six_choice_roster_with_excluded_routes() -> LayaDecisionView {
        use super::super::laya_policy::{LayaCandidate, RoleEvidence, RosterChoiceStatus};

        let mut view = sample_decision_view();
        while view.shortlist.candidates.len() < 6 {
            let index = view.shortlist.candidates.len();
            let mut candidate: LayaCandidate = view.shortlist.candidates[0].clone();
            candidate.candidate_id = format!("candidate-{index}");
            candidate.provider = format!("local-{}", index % 2);
            candidate.model = format!("coder-model-{index}");
            candidate.description = format!("local self-hosted graduated {index}");
            view.shortlist.candidates.push(candidate.clone());

            let mut entry = view.roster[0].clone();
            entry.candidate_id = candidate.candidate_id;
            entry.provider = candidate.provider;
            entry.model = candidate.model;
            entry.endpoint_ref = Some(format!("http://127.0.0.1:{}", 11434 + index % 2));
            entry.choice_label = Some(format!("c{index}"));
            entry.choice_option = true;
            entry.eligible = true;
            entry.choice_status = RosterChoiceStatus::SelectableChoice;
            view.roster.push(entry);
        }
        while view
            .roster
            .iter()
            .filter(|entry| !entry.choice_option)
            .count()
            < 3
        {
            let index = view.roster.len();
            let mut entry = view
                .roster
                .iter()
                .find(|entry| !entry.choice_option)
                .unwrap()
                .clone();
            entry.candidate_id = format!("excluded-{index}");
            entry.provider = "metered-remote".into();
            entry.model = format!("configured-excluded-{index}");
            entry.endpoint_ref = Some("https://api.example.invalid".into());
            entry.role_evidence = RoleEvidence::None;
            entry.graduated_evidence_roles.clear();
            entry.eligible = false;
            entry.choice_status = RosterChoiceStatus::Ineligible;
            entry.exclusions[0].candidate_id = entry.candidate_id.clone();
            view.roster.push(entry);
        }
        view
    }

    #[test]
    fn compact_roster_fits_six_choices_exclusions_and_moderate_task() {
        let view = six_choice_roster_with_excluded_routes();
        let task = "x".repeat(500);
        let state = compact_node_state(&input("Refactor routing", &task), false).unwrap();
        let combined = append_roster_context(&state, &view)
            .expect("six choices and a few configured exclusions fit compact context");
        assert!(combined.chars().count() <= MAX_STATE_CHARS);
        for index in 0..6 {
            assert!(combined.contains(&format!("c{index}")));
            // The first two choices come from the sample shortlist; the helper
            // appends coder-model-2 through coder-model-5. Check each actual
            // choice's model so the test validates full roster serialization.
            assert!(combined.contains(&view.shortlist.candidates[index].model));
        }
        for entry in view.roster.iter().filter(|entry| !entry.choice_option) {
            assert!(combined.contains(&entry.model));
            assert!(combined.contains("not_authorized"));
        }
        assert!(combined.contains("graduated"));
        assert!(combined.contains("contract-zero"));
        assert!(combined.contains("context tokens"));
        assert!(combined.contains("tool status"));
    }

    fn oversized_configured_snapshot() -> super::super::inventory::InventorySnapshot {
        use super::super::inventory::{AdapterInput, InventoryInputs};
        use crate::providers::base::{
            AdapterAuth, AdapterContract, AdapterLocality, BillingClass, ProviderType,
        };

        let now = chrono::Utc::now();
        let models: Vec<(String, Option<usize>)> = (0..24)
            .map(|index| {
                (
                    format!("model-{index:02}-{}", "x".repeat(100)),
                    Some(32_000),
                )
            })
            .collect();
        let locally_installed = models
            .iter()
            .map(|(model, _)| ("ollama".to_string(), model.clone()))
            .collect();
        let inputs = InventoryInputs {
            adapters: vec![AdapterInput {
                id: "ollama".into(),
                provider_type: ProviderType::Preferred,
                contract: AdapterContract {
                    billing: BillingClass::SelfHosted,
                    locality: AdapterLocality::Local,
                    auth: AdapterAuth::Keyless,
                    is_cli: false,
                    endpoint: Some("http://127.0.0.1:11434".into()),
                },
                configured: true,
                known_models: models,
            }],
            locally_installed,
            roster_version: "routing-test".into(),
            now: Some(now),
            ..InventoryInputs::default()
        };
        super::super::inventory::build_snapshot(inputs, &|_, _| None)
    }

    #[tokio::test]
    async fn dispatch_roster_overflow_abstains_before_any_laya_request() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let request_count = Arc::new(AtomicUsize::new(0));
        let server_count = Arc::clone(&request_count);
        let server = tokio::spawn(async move {
            if tokio::time::timeout(Duration::from_millis(250), listener.accept())
                .await
                .is_ok_and(|accepted| accepted.is_ok())
            {
                server_count.fetch_add(1, Ordering::SeqCst);
            }
        });

        let mut settings = test_settings(RoutingMode::Shadow);
        settings.client.base_url = format!("http://{address}/");
        let task_description = "task ".repeat(100);
        let mut node = input("Summarize configured models", &task_description);
        node.require_tools = false;
        let dir = tempfile::tempdir().unwrap();
        let receipt_path = dir.path().join(LAYA_ROUTING_LOG_FILE);
        let receipt = shadow_node_dispatch_with_settings(
            node,
            settings,
            Some(Arc::new(oversized_configured_snapshot())),
            Some(&receipt_path),
        )
        .await
        .unwrap();
        server.await.unwrap();

        assert_eq!(receipt.status, "abstained");
        assert_eq!(receipt.configured_roster.len(), 24);
        assert!(!receipt.roster_complete);
        assert!(receipt
            .fallback_provenance
            .contains("exceeds the local 4000-character bound"));
        assert_eq!(request_count.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn roster_context_is_complete_separate_from_choices_and_preserves_applied_route() {
        let node = input("Repair parser", "Preserve syntax behavior.");
        let view = sample_decision_view();
        let state = compact_node_state(&node, false).unwrap();
        let expanded = append_roster_context(&state, &view).unwrap();
        assert!(expanded.chars().count() <= MAX_STATE_CHARS);
        assert!(expanded.contains("configured-paid-model"));
        assert!(expanded.contains("not_authorized"));
        assert!(expanded.contains("awareness-only"));
        assert!(
            expanded.contains("pins=edit"),
            "exact role-pin labels reach the Laya prompt"
        );
        let (_, criteria) = labels_and_criteria(&view.shortlist);
        assert_eq!(criteria.len(), 2);
        assert!(!criteria
            .values()
            .any(|description| description.contains("configured-paid-model")));

        let digest = decision_roster_digest("inventory-before", &view);
        let receipt = attach_roster(
            receipt_base(&node, "abstained", "shadow only".into()),
            &view,
            digest,
            true,
        );
        assert!(receipt.roster_complete);
        assert_eq!(receipt.configured_roster.len(), view.roster.len());
        assert_eq!(receipt.applied_route, node.applied_route);
        assert!(receipt.proposal.is_none());
    }

    #[test]
    fn roster_digest_tracks_snapshot_and_configuration_changes() {
        let mut view = sample_decision_view();
        let before = decision_roster_digest("inventory-1", &view);
        let same_semantics_new_snapshot = decision_roster_digest("inventory-2", &view);
        assert_ne!(before, same_semantics_new_snapshot);

        let roster_only = view
            .roster
            .iter_mut()
            .find(|entry| entry.model == "configured-paid-model")
            .unwrap();
        roster_only.configured = false;
        let changed_configuration = decision_roster_digest("inventory-1", &view);
        assert_ne!(before, changed_configuration);
        let before_policy = decision_policy_hash(&view.shortlist, &sample_decision_view(), &before);
        let after_policy = decision_policy_hash(&view.shortlist, &view, &changed_configuration);
        assert_ne!(before_policy, after_policy);

        let client = LayaClient::new(test_settings(RoutingMode::Shadow).client).unwrap();
        let input_state = compact_node_state(&input("title", "task"), false).unwrap();
        let before_view = sample_decision_view();
        let before_state = append_roster_context(&input_state, &before_view).unwrap();
        let after_state = append_roster_context(&input_state, &view).unwrap();
        let (_, criteria) = labels_and_criteria(&view.shortlist);
        assert_ne!(
            client
                .request_fingerprint(&before_state, &criteria)
                .unwrap(),
            client.request_fingerprint(&after_state, &criteria).unwrap()
        );
    }

    #[test]
    fn roster_or_task_state_overflow_abstains_without_truncation() {
        let view = sample_decision_view();
        let too_long = "x".repeat(MAX_STATE_CHARS);
        assert!(append_roster_context(&too_long, &view).is_none());
        let unicode_near_bound = "é".repeat(MAX_STATE_CHARS - 1);
        assert!(append_roster_context(&unicode_near_bound, &view).is_none());

        let mut incomplete = view;
        incomplete.roster_complete = false;
        incomplete.roster_omitted_count = 1;
        assert!(append_roster_context("small state", &incomplete).is_none());
        let receipt = attach_roster(
            receipt_base(
                &input("title", "description"),
                "abstained",
                "overflow".into(),
            ),
            &incomplete,
            "roster-hash".into(),
            false,
        );
        assert!(!receipt.roster_complete);
        assert_eq!(receipt.roster_omitted_count, 1);
    }

    #[test]
    fn proposal_mapping_rejects_roster_only_candidate_membership() {
        let shortlist = sample_shortlist();
        let (labels, _) = labels_and_criteria(&shortlist);
        let decision = LayaDecision {
            choice: "roster-only".into(),
            probabilities: BTreeMap::from([("roster-only".into(), 0.99)]),
            answer_confidence: 0.99,
            abstention_threshold: 0.9,
            abstention: "none".into(),
            inference_model: "test".into(),
            checkpoint: "english".into(),
            checkpoint_repo: None,
            checkpoint_revision: None,
            calibration_identity: None,
            routing_reason: "test".into(),
            usage: super::super::laya_client::LayaUsage {
                input_tokens: 1,
                output_tokens: 1,
                state_tokens: 1,
                state_tokens_dropped: 0,
                truncated: false,
                truncated_questions: Vec::new(),
                collapsed_options: BTreeMap::new(),
            },
        };
        assert!(proposal_from_decision(&shortlist, &labels, &decision).is_none());
    }

    /// Run 29 (the CLI27 fixture), as reconstructed in
    /// `inventory-truth-audit/size_roster.py`: an OpenAI-compatible adapter on a
    /// custom host carrying its 25-model vendor catalogue, seven local catalogue
    /// models with no listing, three CLI adapters whose executables are absent, two
    /// keyless local adapters configured only by defaults, and the CLI-selected
    /// session route. Under the truthful-roster rules only the session route
    /// remains and the Laya request state fits the bound; without the catalogue
    /// scope the same machine abstains at the bound.
    #[test]
    fn run_29_shaped_roster_is_only_the_session_route_and_fits_the_state_bound() {
        use super::super::inventory::{
            build_snapshot, scope_catalogues_to_endpoints, AdapterInput, InventoryInputs, PinInput,
        };
        use crate::providers::base::{
            AdapterAuth, AdapterContract, AdapterLocality, BillingClass, ProviderType,
        };

        fn contract(
            billing: BillingClass,
            locality: AdapterLocality,
            auth: AdapterAuth,
            is_cli: bool,
            endpoint: Option<&str>,
        ) -> AdapterContract {
            AdapterContract {
                billing,
                locality,
                auth,
                is_cli,
                endpoint: endpoint.map(str::to_string),
            }
        }
        fn route_adapter(
            id: &str,
            contract: AdapterContract,
            configured: bool,
            models: &[&str],
        ) -> AdapterInput {
            AdapterInput {
                id: id.to_string(),
                provider_type: ProviderType::Builtin,
                contract,
                configured,
                known_models: models
                    .iter()
                    .map(|m| (m.to_string(), Some(128_000)))
                    .collect(),
            }
        }
        fn run_29_inputs() -> InventoryInputs {
            let metered = contract(
                BillingClass::MeteredApi,
                AdapterLocality::Remote,
                AdapterAuth::ApiKey,
                false,
                Some("http://127.0.0.1:49217"),
            );
            let cli = |billing| {
                contract(
                    billing,
                    AdapterLocality::Remote,
                    AdapterAuth::Session,
                    true,
                    None,
                )
            };
            let local = |endpoint| {
                contract(
                    BillingClass::SelfHosted,
                    AdapterLocality::Local,
                    AdapterAuth::Keyless,
                    false,
                    endpoint,
                )
            };
            InventoryInputs {
                adapters: vec![
                    route_adapter(
                        "openai",
                        metered,
                        true,
                        &[
                            "gpt-6-luna",
                            "gpt-5.1-codex",
                            "gpt-5-nano",
                            "gpt-5.2",
                            "gpt-5.6",
                            "gpt-5.4-pro",
                            "gpt-6-sol",
                            "gpt-6-astra",
                            "gpt-5.6-luna",
                            "gpt-5.6-sol",
                            "gpt-5.2-codex",
                            "gpt-5-codex",
                            "gpt-5.6-mini",
                            "gpt-4.1",
                            "o3",
                            "gpt-6.1-sol",
                            "gpt-4.1-mini",
                            "gpt-5.4-mini",
                            "gpt-4o-mini",
                            "gpt-5.6-terra",
                            "gpt-5.4",
                            "gpt-4o",
                            "o4-mini",
                            "gpt-5.3-codex",
                            "gpt-5.4-nano",
                        ],
                    ),
                    route_adapter(
                        "ollama",
                        local(Some("http://127.0.0.1:49218")),
                        true,
                        &[
                            "qwen3",
                            "qwen3-vl",
                            "qwen3-coder:30b",
                            "qwen3-coder:480b-cloud",
                            "qwen2.5-coder:7b",
                            "minicpm5-2b-q8",
                            "openbmb/minicpm5:q8_0",
                        ],
                    ),
                    // Executable absent: the CLI presence rule answers false.
                    route_adapter(
                        "codex",
                        cli(BillingClass::Subscription),
                        false,
                        &[
                            "gpt-5.2-codex",
                            "gpt-5.1-codex-max",
                            "gpt-5.1-codex-mini",
                            "gpt-5.2",
                        ],
                    ),
                    route_adapter(
                        "cursor-agent",
                        cli(BillingClass::Subscription),
                        false,
                        &["auto", "composer-2", "composer-2-fast"],
                    ),
                    route_adapter(
                        "gemini-cli",
                        cli(BillingClass::Unknown),
                        false,
                        &[
                            "gemini-2.5-pro",
                            "gemini-2.5-flash",
                            "gemini-2.5-flash-lite",
                        ],
                    ),
                    // Keyless local adapters still configured by defaults alone.
                    route_adapter(
                        "qwen38_split",
                        local(Some("http://127.0.0.1:8081")),
                        true,
                        &["qwen3.8-27b"],
                    ),
                    route_adapter(
                        "apple_foundation_models",
                        local(None),
                        true,
                        &["apple-on-device"],
                    ),
                ],
                pins: vec![PinInput {
                    label: "active_session".into(),
                    provider: "openai".into(),
                    model: "gpt-4o-mini".into(),
                }],
                roster_version: "run-29".into(),
                ..InventoryInputs::default()
            }
        }

        let constraints = EligibilityConstraints {
            role: Some(WorkflowRole::Edit),
            ..Default::default()
        };
        let view_of = |inputs: InventoryInputs| {
            build_laya_decision_view(
                &build_snapshot(inputs, &|_, _| None),
                &constraints,
                WorkflowRole::Edit,
                QualityRequirement {
                    require_graduation: false,
                    min_context_tokens: None,
                    require_tools: true,
                },
                LocalPreference::LocalPreferred,
                &BTreeMap::new(),
                MAX_LAYA_SHORTLIST,
                chrono::Utc::now(),
            )
        };
        // Run 29's task text was 677 characters (routing-shadow `task_text_chars`).
        let description = "d".repeat(657);
        let mut node = input("Fix slug punctuation", &description);
        node.applied_route = AppliedRoute {
            role: Some("edit".into()),
            provider: Some("openai".into()),
            model: Some("gpt-4o-mini".into()),
            source: Some("session_fallback".into()),
        };
        let state = compact_node_state(&node, false).unwrap();

        let mut scoped = run_29_inputs();
        scope_catalogues_to_endpoints(
            &mut scoped,
            &std::collections::BTreeSet::from(["openai".to_string()]),
        );
        let view = view_of(scoped);
        let routes: Vec<(String, String)> = view
            .roster
            .iter()
            .map(|entry| (entry.provider.clone(), entry.model.clone()))
            .collect();
        assert_eq!(
            routes,
            vec![("openai".to_string(), "gpt-4o-mini".to_string())]
        );
        assert!(view.roster_complete);
        let request = append_roster_context(&state, &view).expect("the truthful roster fits");
        // Oracle: size_roster.py roster D, about 2,019 characters.
        assert!(request.chars().count() <= MAX_STATE_CHARS);

        let unscoped = view_of(run_29_inputs());
        assert_eq!(
            unscoped.roster.len(),
            25,
            "without the catalogue scope the vendor catalogue fills the roster"
        );
        assert!(append_roster_context(&state, &unscoped).is_none());
    }
}
