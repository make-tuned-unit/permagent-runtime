//! Pure, shadow-only local-first shortlist policy for a future local routing head.
//!
//! This module proposes candidates; it does not resolve pins, authorize paid
//! usage, or dispatch. The caller supplies the decision-time inventory and the
//! same eligibility constraints used elsewhere. Default quality requires
//! persisted graduation evidence for the exact workflow role. Turning that
//! requirement off is useful only for shadow experiments and is marked on the
//! result so it cannot be mistaken for applied evidence.

use std::cmp::Ordering;
use std::collections::BTreeMap;

use serde::Serialize;

use crate::providers::base::{AdapterLocality, BillingClass};

use super::inventory::{
    Availability, CandidateSource, EligibilityConstraints, InventorySnapshot, ModelCandidate,
    PriceStatus, ProviderKind, ToolSupportEvidence, Workload,
};
use super::recommend::WorkflowRole;

pub const LAYA_POLICY_VERSION: &str = "laya-configured-roster-local-first-v4";
pub const MAX_LAYA_SHORTLIST: usize = 6;
/// Hard receipt bound for the configured roster. Overflow is explicit and
/// prevents a Laya request; it is never treated as a complete roster.
pub const MAX_LAYA_ROSTER_ENTRIES: usize = 128;

/// Whether remote candidates may appear after the preferred on-device choice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LocalPreference {
    /// Put proven local, self-hosted candidates first; retain eligible fallbacks.
    LocalPreferred,
    /// Only local, self-hosted candidates may be proposed.
    LocalOnly,
}

/// Additional task-specific evidence gates that the inventory schema does not
/// encode. Context and tool support are hard requirements when requested; an
/// unknown value fails closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct QualityRequirement {
    /// Require persisted graduation evidence for this exact `role`.
    /// `false` is intended for shadow-only experiments, not dispatch.
    pub require_graduation: bool,
    pub min_context_tokens: Option<usize>,
    pub require_tools: bool,
}

