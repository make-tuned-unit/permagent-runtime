//! Typed, recording-only contract for model and execution-method decisions.
//!
//! This module does not choose or execute routes. It records what was applied,
//! what a shadow policy proposed, and which decision-time facts were available.

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicySource {
    ExplicitPin,
    DeterministicControl,
    ShadowProposal,
    PromotedLearnedPolicy,
    Unknown,
}

/// Sources that may truthfully describe the applied route. A shadow-only
/// proposal cannot be the source of an action that was actually applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppliedPolicySource {
    ExplicitPin,
    DeterministicControl,
    PromotedLearnedPolicy,
    #[serde(alias = "shadow_proposal")]
    Unknown,
}

impl Default for AppliedPolicySource {
    fn default() -> Self {
        Self::Unknown
    }
}

impl From<AppliedPolicySource> for PolicySource {
    fn from(source: AppliedPolicySource) -> Self {
        match source {
            AppliedPolicySource::ExplicitPin => Self::ExplicitPin,
            AppliedPolicySource::DeterministicControl => Self::DeterministicControl,
            AppliedPolicySource::PromotedLearnedPolicy => Self::PromotedLearnedPolicy,
            AppliedPolicySource::Unknown => Self::Unknown,
        }
    }
}

impl Default for PolicySource {
    fn default() -> Self {
        Self::Unknown
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionMethod {
    DirectTools,
    CodeComposition,
    ValidatedHelper,
}

/// A route for one model step. `None` fields are genuinely unknown; a model
/// route is not a nested tool-call event or a claim about the whole worker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ExecutionAction {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_method: Option<ExecutionMethod>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub reasons: BTreeMap<String, String>,
}

/// Provenance for exactly one selection. On `ExecutionDecision`, the legacy
/// top-level provenance fields describe the applied selection. A proposal
/// carries a separate instance so shadow metadata cannot be mistaken for the
/// policy that actually routed the call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct PolicyProvenance {
    #[serde(default)]
    pub source: PolicySource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inventory_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub helper_hash: Option<String>,
}

/// A proposed action and the policy/snapshots that produced it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DecisionProposal {
    pub action: ExecutionAction,
    #[serde(default)]
    pub provenance: PolicyProvenance,
}

impl<'de> Deserialize<'de> for DecisionProposal {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum ProposalRepr {
            Current {
                action: ExecutionAction,
                #[serde(default)]
                provenance: PolicyProvenance,
            },
            // The first recording-only schema stored the shadow action
            // without its own provenance. Decode it as explicitly unknown.
            Legacy(ExecutionAction),
        }

