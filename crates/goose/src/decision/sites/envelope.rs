use super::{OptionMap, SiteId, FEATURE_VERSION, QUESTION_VERSION};
use chrono::{SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// A masked-out action and the machine-readable reason it was excluded.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionConstraint {
    pub action_id: String,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ActionProbability {
    pub action_id: String,
    pub probability: f64,
}

/// Measured or predicted cost, always separate from the action space.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DecisionCost {
    pub measured_usd: Option<f64>,
    pub predicted_usd: Option<f64>,
}

/// Pinned tokenizer and context settings used to render the question.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextPin {
    pub tokenizer_id: String,
    pub max_context_tokens: u32,
    /// Free-form but pinned description of how over-long state is truncated.
    pub truncation_policy: String,
}

/// Logged whenever state was truncated before the backend saw it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TruncationLog {
    pub original_chars: u64,
    pub kept_chars: u64,
}

/// Common envelope recorded for every decision at every site. The envelope
/// carries references and ids only, never state text.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DecisionEnvelope {
    pub decision_id: String,
    pub site: SiteId,
    pub question_version: String,
    pub feature_version: String,
    pub task_id: String,
    pub run_id: String,
    pub goal_id: Option<String>,
    pub node_id: Option<String>,
    pub attempt: u32,
    /// RFC 3339, millisecond precision.
    pub decided_at: String,
    /// Immutable hash of the rendered state (see `StateRef::hashed`).
    pub state_ref: String,
    pub candidate_set_version: String,
    pub inventory_snapshot_id: Option<String>,
    pub price_snapshot_id: Option<String>,
    /// Actions removed by the mask, with reasons.
    pub action_constraints: Vec<ActionConstraint>,
    pub acting_policy_version: String,
    pub acting_action_id: String,
    /// Calibrated per-action distribution from the backend (shadow), if any.
    pub shadow_distribution: Option<Vec<ActionProbability>>,
    /// True when `shadow_distribution` came from the deterministic rule, not a
    /// backend. Such a distribution is never a model prediction.
    pub is_fallback_distribution: bool,
    pub abstained: Option<String>,
    pub fallback_reason: Option<String>,
    pub backend_checkpoint: Option<String>,
    pub calibration_version: Option<String>,
    /// Backend name as journaled (for example the configured provider label).
    pub backend: String,
    pub latency_ms: Option<i64>,
    pub cost: DecisionCost,
    pub context_pin: Option<ContextPin>,
    pub truncation: Option<TruncationLog>,
    /// Option-key to action-id mapping used to build the question.
    pub action_mapping: Option<OptionMap>,
    /// Reference to the later landed/resolved outcome, filled after the fact.
    pub outcome_ref: Option<String>,
    /// Whether this decision drove the pipeline. Shadow decisions are false.
    pub acted: bool,
}

impl DecisionEnvelope {
    /// A fresh shadow envelope (`acted = false`) with a new unique decision id.
    pub fn new_shadow(
        site: SiteId,
        task_id: impl Into<String>,
        run_id: impl Into<String>,
        attempt: u32,
        state_ref: impl Into<String>,
        acting_policy_version: impl Into<String>,
        acting_action_id: impl Into<String>,
    ) -> Self {
        Self {
            decision_id: Uuid::now_v7().to_string(),
            site,
            question_version: QUESTION_VERSION.to_string(),
            feature_version: FEATURE_VERSION.to_string(),
            task_id: task_id.into(),
            run_id: run_id.into(),
            goal_id: None,
            node_id: None,
            attempt,
            decided_at: Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
            state_ref: state_ref.into(),
            candidate_set_version: String::new(),
            inventory_snapshot_id: None,
            price_snapshot_id: None,
            action_constraints: Vec::new(),
            acting_policy_version: acting_policy_version.into(),
            acting_action_id: acting_action_id.into(),
            shadow_distribution: None,
            is_fallback_distribution: false,
            abstained: None,
            fallback_reason: None,
            backend_checkpoint: None,
            calibration_version: None,
            backend: String::new(),
            latency_ms: None,
            cost: DecisionCost::default(),
            context_pin: None,
            truncation: None,
            action_mapping: None,
            outcome_ref: None,
            acted: false,
        }
    }

    /// Attach a distribution. `from_fallback = true` labels it as the
    /// deterministic rule's, so it is never mistaken for a prediction.
    pub fn with_distribution(
        mut self,
        distribution: Vec<ActionProbability>,
        from_fallback: bool,
    ) -> Self {
        self.shadow_distribution = Some(distribution);
        self.is_fallback_distribution = from_fallback;
        self
    }
}