impl Default for QualityRequirement {
    fn default() -> Self {
        Self {
            require_graduation: true,
            min_context_tokens: None,
            require_tools: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RoleEvidence {
    Graduated,
    KnowledgeBaseOnly,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CostBasis {
    /// Caller-supplied measured cost for this candidate/workload. This basis
    /// sorts separately from proxy and contractual cost; the amounts are not
    /// compared across bases.
    ObservedTaskCost,
    /// Input + output token-rate proxy only; excludes cache and reasoning costs.
    InputOutputTokenPriceProxy,
    /// Contractually zero marginal per-call charge; this says nothing about quota.
    ZeroMarginalByContract,
    /// No comparable cost evidence was available.
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LayaCandidate {
    pub candidate_id: String,
    pub provider: String,
    pub model: String,
    pub provider_kind: ProviderKind,
    pub billing: BillingClass,
    pub locality: AdapterLocality,
    pub role_evidence: RoleEvidence,
    #[serde(default)]
    pub tool_support_evidence: Option<ToolSupportEvidence>,
    pub cost_basis: CostBasis,
    /// A measured amount or an explicitly labelled 1M-in/1M-out rate proxy.
    /// Not an all-in estimate of a real invocation.
    pub comparison_cost_usd: Option<f64>,
    /// Stable, concise facts a client may use when applying its own criteria.
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LayaExclusion {
    pub candidate_id: String,
    /// Existing inventory reason code or a `laya_*` extra gate.
    pub reason: String,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LayaShortlist {
    pub policy_version: String,
    pub role: WorkflowRole,
    pub preference: LocalPreference,
    /// True only when exact role graduation was required for every candidate.
    pub graduation_required: bool,
    /// Ordered by evidence class, locality preference, then cost evidence
    /// class. Numeric costs are compared only within the same basis.
    pub candidates: Vec<LayaCandidate>,
    pub primary_candidate_id: Option<String>,
    pub fallback_candidate_id: Option<String>,
    /// All inventory exclusions plus this policy's stricter exclusions.
    pub exclusions: Vec<LayaExclusion>,
    /// Eligible candidates beyond the output bound, in stable order.
    pub omitted_candidate_ids: Vec<String>,
    /// Present when the policy found no candidate or the caller requested zero.
    pub abstention: Option<String>,
}

/// One configured/source-qualified inventory route, whether or not it is
/// eligible for this task. Roster visibility never grants authorization.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LayaRosterEntry {
    pub candidate_id: String,
    pub provider: String,
    pub model: String,
    pub endpoint_ref: Option<String>,
    pub served_model_observed: Option<String>,
    pub sources: Vec<CandidateSource>,
    /// Exact user-configured role labels for this provider/model route.
    pub pin_labels: Vec<String>,
    pub configured: bool,
    pub authenticated: Option<bool>,
    pub provider_kind: ProviderKind,
    pub billing: BillingClass,
    pub locality: AdapterLocality,
    pub availability: Availability,
    pub availability_observed_at: Option<chrono::DateTime<chrono::Utc>>,
    pub context_limit: Option<usize>,
    pub price_status: PriceStatus,
    pub input_usd_per_mtok: Option<f64>,
    pub output_usd_per_mtok: Option<f64>,
    pub role_evidence: RoleEvidence,
    pub graduated_evidence_roles: Vec<String>,
    pub cost_basis: CostBasis,
    pub comparison_cost_usd: Option<f64>,
    pub supports_tools: Option<bool>,
    pub tool_support_fresh: bool,
    pub tool_support_evidence: Option<ToolSupportEvidence>,
    /// Passes the supplied hard and quality gates, whether or not it fits the
    /// bounded choice set.
    pub eligible: bool,
    /// Present in the client choice criteria. The response validator accepts
    /// only these options, never roster-only entries.
    pub choice_option: bool,
    pub choice_label: Option<String>,
    /// Distinguishes hard eligibility failures from a candidate that was
    /// eligible but fell beyond the bounded choice limit.
    pub choice_status: RosterChoiceStatus,
    pub exclusions: Vec<LayaExclusion>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RosterChoiceStatus {
    SelectableChoice,
    EligibleOutsideShortlistLimit,
    Ineligible,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LayaDecisionView {
    pub roster: Vec<LayaRosterEntry>,
    pub roster_complete: bool,
    pub roster_omitted_count: usize,
    pub shortlist: LayaShortlist,
}

/// Build the full, bounded awareness roster separately from the only selectable
/// choices. Candidates without a configured adapter are included only when a
/// current role pin explicitly identifies the route. The caller's paid
/// authorization is preserved as supplied in `constraints`.
#[allow(clippy::too_many_arguments)]
pub fn build_laya_decision_view(
    snapshot: &InventorySnapshot,
    constraints: &EligibilityConstraints,
    role: WorkflowRole,
    quality: QualityRequirement,
    preference: LocalPreference,
    observed_costs_usd: &BTreeMap<String, f64>,
    max_candidates: usize,
    decision_at: chrono::DateTime<chrono::Utc>,
) -> LayaDecisionView {
    let shortlist = build_laya_shortlist(
        snapshot,
        constraints,
        role,
        quality,
        preference,
        observed_costs_usd,
        max_candidates,
        decision_at,
    );
    let choice_ids: std::collections::BTreeSet<String> = shortlist
        .candidates
        .iter()
        .map(|candidate| candidate.candidate_id.clone())
        .collect();
    let choice_labels: BTreeMap<String, String> = shortlist
        .candidates
        .iter()
        .enumerate()
        .map(|(index, candidate)| (candidate.candidate_id.clone(), format!("c{index}")))
        .collect();
    let eligible_ids: std::collections::BTreeSet<String> = choice_ids
        .iter()
        .cloned()
        .chain(shortlist.omitted_candidate_ids.iter().cloned())
        .collect();
    let mut exclusion_map: BTreeMap<String, Vec<LayaExclusion>> = BTreeMap::new();
    for exclusion in &shortlist.exclusions {
        exclusion_map
            .entry(exclusion.candidate_id.clone())
            .or_default()
            .push(exclusion.clone());
    }

    let mut pin_labels_by_route = BTreeMap::<(String, String), Vec<String>>::new();
    for pin in snapshot.pins() {
        pin_labels_by_route
            .entry((pin.provider.clone(), pin.model.clone()))
            .or_default()
            .push(pin.label.clone());
    }
    for labels in pin_labels_by_route.values_mut() {
        labels.sort();
        labels.dedup();
    }

    let mut candidates: Vec<&ModelCandidate> = snapshot
        .candidates()
        .iter()
        .filter(|candidate| {
            candidate.configured
                || candidate
                    .sources
                    .iter()
                    .any(|source| matches!(source, CandidateSource::RolePin))
        })
        .collect();
    candidates.sort_by(|a, b| a.candidate_id.cmp(&b.candidate_id));
    let roster_complete = candidates.len() <= MAX_LAYA_ROSTER_ENTRIES;
    let roster_omitted_count = candidates.len().saturating_sub(MAX_LAYA_ROSTER_ENTRIES);
    let mut roster = Vec::with_capacity(candidates.len().min(MAX_LAYA_ROSTER_ENTRIES));
    for candidate in candidates.into_iter().take(MAX_LAYA_ROSTER_ENTRIES) {
        let role_evidence = if has_graduated_role(candidate, role) {
            RoleEvidence::Graduated
        } else if candidate.role_evidence.as_ref().is_some_and(|e| e.kb_rated) {
            RoleEvidence::KnowledgeBaseOnly
        } else {
            RoleEvidence::None
        };
        let price = candidate.price.as_ref();
        let mut graduated_evidence_roles = candidate
            .role_evidence
            .as_ref()
            .map(|evidence| evidence.evidence_roles.clone())
            .unwrap_or_default();
        graduated_evidence_roles.sort();
        graduated_evidence_roles.dedup();
        let mut exclusions = exclusion_map
            .remove(&candidate.candidate_id)
            .unwrap_or_default();
        exclusions.sort_by(|a, b| a.reason.cmp(&b.reason).then(a.detail.cmp(&b.detail)));
        exclusions.dedup();
        let (comparison_cost_usd, cost_basis) = comparison_cost(candidate, observed_costs_usd);
        roster.push(LayaRosterEntry {
            candidate_id: candidate.candidate_id.clone(),
            provider: candidate.provider_id.clone(),
            model: candidate.requested_model.clone(),
            endpoint_ref: candidate.endpoint_ref.clone(),
            served_model_observed: candidate.served_model_observed.clone(),
            sources: candidate.sources.clone(),
            pin_labels: pin_labels_by_route
                .get(&(
                    candidate.provider_id.clone(),
                    candidate.requested_model.clone(),
                ))
                .cloned()
                .unwrap_or_default(),
            configured: candidate.configured,
            authenticated: candidate.authenticated,
            provider_kind: candidate.provider_kind,
            billing: candidate.billing,
            locality: candidate.locality,
            availability: candidate.availability,
            availability_observed_at: candidate.availability_observed_at,
            context_limit: candidate.context_limit,
            price_status: candidate.price_status,
            input_usd_per_mtok: price.and_then(|p| p.input),
            output_usd_per_mtok: price.and_then(|p| p.output),
            role_evidence,
            graduated_evidence_roles,
            cost_basis,
            comparison_cost_usd,
            supports_tools: candidate.supports_tools,
            tool_support_fresh: candidate.has_fresh_tool_support_at(decision_at),
            tool_support_evidence: candidate.tool_support_evidence.clone(),
            eligible: eligible_ids.contains(&candidate.candidate_id),
            choice_option: choice_ids.contains(&candidate.candidate_id),
            choice_label: choice_labels.get(&candidate.candidate_id).cloned(),
            choice_status: if choice_ids.contains(&candidate.candidate_id) {
                RosterChoiceStatus::SelectableChoice
            } else if eligible_ids.contains(&candidate.candidate_id) {
                RosterChoiceStatus::EligibleOutsideShortlistLimit
            } else {
                RosterChoiceStatus::Ineligible
            },
            exclusions,
        });
    }
    LayaDecisionView {
        roster,
        roster_complete,
        roster_omitted_count,
        shortlist,
    }
}

/// Build a bounded, deterministic shortlist without changing paid-provider
/// authorization or role pins. A local candidate means both Local locality and
/// SelfHosted billing; subscriptions and loopback metered APIs remain distinct.
///
/// `observed_costs_usd` is optional evidence keyed by stable candidate ID. If a
/// candidate has no measured amount, its known input+output rates are used only
/// as a labelled comparison proxy for [`Workload::REFERENCE`]. Cache-write,
/// cache-read and reasoning charges are not fabricated into that proxy.
/// `decision_at` must be the current decision time, not the snapshot build time:
/// retained tool-capability evidence is revalidated before every proposal.
#[allow(clippy::too_many_arguments)]
pub fn build_laya_shortlist(
    snapshot: &InventorySnapshot,
    constraints: &EligibilityConstraints,
    role: WorkflowRole,
    quality: QualityRequirement,
    preference: LocalPreference,
    observed_costs_usd: &BTreeMap<String, f64>,
    max_candidates: usize,
    decision_at: chrono::DateTime<chrono::Utc>,
) -> LayaShortlist {
    let limit = max_candidates.min(MAX_LAYA_SHORTLIST);
    let mut checked = constraints.clone();
    checked.automatic = true;
    checked.role = Some(role);
    checked.require_confirmed_availability = true;
    // A caller may authorize providers and choose an experiment, but estimates
    // are never enough to turn a metered route into an automatically priced one.
    checked.allow_estimated_price = false;
    if let Some(required_context) = quality.min_context_tokens {
        checked.min_context = Some(checked.min_context.unwrap_or(0).max(required_context));
    }

    let eligibility = snapshot.eligible_for(&checked);
    let mut exclusions: Vec<LayaExclusion> = eligibility
        .exclusions
        .into_iter()
        .map(|e| LayaExclusion {
            candidate_id: e.candidate_id,
            reason: e.reason.as_str().to_string(),
            detail: e.detail,
        })
        .collect();
    let mut candidates = Vec::new();

    for candidate in snapshot.candidates() {
        let eligible_by_inventory = eligibility.eligible.contains(&candidate.candidate_id);
        let local = is_local_self_hosted(candidate);
        let mut extra = Vec::new();

        if !candidate.adapter_registered {
            push_exclusion(
                &mut extra,
                candidate,
                "laya_adapter_unregistered",
                "adapter is not registered",
            );
        }
        if !candidate.configured {
            push_exclusion(
                &mut extra,
                candidate,
                "laya_adapter_unconfigured",
                "adapter is not configured",
            );
        }
        if candidate.availability != Availability::Available {
            push_exclusion(
                &mut extra,
                candidate,
                "laya_availability_unconfirmed",
                "candidate must have a confirmed available observation",
            );
        }
        if quality.require_tools && !candidate.has_fresh_tool_support_at(decision_at) {
            let (reason, detail) = match candidate.supports_tools {
                Some(false) => ("laya_tools_unsupported", "candidate does not support tools"),
                Some(true) => (
                    "laya_tools_evidence_invalid",
                    "tool evidence is missing, stale, future-dated, or does not match this deployment",
                ),
                _ => ("laya_tools_unknown", "tool support is unknown"),
            };
            push_exclusion(&mut extra, candidate, reason, detail);
        }
        let required_context = checked.min_context;
        if let Some(required) = required_context {
            match candidate.context_limit {
                Some(have) if have >= required => {}
                Some(have) => push_exclusion(
                    &mut extra,
                    candidate,
                    "context_too_small",
                    &format!("context {have} < required {required}"),
                ),
                None => push_exclusion(
                    &mut extra,
                    candidate,
                    "laya_context_unknown",
                    &format!("context capacity is unknown; {required} tokens are required"),
                ),
            }
        }
        if quality.require_graduation && !has_graduated_role(candidate, role) {
            push_exclusion(
                &mut extra,
                candidate,
                "laya_role_not_graduated",
                &format!(
                    "no persisted graduation evidence for role {}",
                    role.as_str()
                ),
            );
        }
        if candidate.is_paid()
            && (candidate.price_status != PriceStatus::Priced
                || !has_valid_input_output_rates(candidate))
        {
            push_exclusion(
                &mut extra,
                candidate,
                "laya_price_not_verified",
                "metered or unknown billing requires a verified price",
            );
        }
        if preference == LocalPreference::LocalOnly && !local {
            push_exclusion(
                &mut extra,
                candidate,
                "laya_locality_not_selfhosted_local",
                "LocalOnly requires both local execution and self-hosted billing",
            );
        }

        exclusions.extend(extra);
        if !eligible_by_inventory
            || !candidate.adapter_registered
            || !candidate.configured
            || candidate.availability != Availability::Available
            || (quality.require_tools && !candidate.has_fresh_tool_support_at(decision_at))
            || required_context
                .is_some_and(|required| candidate.context_limit.is_none_or(|have| have < required))
            || (quality.require_graduation && !has_graduated_role(candidate, role))
            || (candidate.is_paid()
                && (candidate.price_status != PriceStatus::Priced
                    || !has_valid_input_output_rates(candidate)))
            || (preference == LocalPreference::LocalOnly && !local)
        {
            continue;
        }

        let evidence = if has_graduated_role(candidate, role) {
            RoleEvidence::Graduated
        } else if candidate.role_evidence.as_ref().is_some_and(|e| e.kb_rated) {
            RoleEvidence::KnowledgeBaseOnly
        } else {
            RoleEvidence::None
        };
        let (comparison_cost_usd, cost_basis) = comparison_cost(candidate, observed_costs_usd);
        candidates.push(LayaCandidate {
            candidate_id: candidate.candidate_id.clone(),
            provider: candidate.provider_id.clone(),
            model: candidate.requested_model.clone(),
            provider_kind: candidate.provider_kind,
            billing: candidate.billing,
            locality: candidate.locality,
            role_evidence: evidence,
            tool_support_evidence: candidate.tool_support_evidence.clone(),
            cost_basis,
            comparison_cost_usd,
            description: candidate_description(
                candidate,
                role,
                evidence,
                cost_basis,
                comparison_cost_usd,
            ),
        });
    }

    // Evidence and locality are policy gates/preferences. Cost-basis order is
    // only a stable evidence grouping; it does not claim that an observation
    // is cheaper than a proxy. Dollar amounts compare only within one basis.
    candidates.sort_by(|a, b| {
        evidence_rank(a.role_evidence)
            .cmp(&evidence_rank(b.role_evidence))
            .then_with(|| local_rank(a, preference).cmp(&local_rank(b, preference)))
            .then_with(|| cost_basis_rank(a.cost_basis).cmp(&cost_basis_rank(b.cost_basis)))
            .then_with(|| compare_cost(a, b))
            .then_with(|| a.provider.cmp(&b.provider))
            .then_with(|| a.model.cmp(&b.model))
            .then_with(|| a.candidate_id.cmp(&b.candidate_id))
    });

    let omitted_candidate_ids = candidates
        .iter()
        .skip(limit)
        .map(|c| c.candidate_id.clone())
        .collect();
    candidates.truncate(limit);
    let primary_candidate_id = candidates.first().map(|c| c.candidate_id.clone());
    let fallback_candidate_id = candidates.get(1).map(|c| c.candidate_id.clone());
    let abstention = if max_candidates == 0 {
        Some("shortlist limit is zero".to_string())
    } else if candidates.is_empty() {
        Some(
            "no candidate passed inventory, authorization, availability, and quality gates"
                .to_string(),
        )
    } else {
        None
    };

    LayaShortlist {
        policy_version: LAYA_POLICY_VERSION.to_string(),
        role,
        preference,
        graduation_required: quality.require_graduation,
        candidates,
        primary_candidate_id,
        fallback_candidate_id,
        exclusions,
        omitted_candidate_ids,
        abstention,
    }
}

fn is_local_self_hosted(candidate: &ModelCandidate) -> bool {
    candidate.locality == AdapterLocality::Local && candidate.billing == BillingClass::SelfHosted
}

fn has_graduated_role(candidate: &ModelCandidate, role: WorkflowRole) -> bool {
    candidate
        .role_evidence
        .as_ref()
        .is_some_and(|e| e.evidence_roles.iter().any(|label| label == role.as_str()))
}

fn has_valid_input_output_rates(candidate: &ModelCandidate) -> bool {
    candidate.price.as_ref().is_some_and(|price| {
        [price.input, price.output]
            .into_iter()
            .all(|rate| rate.is_some_and(|value| value.is_finite() && value >= 0.0))
    })
}

fn push_exclusion(
    exclusions: &mut Vec<LayaExclusion>,
    candidate: &ModelCandidate,
    reason: &str,
    detail: &str,
) {
    exclusions.push(LayaExclusion {
        candidate_id: candidate.candidate_id.clone(),
        reason: reason.to_string(),
        detail: detail.to_string(),
    });
}

fn comparison_cost(
    candidate: &ModelCandidate,
    observed_costs_usd: &BTreeMap<String, f64>,
) -> (Option<f64>, CostBasis) {
    if let Some(value) = observed_costs_usd
        .get(&candidate.candidate_id)
        .copied()
        .filter(|v| v.is_finite() && *v >= 0.0)
    {
        return (Some(value), CostBasis::ObservedTaskCost);
    }
    match candidate.billing {
        BillingClass::SelfHosted | BillingClass::Subscription => {
            (Some(0.0), CostBasis::ZeroMarginalByContract)
        }
        BillingClass::MeteredApi | BillingClass::Unknown => match candidate
            .estimated_cost(&Workload::REFERENCE)
            .filter(|v| v.is_finite() && *v >= 0.0)
        {
            Some(value) => (Some(value), CostBasis::InputOutputTokenPriceProxy),
            None => (None, CostBasis::Unknown),
        },
    }
}

fn candidate_description(
    candidate: &ModelCandidate,
    role: WorkflowRole,
    evidence: RoleEvidence,
    cost_basis: CostBasis,
    cost: Option<f64>,
) -> String {
    let locality = if is_local_self_hosted(candidate) {
        "local/self-hosted"
    } else {
        match (candidate.locality, candidate.billing) {
            (AdapterLocality::Local, BillingClass::Subscription) => {
                "locality-declared/subscription"
            }
            (AdapterLocality::Local, BillingClass::MeteredApi) => "locality-declared/metered",
            (AdapterLocality::Remote, BillingClass::Subscription) => "remote/subscription",
            (AdapterLocality::Remote, BillingClass::SelfHosted) => "remote/self-hosted-billing",
            (AdapterLocality::Unknown, _) => "locality-unknown",
            (_, BillingClass::Unknown) => "billing-unknown",
            (AdapterLocality::Remote, BillingClass::MeteredApi) => "remote/metered",
            _ => "remote",
        }
    };
    let evidence_text = match evidence {
        RoleEvidence::Graduated => format!("graduated:{}", role.as_str()),
        RoleEvidence::KnowledgeBaseOnly => format!("kb-only:{}", role.as_str()),
        RoleEvidence::None => format!("unrated:{}", role.as_str()),
    };
    let cost_text = match (cost_basis, cost) {
        (CostBasis::ObservedTaskCost, Some(value)) => format!("observed ${value:.4}"),
        (CostBasis::InputOutputTokenPriceProxy, Some(value)) => {
            format!("I/O proxy ${value:.4}/reference")
        }
        (CostBasis::ZeroMarginalByContract, _)
            if candidate.billing == BillingClass::Subscription =>
        {
            "subscription-zero-marginal; quota may apply".to_string()
        }
        (CostBasis::ZeroMarginalByContract, _) => "self-hosted-zero-marginal".to_string(),
        _ => "cost unavailable".to_string(),
    };
    format!(
        "{}/{} · {locality} · {evidence_text} · {cost_text}",
        candidate.provider_id, candidate.requested_model
    )
}

fn local_rank(candidate: &LayaCandidate, preference: LocalPreference) -> u8 {
    match (preference, candidate.billing, candidate.locality) {
        (LocalPreference::LocalPreferred, BillingClass::SelfHosted, AdapterLocality::Local) => 0,
        (LocalPreference::LocalOnly, _, _) => 0,
        _ => 1,
    }
}

fn evidence_rank(evidence: RoleEvidence) -> u8 {
    match evidence {
        RoleEvidence::Graduated => 0,
        RoleEvidence::KnowledgeBaseOnly => 1,
        RoleEvidence::None => 2,
    }
}

fn compare_cost(a: &LayaCandidate, b: &LayaCandidate) -> Ordering {
    if a.cost_basis != b.cost_basis {
        return Ordering::Equal;
    }
    match (a.comparison_cost_usd, b.comparison_cost_usd) {
        (Some(a), Some(b)) => a.total_cmp(&b),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

fn cost_basis_rank(basis: CostBasis) -> u8 {
    match basis {
        CostBasis::ObservedTaskCost => 0,
        CostBasis::InputOutputTokenPriceProxy => 1,
        CostBasis::ZeroMarginalByContract => 2,
        CostBasis::Unknown => 3,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cost_router::inventory::{AdapterInput, InventoryInputs};
    use crate::providers::base::{AdapterAuth, AdapterContract, ProviderType};
    use crate::providers::canonical::Pricing;
    use crate::providers::inventory::{DiscoveredModel, DiscoveredSnapshot};
    use chrono::{DateTime, Utc};

    #[derive(Clone)]
    struct Spec {
        provider: &'static str,
        model: &'static str,
        billing: BillingClass,
        locality: AdapterLocality,
        configured: bool,
        context: Option<usize>,
        available: bool,
        graduated: bool,
    }

    fn spec(
        provider: &'static str,
        model: &'static str,
        billing: BillingClass,
        locality: AdapterLocality,
    ) -> Spec {
        Spec {
            provider,
            model,
            billing,
            locality,
            configured: true,
            context: Some(32_000),
            available: true,
            graduated: true,
        }
    }

    fn timestamp() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-10-15T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    fn build(specs: &[Spec]) -> InventorySnapshot {
        build_with_pins(specs, &[])
    }

    fn build_with_pins(specs: &[Spec], pins: &[(&str, &str)]) -> InventorySnapshot {
        let now = timestamp();
        let mut inputs = InventoryInputs {
            price_snapshot_id: "test-prices".into(),
            roster_version: "test-roster".into(),
            now: Some(now),
            ..InventoryInputs::default()
        };
        for candidate in specs {
            inputs.adapters.push(AdapterInput {
                id: candidate.provider.into(),
                provider_type: ProviderType::Preferred,
                contract: AdapterContract {
                    billing: candidate.billing,
                    locality: candidate.locality,
                    auth: match candidate.billing {
                        BillingClass::SelfHosted => AdapterAuth::Keyless,
                        BillingClass::Subscription => AdapterAuth::Session,
                        _ => AdapterAuth::ApiKey,
                    },
                    is_cli: false,
                    endpoint: None,
                },
                configured: candidate.configured,
                known_models: vec![(candidate.model.into(), candidate.context)],
            });
            if candidate.available {
                if candidate.locality == AdapterLocality::Local {
                    inputs
                        .locally_installed
                        .push((candidate.provider.into(), candidate.model.into()));
                } else {
                    inputs.discovered.insert(
                        candidate.provider.into(),
                        DiscoveredSnapshot {
                            models: vec![DiscoveredModel {
                                id: candidate.model.into(),
                                context_limit: candidate.context,
                                recommended: true,
                                priced: candidate.billing == BillingClass::MeteredApi,
                                first_seen: Some(now),
                                last_seen: Some(now),
                            }],
                            last_updated_at: now,
                        },
                    );
                }
            }
            if candidate.graduated {
                inputs.evidence_roles.insert(
                    (candidate.provider.into(), candidate.model.into()),
                    vec![WorkflowRole::Mechanical.as_str().into()],
                );
            }
        }
        inputs.pins.extend(pins.iter().map(|(provider, model)| {
            super::super::inventory::PinInput {
                label: "edit".into(),
                provider: (*provider).into(),
                model: (*model).into(),
            }
        }));
        let prices = |provider: &str, model: &str| {
            if model.contains("unpriced") {
                None
            } else if model.contains("missing-input") {
                Some(Pricing {
                    input: None,
                    output: Some(2.0),
                    cache_read: None,
                    cache_write: None,
                })
            } else if provider.starts_with("metered") || provider == "loopback_metered" {
                Some(Pricing {
                    input: Some(1.0),
                    output: Some(2.0),
                    cache_read: None,
                    cache_write: None,
                })
            } else {
                None
            }
        };
        super::super::inventory::build_snapshot(inputs, &prices)
    }

    fn constraints() -> EligibilityConstraints {
        EligibilityConstraints {
            paid: super::super::inventory::PaidAuthorization::AllowAll,
            ..EligibilityConstraints::default()
        }
    }

    fn shortlist(
        snapshot: &InventorySnapshot,
        preference: LocalPreference,
        quality: QualityRequirement,
    ) -> LayaShortlist {
        build_laya_shortlist(
            snapshot,
            &constraints(),
            WorkflowRole::Mechanical,
            quality,
            preference,
            &BTreeMap::new(),
            MAX_LAYA_SHORTLIST,
            timestamp(),
        )
    }

    #[test]
    fn graduated_self_hosted_local_is_first_and_subscription_is_remote_fallback() {
        let inventory = build(&[
            spec(
                "ollama",
                "local-qwen",
                BillingClass::SelfHosted,
                AdapterLocality::Local,
            ),
            spec(
                "subscription",
                "coding-model",
                BillingClass::Subscription,
                AdapterLocality::Remote,
            ),
        ]);
        let result = shortlist(
            &inventory,
            LocalPreference::LocalPreferred,
            QualityRequirement::default(),
        );
        assert_eq!(result.candidates.len(), 2);
        assert_eq!(
            result.primary_candidate_id.as_deref(),
            Some(result.candidates[0].candidate_id.as_str())
        );
        assert_eq!(result.candidates[0].billing, BillingClass::SelfHosted);
        assert_eq!(result.candidates[0].locality, AdapterLocality::Local);
        assert_eq!(result.candidates[1].billing, BillingClass::Subscription);
        assert_eq!(result.candidates[1].locality, AdapterLocality::Remote);
        assert_eq!(
            result.fallback_candidate_id.as_deref(),
            Some(result.candidates[1].candidate_id.as_str())
        );
        assert!(result.candidates[1]
            .description
            .contains("remote/subscription"));
        assert_eq!(result.candidates[0].role_evidence, RoleEvidence::Graduated);
    }

    #[test]
    fn kb_rated_but_ungraduated_local_is_rejected_and_remote_fallback_can_win() {
        let mut local = spec(
            "ollama",
            "weak-local",
            BillingClass::SelfHosted,
            AdapterLocality::Local,
        );
        local.graduated = false;
        let inventory = build(&[
            local,
            spec(
                "subscription",
                "graduated-remote",
                BillingClass::Subscription,
                AdapterLocality::Remote,
            ),
        ]);
        let result = shortlist(
            &inventory,
            LocalPreference::LocalPreferred,
            QualityRequirement::default(),
        );
        assert_eq!(result.candidates.len(), 1);
        assert_eq!(result.candidates[0].provider, "subscription");
        assert!(result.exclusions.iter().any(|e| {
            e.candidate_id == inventory.find("ollama", "weak-local").unwrap().candidate_id
                && e.reason == "laya_role_not_graduated"
        }));
    }

    #[test]
    fn local_only_rejects_remote_subscription_and_loopback_metered_api() {
        let inventory = build(&[
            spec(
                "subscription",
                "quota-model",
                BillingClass::Subscription,
                AdapterLocality::Remote,
            ),
            spec(
                "loopback_metered",
                "paid-local-endpoint",
                BillingClass::MeteredApi,
                AdapterLocality::Local,
            ),
        ]);
        let result = shortlist(
            &inventory,
            LocalPreference::LocalOnly,
            QualityRequirement::default(),
        );
        assert!(result.candidates.is_empty());
        assert_eq!(
            result.abstention.as_deref(),
            Some("no candidate passed inventory, authorization, availability, and quality gates")
        );
        assert!(result
            .exclusions
            .iter()
            .any(|e| e.reason == "laya_locality_not_selfhosted_local"));
    }

    #[test]
    fn decision_roster_shows_all_configured_routes_but_only_authorized_eligible_choices() {
        let mut retired_advertisement = spec(
            "retired-provider",
            "old-advertised-model",
            BillingClass::MeteredApi,
            AdapterLocality::Remote,
        );
        retired_advertisement.configured = false;
        let inventory = build_with_pins(
            &[
                spec(
                    "ollama",
                    "graduated-local",
                    BillingClass::SelfHosted,
                    AdapterLocality::Local,
                ),
                spec(
                    "subscription",
                    "remote-quota-model",
                    BillingClass::Subscription,
                    AdapterLocality::Remote,
                ),
                spec(
                    "metered-pinned",
                    "authorized-paid-model",
                    BillingClass::MeteredApi,
                    AdapterLocality::Remote,
                ),
                spec(
                    "metered-unpinned",
                    "unauthorized-paid-model",
                    BillingClass::MeteredApi,
                    AdapterLocality::Remote,
                ),
                retired_advertisement,
            ],
            &[("metered-pinned", "authorized-paid-model")],
        );
        let constraints = EligibilityConstraints {
            role: Some(WorkflowRole::Mechanical),
            automatic: true,
            min_context: Some(16_000),
            locality: super::super::inventory::LocalityRequirement::Any,
            paid: super::super::inventory::PaidAuthorization::PinnedRolesOnly,
            max_blended_usd_per_mtok: None,
            require_confirmed_availability: true,
            allow_estimated_price: false,
        };
        let view = build_laya_decision_view(
            &inventory,
            &constraints,
            WorkflowRole::Mechanical,
            QualityRequirement::default(),
            LocalPreference::LocalPreferred,
            &BTreeMap::new(),
            MAX_LAYA_SHORTLIST,
            timestamp(),
        );

        assert!(view.roster_complete);
        let roster_by_model: BTreeMap<&str, &LayaRosterEntry> = view
            .roster
            .iter()
            .map(|entry| (entry.model.as_str(), entry))
            .collect();
        assert_eq!(roster_by_model.len(), 4);
        assert!(!roster_by_model.contains_key("old-advertised-model"));
        assert_eq!(view.shortlist.candidates[0].model, "graduated-local");
        assert!(view
            .shortlist
            .candidates
            .iter()
            .any(|candidate| candidate.model == "remote-quota-model"));
        assert!(view
            .shortlist
            .candidates
            .iter()
            .any(|candidate| candidate.model == "authorized-paid-model"));

        let unpinned = roster_by_model["unauthorized-paid-model"];
        assert!(!unpinned.eligible);
        assert!(!unpinned.choice_option);
        assert!(unpinned
            .exclusions
            .iter()
            .any(|exclusion| { exclusion.reason == "not_authorized" }));
        assert_eq!(
            roster_by_model["remote-quota-model"].billing,
            BillingClass::Subscription
        );
        assert_eq!(
            roster_by_model["authorized-paid-model"].billing,
            BillingClass::MeteredApi
        );
    }

    #[test]
    fn decision_roster_overflow_is_explicit_and_not_silently_selectable() {
        let specs: Vec<Spec> = (0..=MAX_LAYA_ROSTER_ENTRIES)
            .map(|index| {
                let provider: &'static str = Box::leak(format!("local-{index}").into_boxed_str());
                let model: &'static str = Box::leak(format!("model-{index}").into_boxed_str());
                spec(
                    provider,
                    model,
                    BillingClass::SelfHosted,
                    AdapterLocality::Local,
                )
            })
            .collect();
        let inventory = build(&specs);
        let view = build_laya_decision_view(
            &inventory,
            &constraints(),
            WorkflowRole::Mechanical,
            QualityRequirement::default(),
            LocalPreference::LocalPreferred,
            &BTreeMap::new(),
            MAX_LAYA_SHORTLIST,
            timestamp(),
        );
        assert!(!view.roster_complete);
        assert_eq!(view.roster.len(), MAX_LAYA_ROSTER_ENTRIES);
        assert_eq!(view.roster_omitted_count, 1);
        assert!(view.roster.iter().any(|entry| {
            entry.choice_status == RosterChoiceStatus::EligibleOutsideShortlistLimit
        }));
    }

    #[test]
    fn unknown_tool_capability_stays_visible_but_cannot_be_a_choice() {
        let inventory = build(&[spec(
            "ollama",
            "tools-unknown-local",
            BillingClass::SelfHosted,
            AdapterLocality::Local,
        )]);
        let view = build_laya_decision_view(
            &inventory,
            &constraints(),
            WorkflowRole::Mechanical,
            QualityRequirement {
                require_graduation: true,
                min_context_tokens: Some(16_000),
                require_tools: true,
            },
            LocalPreference::LocalPreferred,
            &BTreeMap::new(),
            MAX_LAYA_SHORTLIST,
            timestamp(),
        );
        assert!(view.roster_complete);
        assert!(view.shortlist.candidates.is_empty());
        let entry = view
            .roster
            .iter()
            .find(|entry| entry.model == "tools-unknown-local")
            .expect("configured local model remains visible");
        assert_eq!(entry.supports_tools, None);
        assert!(!entry.eligible);
        assert!(!entry.choice_option);
        assert!(entry
            .exclusions
            .iter()
            .any(|exclusion| exclusion.reason == "laya_tools_unknown"));
    }

    #[test]
    fn roster_preserves_exact_pin_labels_for_the_candidate_route() {
        let snapshot = build_with_pins(
            &[spec(
                "metered-pinned",
                "explicit-model",
                BillingClass::MeteredApi,
                AdapterLocality::Remote,
            )],
            &[("metered-pinned", "explicit-model")],
        );
        let view = build_laya_decision_view(
            &snapshot,
            &constraints(),
            WorkflowRole::Mechanical,
            QualityRequirement::default(),
            LocalPreference::LocalPreferred,
            &BTreeMap::new(),
            MAX_LAYA_SHORTLIST,
            timestamp(),
        );
        let entry = view
            .roster
            .iter()
            .find(|entry| entry.provider == "metered-pinned" && entry.model == "explicit-model")
            .expect("the configured route remains in the Laya roster");
        assert_eq!(entry.pin_labels, vec!["edit".to_string()]);
    }

    #[test]
    fn roster_retains_configured_alias_routes_and_exact_pin_labels() {
        use super::super::inventory::{build_snapshot, AdapterInput, InventoryInputs, PinInput};
        use crate::providers::base::{AdapterAuth, AdapterContract, ProviderType};

        let endpoint = "https://shared.invalid:443".to_string();
        let inputs = InventoryInputs {
            adapters: ["vendor_a", "vendor_b"]
                .into_iter()
                .map(|id| AdapterInput {
                    id: id.to_string(),
                    provider_type: ProviderType::Custom,
                    contract: AdapterContract {
                        billing: BillingClass::MeteredApi,
                        locality: AdapterLocality::Remote,
                        auth: AdapterAuth::ApiKey,
                        is_cli: false,
                        endpoint: Some(endpoint.clone()),
                    },
                    configured: true,
                    known_models: vec![("shared-model".to_string(), Some(32_000))],
                })
                .collect(),
            pins: vec![PinInput {
                label: "review".into(),
                provider: "vendor_b".into(),
                model: "shared-model".into(),
            }],
            price_snapshot_id: "alias-prices".into(),
            roster_version: "alias-roster".into(),
            now: Some(timestamp()),
            ..InventoryInputs::default()
        };
        let snapshot = build_snapshot(inputs, &|_, _| {
            Some(crate::providers::canonical::Pricing {
                input: Some(1.0),
                output: Some(2.0),
                cache_read: None,
                cache_write: None,
            })
        });
        let view = build_laya_decision_view(
            &snapshot,
            &constraints(),
            WorkflowRole::Mechanical,
            QualityRequirement::default(),
            LocalPreference::LocalPreferred,
            &BTreeMap::new(),
            MAX_LAYA_SHORTLIST,
            timestamp(),
        );
        assert_eq!(view.roster.len(), 2);
        let vendor_a = view
            .roster
            .iter()
            .find(|entry| entry.provider == "vendor_a")
            .unwrap();
        let vendor_b = view
            .roster
            .iter()
            .find(|entry| entry.provider == "vendor_b")
            .unwrap();
        assert!(vendor_a.pin_labels.is_empty());
        assert_eq!(vendor_b.pin_labels, vec!["review"]);
    }

    #[test]
    fn current_role_pin_remains_visible_when_adapter_configuration_changes() {
        let configured = spec(
            "ollama",
            "pinned-local",
            BillingClass::SelfHosted,
            AdapterLocality::Local,
        );
        let pinned = [("ollama", "pinned-local")];
        let before = build_with_pins(std::slice::from_ref(&configured), &pinned);
        let mut unconfigured = configured;
        unconfigured.configured = false;
        let after = build_with_pins(&[unconfigured], &pinned);
        assert_ne!(before.snapshot_id(), after.snapshot_id());

        let before_view = build_laya_decision_view(
            &before,
            &constraints(),
            WorkflowRole::Mechanical,
            QualityRequirement::default(),
            LocalPreference::LocalPreferred,
            &BTreeMap::new(),
            MAX_LAYA_SHORTLIST,
            timestamp(),
        );
        let after_view = build_laya_decision_view(
            &after,
            &constraints(),
            WorkflowRole::Mechanical,
            QualityRequirement::default(),
            LocalPreference::LocalPreferred,
            &BTreeMap::new(),
            MAX_LAYA_SHORTLIST,
            timestamp(),
        );
        assert!(before_view.roster.iter().any(|entry| entry.configured));
        let after_entry = after_view
            .roster
            .iter()
            .find(|entry| entry.model == "pinned-local")
            .expect("current role pin remains visible for explanation");
        assert!(!after_entry.configured);
        assert!(after_entry
            .exclusions
            .iter()
            .any(|exclusion| exclusion.reason == "laya_adapter_unconfigured"));
    }

    #[test]
    fn unpriced_metered_and_unconfirmed_unknown_billing_are_excluded() {
        let mut unpriced = spec(
            "metered",
            "unpriced-model",
            BillingClass::MeteredApi,
            AdapterLocality::Remote,
        );
        let unknown = spec(
            "mystery",
            "unknown-billing",
            BillingClass::Unknown,
            AdapterLocality::Remote,
        );
        unpriced.graduated = true;
        let inventory = build(&[unpriced, unknown]);
        let result = shortlist(
            &inventory,
            LocalPreference::LocalPreferred,
            QualityRequirement::default(),
        );
        assert!(result.candidates.is_empty());
        assert!(result
            .exclusions
            .iter()
            .any(|e| e.reason == "price_unknown"));
        assert!(result
            .exclusions
            .iter()
            .any(|e| e.reason == "laya_price_not_verified"));
    }

    #[test]
    fn priced_flag_without_valid_input_and_output_rates_fails_closed() {
        let inventory = build(&[spec(
            "metered",
            "missing-input-rate",
            BillingClass::MeteredApi,
            AdapterLocality::Remote,
        )]);
        let result = shortlist(
            &inventory,
            LocalPreference::LocalPreferred,
            QualityRequirement::default(),
        );
        assert!(result.candidates.is_empty());
        assert!(result
            .exclusions
            .iter()
            .any(|e| e.reason == "laya_price_not_verified"));
    }

    #[test]
    fn no_graduated_local_abstains_and_tool_or_unknown_context_gates_fail_closed() {
        let mut local = spec(
            "ollama",
            "candidate",
            BillingClass::SelfHosted,
            AdapterLocality::Local,
        );
        local.graduated = false;
        local.context = None;
        let inventory = build(&[local]);
        let result = shortlist(
            &inventory,
            LocalPreference::LocalOnly,
            QualityRequirement {
                require_graduation: true,
                min_context_tokens: Some(16_000),
                require_tools: true,
            },
        );
        assert!(result.candidates.is_empty());
        assert!(result.abstention.is_some());
        assert!(result
            .exclusions
            .iter()
            .any(|e| e.reason == "laya_context_unknown"));
        assert!(result
            .exclusions
            .iter()
            .any(|e| e.reason == "laya_tools_unknown"));
        assert!(result
            .exclusions
            .iter()
            .any(|e| e.reason == "laya_role_not_graduated"));
    }

    #[test]
    fn unconfigured_or_unavailable_candidates_are_excluded() {
        let mut unconfigured = spec(
            "ollama",
            "not-configured",
            BillingClass::SelfHosted,
            AdapterLocality::Local,
        );
        unconfigured.configured = false;
        let mut unavailable = spec(
            "llamacpp",
            "not-confirmed",
            BillingClass::SelfHosted,
            AdapterLocality::Local,
        );
        unavailable.available = false;
        let inventory = build(&[unconfigured, unavailable]);
        let result = shortlist(
            &inventory,
            LocalPreference::LocalPreferred,
            QualityRequirement::default(),
        );
        assert!(result.candidates.is_empty());
        assert!(result
            .exclusions
            .iter()
            .any(|e| e.reason == "laya_adapter_unconfigured"));
        assert!(result
            .exclusions
            .iter()
            .any(|e| e.reason == "laya_availability_unconfirmed"));
    }

    #[test]
    fn observed_cost_precedes_token_price_proxy_and_shortlist_is_bounded() {
        let inventory = build(&[
            spec(
                "metered_a",
                "priced-a",
                BillingClass::MeteredApi,
                AdapterLocality::Remote,
            ),
            spec(
                "metered_b",
                "priced-b",
                BillingClass::MeteredApi,
                AdapterLocality::Remote,
            ),
        ]);
        let observed = inventory
            .candidates()
            .iter()
            .map(|c| {
                (
                    c.candidate_id.clone(),
                    if c.requested_model == "priced-a" {
                        0.9
                    } else {
                        0.1
                    },
                )
            })
            .collect::<BTreeMap<_, _>>();
        let result = build_laya_shortlist(
            &inventory,
            &constraints(),
            WorkflowRole::Mechanical,
            QualityRequirement::default(),
            LocalPreference::LocalPreferred,
            &observed,
            1,
            timestamp(),
        );
        assert_eq!(result.candidates.len(), 1);
        assert_eq!(result.candidates[0].model, "priced-b");
        assert_eq!(result.candidates[0].cost_basis, CostBasis::ObservedTaskCost);
        assert_eq!(result.omitted_candidate_ids.len(), 1);
        assert!(result.fallback_candidate_id.is_none());
    }

    #[test]
    fn observed_costs_are_not_numerically_compared_with_token_price_proxies() {
        let inventory = build(&[
            spec(
                "metered_a",
                "observed-expensive",
                BillingClass::MeteredApi,
                AdapterLocality::Remote,
            ),
            spec(
                "metered_b",
                "proxy-cheap",
                BillingClass::MeteredApi,
                AdapterLocality::Remote,
            ),
        ]);
        let observed = inventory
            .candidates()
            .iter()
            .find(|candidate| candidate.requested_model == "observed-expensive")
            .map(|candidate| (candidate.candidate_id.clone(), 10_000.0))
            .into_iter()
            .collect::<BTreeMap<_, _>>();
        let result = build_laya_shortlist(
            &inventory,
            &constraints(),
            WorkflowRole::Mechanical,
            QualityRequirement::default(),
            LocalPreference::LocalPreferred,
            &observed,
            MAX_LAYA_SHORTLIST,
            timestamp(),
        );
        assert_eq!(result.candidates[0].model, "observed-expensive");
        assert_eq!(result.candidates[0].cost_basis, CostBasis::ObservedTaskCost);
        assert_eq!(
            result.candidates[1].cost_basis,
            CostBasis::InputOutputTokenPriceProxy
        );
        assert!(result.candidates[0]
            .description
            .contains("observed $10000.0000"));
    }

    #[test]
    fn shadow_quality_relaxation_is_explicit_in_result_and_candidate_evidence() {
        let mut local = spec(
            "ollama",
            "qwen3-coder:30b",
            BillingClass::SelfHosted,
            AdapterLocality::Local,
        );
        local.graduated = false;
        let inventory = build(&[local]);
        let result = shortlist(
            &inventory,
            LocalPreference::LocalOnly,
            QualityRequirement {
                require_graduation: false,
                ..QualityRequirement::default()
            },
        );
        assert!(!result.graduation_required);
        assert_eq!(result.candidates.len(), 1);
        assert_eq!(
            result.candidates[0].role_evidence,
            RoleEvidence::KnowledgeBaseOnly
        );
    }
    #[test]
    fn fresh_exact_ollama_show_evidence_flows_through_inventory_into_tool_gated_shortlist() {
        use super::super::recommend::OllamaToolSupportObservation;
        let now = timestamp();
        let mut inputs = InventoryInputs {
            price_snapshot_id: "test-prices".into(),
            roster_version: "test-roster".into(),
            now: Some(now),
            ..InventoryInputs::default()
        };
        inputs.adapters.push(AdapterInput {
            id: "ollama".into(),
            provider_type: ProviderType::Preferred,
            contract: AdapterContract {
                billing: BillingClass::SelfHosted,
                locality: AdapterLocality::Local,
                auth: AdapterAuth::Keyless,
                is_cli: false,
                endpoint: Some("http://localhost:11434".into()),
            },
            configured: true,
            known_models: vec![("qwen2.5:7b".into(), Some(32_000))],
        });
        inputs
            .locally_installed
            .push(("ollama".into(), "qwen2.5:7b".into()));
        inputs.evidence_roles.insert(
            ("ollama".into(), "qwen2.5:7b".into()),
            vec![WorkflowRole::Mechanical.as_str().into()],
        );
        inputs
            .tool_support_observations
            .push(OllamaToolSupportObservation {
                provider_id: "ollama".into(),
                endpoint_ref: "http://localhost:11434".into(),
                requested_model: "qwen2.5:7b".into(),
                source: "ollama_api_show_capabilities".into(),
                observed_at: now,
            });
        let snapshot = super::super::inventory::build_snapshot(inputs, &|_, _| None);
        let shortlist = build_laya_shortlist(
            &snapshot,
            &constraints(),
            WorkflowRole::Mechanical,
            QualityRequirement {
                require_graduation: true,
                min_context_tokens: Some(16_000),
                require_tools: true,
            },
            LocalPreference::LocalOnly,
            &BTreeMap::new(),
            MAX_LAYA_SHORTLIST,
            timestamp(),
        );
        assert_eq!(shortlist.candidates.len(), 1);
        let evidence = shortlist.candidates[0]
            .tool_support_evidence
            .as_ref()
            .unwrap();
        assert_eq!(evidence.source, "ollama_api_show_capabilities");
        assert_eq!(evidence.endpoint_ref, "http://localhost:11434");
        assert_eq!(evidence.requested_model, "qwen2.5:7b");

        // The snapshot remains published and unchanged while time passes. A
        // cached positive at construction must not authorize a later proposal.
        for (decision_at, eligible) in [
            (now - chrono::Duration::seconds(1), false),
            (now + chrono::Duration::minutes(15), true),
            (
                now + chrono::Duration::minutes(15) + chrono::Duration::seconds(1),
                false,
            ),
        ] {
            let later = build_laya_shortlist(
                &snapshot,
                &constraints(),
                WorkflowRole::Mechanical,
                QualityRequirement {
                    require_graduation: true,
                    min_context_tokens: Some(16_000),
                    require_tools: true,
                },
                LocalPreference::LocalOnly,
                &BTreeMap::new(),
                MAX_LAYA_SHORTLIST,
                decision_at,
            );
            assert_eq!(later.candidates.len(), usize::from(eligible));
            if !eligible {
                assert!(later
                    .exclusions
                    .iter()
                    .any(|exclusion| exclusion.reason == "laya_tools_evidence_invalid"));
            }
        }

        // Endpoint mismatch, a model alias, and stale evidence cannot transfer
        // this positive observation to another deployment/candidate.
        for (endpoint, model, age_minutes) in [
            ("http://127.0.0.1:11434", "qwen2.5:7b", 0),
            ("http://localhost:11434", "qwen2.5:7b-instruct", 0),
            ("http://localhost:11434", "qwen2.5:7b", 16),
        ] {
            let mut inputs = InventoryInputs {
                price_snapshot_id: "test-prices".into(),
                roster_version: "test-roster".into(),
                now: Some(now),
                ..InventoryInputs::default()
            };
            inputs.adapters.push(AdapterInput {
                id: "ollama".into(),
                provider_type: ProviderType::Preferred,
                contract: AdapterContract {
                    billing: BillingClass::SelfHosted,
                    locality: AdapterLocality::Local,
                    auth: AdapterAuth::Keyless,
                    is_cli: false,
                    endpoint: Some("http://localhost:11434".into()),
                },
                configured: true,
                known_models: vec![("qwen2.5:7b".into(), Some(32_000))],
            });
            inputs
                .locally_installed
                .push(("ollama".into(), "qwen2.5:7b".into()));
            inputs.evidence_roles.insert(
                ("ollama".into(), "qwen2.5:7b".into()),
                vec![WorkflowRole::Mechanical.as_str().into()],
            );
            inputs
                .tool_support_observations
                .push(OllamaToolSupportObservation {
                    provider_id: "ollama".into(),
                    endpoint_ref: endpoint.into(),
                    requested_model: model.into(),
                    source: "ollama_api_show_capabilities".into(),
                    observed_at: now - chrono::Duration::minutes(age_minutes),
                });
            let snapshot = super::super::inventory::build_snapshot(inputs, &|_, _| None);
            let result = build_laya_shortlist(
                &snapshot,
                &constraints(),
                WorkflowRole::Mechanical,
                QualityRequirement {
                    require_graduation: true,
                    min_context_tokens: Some(16_000),
                    require_tools: true,
                },
                LocalPreference::LocalOnly,
                &BTreeMap::new(),
                MAX_LAYA_SHORTLIST,
                timestamp(),
            );
            assert!(result.candidates.is_empty());
        }
    }
}