        match ProposalRepr::deserialize(deserializer)? {
            ProposalRepr::Current { action, provenance } => Ok(Self { action, provenance }),
            ProposalRepr::Legacy(action) => Ok(Self {
                action,
                provenance: PolicyProvenance::default(),
            }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsideredCandidate {
    pub candidate_id: String,
    pub action: ExecutionAction,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExcludedCandidate {
    pub candidate_id: String,
    pub reason: String,
}

/// The top-level policy fields describe the applied selection only. A shadow
/// proposal stores its own provenance. The two actions remain separate, and
/// normalization never copies a proposal into `applied_action`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionDecision {
    pub policy_source: AppliedPolicySource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inventory_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub helper_hash: Option<String>,
    #[serde(default)]
    pub considered_candidates: Vec<ConsideredCandidate>,
    #[serde(default)]
    pub excluded_candidates: Vec<ExcludedCandidate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied_action: Option<ExecutionAction>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shadow_proposal: Option<DecisionProposal>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub reasons: BTreeMap<String, String>,
}

impl ExecutionDecision {
    pub fn applied_provenance(&self) -> PolicyProvenance {
        PolicyProvenance {
            source: self.policy_source.into(),
            version: self.policy_version.clone(),
            inventory_hash: self.inventory_hash.clone(),
            catalog_hash: self.catalog_hash.clone(),
            helper_hash: self.helper_hash.clone(),
        }
    }

    pub fn from_recorded_model(provider: Option<&str>, requested_model: Option<&str>) -> Self {
        let mut decision = Self {
            policy_source: AppliedPolicySource::Unknown,
            policy_version: None,
            inventory_hash: None,
            catalog_hash: None,
            helper_hash: None,
            considered_candidates: Vec::new(),
            excluded_candidates: Vec::new(),
            applied_action: None,
            shadow_proposal: None,
            reasons: BTreeMap::new(),
        };
        decision.finish_unknown_reasons();
        decision.sync_applied_model(provider, requested_model);
        decision
    }

    /// Record the applied goal-dispatch route together with the optional Laya
    /// shadow receipt. The applied route always comes from the dispatcher's
    /// already-resolved provider/model; Laya only contributes a separate
    /// proposal and the candidate evidence it actually received.
    pub fn from_goal_dispatch(
        provider: Option<&str>,
        requested_model: Option<&str>,
        route_source: Option<&str>,
        laya_receipt: Option<&serde_json::Value>,
    ) -> Self {
        let mut decision = Self::from_recorded_model(provider, requested_model);
        decision.policy_source = match route_source {
            Some("configured" | "pack_pin") => AppliedPolicySource::ExplicitPin,
            Some("derived" | "worker_escalation" | "session_fallback" | "session") => {
                AppliedPolicySource::DeterministicControl
            }
            _ => AppliedPolicySource::Unknown,
        };
        if decision.policy_source != AppliedPolicySource::Unknown {
            decision.reasons.remove("policy_source");
        }
        if let Some(applied) = decision.applied_action.as_mut() {
            if let Some(source) = route_source {
                applied.reasons.insert("route_source".into(), source.into());
            } else {
                applied.reasons.insert(
                    "route_source".into(),
                    "route_source_not_exposed_at_goal_dispatch".into(),
                );
            }
            applied.reasons.insert(
                "execution_method".into(),
                "execution_method_not_selected_at_goal_dispatch".into(),
            );
        }

        let Some(receipt) = laya_receipt else {
            decision.reasons.insert(
                "shadow_proposal".into(),
                "laya_shadow_receipt_absent".into(),
            );
            return decision;
        };

        let text = |value: &serde_json::Value, key: &str| {
            value
                .get(key)
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        };
        let json_reason = |value: &serde_json::Value| match value {
            serde_json::Value::String(s) => s.clone(),
            _ => value.to_string(),
        };
        for (receipt_key, reason_key) in [
            ("status", "laya_status"),
            ("input_hash", "laya_input_hash"),
            ("question_hash", "laya_question_hash"),
            ("client_config_hash", "laya_client_config_hash"),
            ("inventory_snapshot_id", "laya_inventory_snapshot_id"),
            ("price_snapshot_id", "laya_price_snapshot_id"),
            ("policy_hash", "laya_policy_hash"),
            ("policy_version", "laya_policy_version"),
            ("context_gate_status", "laya_context_gate_status"),
            ("exclusions_omitted", "laya_exclusions_omitted"),
            ("laya_provenance_status", "laya_provenance_status"),
            ("fallback_provenance", "laya_fallback_provenance"),
            ("graduation_required", "laya_graduation_required"),
            ("required_context_tokens", "laya_required_context_tokens"),
            ("tool_support_required", "laya_tool_support_required"),
        ] {
            if let Some(value) = receipt.get(receipt_key).filter(|v| !v.is_null()) {
                decision
                    .reasons
                    .insert(reason_key.into(), json_reason(value));
            }
        }
        if let Some(labels) = receipt.get("labels").and_then(serde_json::Value::as_array) {
            decision.considered_candidates = labels
                .iter()
                .filter_map(|label| {
                    let candidate_id = text(label, "candidate_id")?;
                    let mut reasons = BTreeMap::new();
                    for key in [
                        "label",
                        "provider_kind",
                        "billing",
                        "locality",
                        "evidence",
                        "cost_basis",
                        "comparison_cost_usd",
                        "tool_support_evidence",
                        "description",
                    ] {
                        if let Some(value) = label.get(key).filter(|v| !v.is_null()) {
                            reasons.insert(key.into(), json_reason(value));
                        }
                    }
                    Some(ConsideredCandidate {
                        candidate_id,
                        action: ExecutionAction {
                            provider: text(label, "provider"),
                            requested_model: text(label, "model"),
                            execution_method: None,
                            reasons,
                        },
                    })
                })
                .collect();
            if !decision.considered_candidates.is_empty() {
                decision.reasons.remove("considered_candidates");
            }
        }
        if let Some(exclusions) = receipt
            .get("exclusions")
            .and_then(serde_json::Value::as_array)
        {
            decision.excluded_candidates = exclusions
                .iter()
                .filter_map(|excluded| {
                    let candidate_id = text(excluded, "candidate_id")?;
                    let reason = match (text(excluded, "reason"), text(excluded, "detail")) {
                        (Some(reason), Some(detail)) => format!("{reason}: {detail}"),
                        (Some(reason), None) => reason,
                        (None, Some(detail)) => detail,
                        (None, None) => "excluded_by_laya_inventory_policy".into(),
                    };
                    Some(ExcludedCandidate {
                        candidate_id,
                        reason,
                    })
                })
                .collect();
        }
        if let Some(omitted) = receipt
            .get("omitted_candidate_ids")
            .and_then(serde_json::Value::as_array)
        {
            decision
                .excluded_candidates
                .extend(omitted.iter().filter_map(|id| {
                    Some(ExcludedCandidate {
                        candidate_id: id.as_str()?.to_owned(),
                        reason: "omitted_from_bounded_laya_shortlist".into(),
                    })
                }));
        }
        if !decision.excluded_candidates.is_empty() {
            decision.reasons.remove("excluded_candidates");
        }
        if let Some(proposal) = receipt.get("proposal").filter(|v| !v.is_null()) {
            let mut reasons = BTreeMap::new();
            for (key, source_key) in [
                ("candidate_id", "candidate_id"),
                ("label", "label"),
                ("answer_confidence", "answer_confidence"),
                ("probabilities", "probabilities"),
                ("inference_model", "inference_model"),
                ("checkpoint", "checkpoint"),
                ("checkpoint_repo", "checkpoint_repo"),
                ("checkpoint_revision", "checkpoint_revision"),
                ("calibration_identity", "calibration_identity"),
                ("routing_reason_hash", "routing_reason_hash"),
                ("abstention_threshold", "abstention_threshold"),
            ] {
                if let Some(value) = proposal.get(source_key).filter(|v| !v.is_null()) {
                    reasons.insert(key.into(), json_reason(value));
                }
            }
            decision.shadow_proposal = Some(DecisionProposal {
                action: ExecutionAction {
                    provider: text(proposal, "provider"),
                    requested_model: text(proposal, "model"),
                    execution_method: None,
                    reasons,
                },
                provenance: PolicyProvenance {
                    source: PolicySource::ShadowProposal,
                    version: text(receipt, "policy_version"),
                    // The receipt's snapshot ID and policy hash are not content
                    // hashes of the inventory, so keep inventory_hash unknown.
                    inventory_hash: None,
                    catalog_hash: None,
                    helper_hash: None,
                },
            });
        } else {
            decision
                .reasons
                .entry("shadow_proposal".into())
                .or_insert_with(|| {
                    text(receipt, "fallback_provenance")
                        .unwrap_or_else(|| "laya_did_not_propose_a_route".into())
                });
        }
        decision
    }

    pub fn finish_unknown_reasons(&mut self) {
        if self.policy_source == AppliedPolicySource::Unknown {
            self.reasons
                .entry("policy_source".into())
                .or_insert_with(|| "policy_source_not_exposed_to_step_journal".into());
        }
        if self.policy_version.is_none() {
            self.reasons
                .entry("policy_version".into())
                .or_insert_with(|| "policy_version_not_exposed_to_step_journal".into());
        }
        if self.inventory_hash.is_none() {
            self.reasons
                .entry("inventory_hash".into())
                .or_insert_with(|| "inventory_snapshot_not_exposed_to_step_journal".into());
        }
        if self.catalog_hash.is_none() {
            self.reasons
                .entry("catalog_hash".into())
                .or_insert_with(|| "catalog_snapshot_not_exposed_to_step_journal".into());
        }
        if self.helper_hash.is_none() {
            self.reasons
                .entry("helper_hash".into())
                .or_insert_with(|| "helper_snapshot_not_exposed_to_step_journal".into());
        }
        if self.considered_candidates.is_empty() {
            self.reasons
                .entry("considered_candidates".into())
                .or_insert_with(|| "candidate_inventory_not_exposed_to_step_journal".into());
        }
        if self.excluded_candidates.is_empty() {
            self.reasons
                .entry("excluded_candidates".into())
                .or_insert_with(|| "candidate_exclusions_not_exposed_to_step_journal".into());
        }
    }

    /// Keep the legacy step action as the authority for which model was
    /// recorded. This also clears stale provider/model values when a builder
    /// calls `with_model_opt(None, None)`.
    pub fn sync_applied_model(&mut self, provider: Option<&str>, requested_model: Option<&str>) {
        let has_model_route = provider.is_some() || requested_model.is_some();
        match self.applied_action.as_mut() {
            Some(applied) => {
                applied.provider = provider.map(str::to_owned);
                applied.requested_model = requested_model.map(str::to_owned);
                if applied.execution_method.is_none() {
                    applied
                        .reasons
                        .entry("execution_method".into())
                        .or_insert_with(|| "execution_method_not_exposed_to_step_journal".into());
                }
            }
            None if has_model_route => {
                let mut applied = ExecutionAction {
                    provider: provider.map(str::to_owned),
                    requested_model: requested_model.map(str::to_owned),
                    ..ExecutionAction::default()
                };
                applied.reasons.insert(
                    "execution_method".into(),
                    "execution_method_not_exposed_to_step_journal".into(),
                );
                self.applied_action = Some(applied);
            }
            None => {}
        }
        let clear_unknown_action = !has_model_route
            && self
                .applied_action
                .as_ref()
                .is_some_and(|applied| applied.execution_method.is_none());
        if clear_unknown_action {
            self.applied_action = None;
        }
    }
}

/// Facts required before an execution method can enter automatic selection.
/// Unknown (`None`) is treated as unmet.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ExecutionPrerequisites {
    pub guarded_runtime: Option<bool>,
    pub termination_enforced: Option<bool>,
    pub capabilities_enforced: Option<bool>,
    pub helper_independently_validated: Option<bool>,
    pub helper_hash: Option<String>,
}

/// Return an exclusion reason for automatic routing, or `None` when the
/// method's known prerequisites are explicitly satisfied. This is validation
/// only; callers still need to apply permissions, budgets and policy.
pub fn automatic_exclusion_reason(
    method: ExecutionMethod,
    prerequisites: &ExecutionPrerequisites,
) -> Option<&'static str> {
    if method == ExecutionMethod::DirectTools {
        return None;
    }
    if prerequisites.guarded_runtime != Some(true) {
        return Some("guarded_runtime_not_verified");
    }
    if prerequisites.termination_enforced != Some(true) {
        return Some("termination_enforcement_not_verified");
    }
    if prerequisites.capabilities_enforced != Some(true) {
        return Some("capability_enforcement_not_verified");
    }
    if method == ExecutionMethod::ValidatedHelper {
        if prerequisites
            .helper_hash
            .as_deref()
            .is_none_or(str::is_empty)
        {
            return Some("immutable_helper_hash_missing");
        }
        if prerequisites.helper_independently_validated != Some(true) {
            return Some("independent_helper_validation_not_verified");
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_tools_need_no_code_runtime_prerequisites() {
        assert_eq!(
            automatic_exclusion_reason(
                ExecutionMethod::DirectTools,
                &ExecutionPrerequisites::default()
            ),
            None
        );
    }

    #[test]
    fn code_composition_requires_guarded_killable_capability_checked_runtime() {
        let missing = ExecutionPrerequisites::default();
        assert_eq!(
            automatic_exclusion_reason(ExecutionMethod::CodeComposition, &missing),
            Some("guarded_runtime_not_verified")
        );
        let runtime_only = ExecutionPrerequisites {
            guarded_runtime: Some(true),
            termination_enforced: Some(true),
            ..ExecutionPrerequisites::default()
        };
        assert_eq!(
            automatic_exclusion_reason(ExecutionMethod::CodeComposition, &runtime_only),
            Some("capability_enforcement_not_verified")
        );
        let ready = ExecutionPrerequisites {
            guarded_runtime: Some(true),
            termination_enforced: Some(true),
            capabilities_enforced: Some(true),
            ..ExecutionPrerequisites::default()
        };
        assert_eq!(
            automatic_exclusion_reason(ExecutionMethod::CodeComposition, &ready),
            None
        );
    }

    #[test]
    fn reusable_helper_requires_immutable_identity_and_independent_validation() {
        let runtime_ready = ExecutionPrerequisites {
            guarded_runtime: Some(true),
            termination_enforced: Some(true),
            capabilities_enforced: Some(true),
            ..ExecutionPrerequisites::default()
        };
        assert_eq!(
            automatic_exclusion_reason(ExecutionMethod::ValidatedHelper, &runtime_ready),
            Some("immutable_helper_hash_missing")
        );
        let identified = ExecutionPrerequisites {
            helper_hash: Some("sha256:immutable".into()),
            ..runtime_ready.clone()
        };
        assert_eq!(
            automatic_exclusion_reason(ExecutionMethod::ValidatedHelper, &identified),
            Some("independent_helper_validation_not_verified")
        );
        let validated = ExecutionPrerequisites {
            helper_independently_validated: Some(true),
            ..identified
        };
        assert_eq!(
            automatic_exclusion_reason(ExecutionMethod::ValidatedHelper, &validated),
            None
        );
    }

    #[test]
    fn legacy_shadow_action_decodes_with_unknown_provenance() {
        let json = r#"{"provider":"p","requested_model":"m"}"#;
        let proposal: DecisionProposal = serde_json::from_str(json).unwrap();
        assert_eq!(proposal.action.provider.as_deref(), Some("p"));
        assert_eq!(proposal.provenance.source, PolicySource::Unknown);
        assert!(proposal.provenance.version.is_none());
        assert!(proposal.provenance.inventory_hash.is_none());
    }

    #[test]
    fn applied_and_shadow_actions_keep_independent_policy_provenance() {
        let mut decision = ExecutionDecision::from_recorded_model(Some("applied"), Some("model-a"));
        decision.policy_source = AppliedPolicySource::DeterministicControl;
        decision.policy_version = Some("control-v3".into());
        decision.inventory_hash = Some("inventory-applied".into());
        decision.shadow_proposal = Some(DecisionProposal {
            action: ExecutionAction {
                provider: Some("shadow".into()),
                requested_model: Some("model-b".into()),
                ..ExecutionAction::default()
            },
            provenance: PolicyProvenance {
                source: PolicySource::ShadowProposal,
                version: Some("shadow-v9".into()),
                inventory_hash: Some("inventory-shadow".into()),
                catalog_hash: Some("catalog-shadow".into()),
                helper_hash: Some("helper-shadow".into()),
            },
        });

        let value = serde_json::to_value(&decision).unwrap();
        assert_eq!(value["policy_source"], "deterministic_control");
        assert_eq!(value["policy_version"], "control-v3");
        assert_eq!(value["inventory_hash"], "inventory-applied");
        assert_eq!(value["shadow_proposal"]["action"]["provider"], "shadow");
        assert_eq!(
            value["shadow_proposal"]["provenance"]["source"],
            "shadow_proposal"
        );
        assert_eq!(
            value["shadow_proposal"]["provenance"]["version"],
            "shadow-v9"
        );
        assert_eq!(
            value["shadow_proposal"]["provenance"]["inventory_hash"],
            "inventory-shadow"
        );
        assert_eq!(
            value["shadow_proposal"]["provenance"]["catalog_hash"],
            "catalog-shadow"
        );
        assert_eq!(
            value["shadow_proposal"]["provenance"]["helper_hash"],
            "helper-shadow"
        );

        let decoded: ExecutionDecision = serde_json::from_value(value).unwrap();
        assert_eq!(
            decoded.applied_provenance().source,
            PolicySource::DeterministicControl
        );
        assert_eq!(
            decoded.shadow_proposal.unwrap().provenance.source,
            PolicySource::ShadowProposal
        );
    }

    #[test]
    fn legacy_applied_shadow_source_decodes_as_unknown() {
        let json = r#"{"policy_source":"shadow_proposal"}"#;
        let decoded: ExecutionDecision = serde_json::from_str(json).unwrap();
        assert_eq!(decoded.policy_source, AppliedPolicySource::Unknown);
        assert_eq!(decoded.applied_provenance().source, PolicySource::Unknown);
        assert_eq!(
            serde_json::to_value(decoded).unwrap()["policy_source"],
            "unknown"
        );
    }
}
