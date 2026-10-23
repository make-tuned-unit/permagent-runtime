//! Typed decision SITES for shadow routing (schemas only).
//!
//! Defines the five versioned sites, their feature structs, action ids, the
//! typed questions they ask the decision module, the action mask, the common
//! envelope and the shadow contract. Nothing here is wired into a pipeline and
//! nothing here calls a backend: wiring happens after the protected run.
//!
//! Invariants:
//! - Cost is a separate measured/predicted field, never encoded in an action id.
//! - Deterministic fallback distributions are labelled
//!   (`is_fallback_distribution`) and are never stored as backend predictions.
//! - Route on calibrated distributions, never `Answer::confidence`.
//! - Shadow failures never fail or reroute a task (see [`ShadowOutcome`]).

mod envelope;
mod features;
mod mask;
mod option_map;
mod questions;
mod shadow;

#[cfg(test)]
mod tests;

pub use envelope::{
    ActionConstraint, ActionProbability, ContextPin, DecisionCost, DecisionEnvelope,
    TruncationLog,
};
pub use features::{
    AttemptNextFeatures, BaselineStatus, CandidateRecord, CandidateReviewFeatures,
    DagParallelismFeatures, DiffSize, DispatchOrchestratorFeatures, DispatchWorkerFeatures,
    FailureCategory, FilterResult, IssueFeatures, NodeRole, RemainingBudget, ReproducerEvidence,
    ReproducerOrigin, SiteFeatures, TestOutcome, FORBIDDEN_FEATURE_KEYS,
};
pub use mask::{
    can_land, landing_blocked_reason, mask_actions, optional_reviewer_has_veto, AcceptanceRules,
    MaskOutcome, MaskReason,
};
pub use option_map::{OptionMap, OptionMapError};
pub use questions::{
    action_question, binary_outcome_choice, binary_outcome_noul, paired_outcome_choice,
    triage_question, FrozenBranchPolicy, BranchTarget, Triage, OUTCOME_NO_KEY, OUTCOME_YES_KEY,
    PAIRED_KEYS,
};
pub use shadow::{
    verify_shadow_backend, DropPolicy, ShadowBackendError, ShadowConfig, ShadowConfigError,
    ShadowOutcome,
};

use serde::{Deserialize, Serialize};

/// Version of every question builder in this module. Bump on any wording,
/// option-key or option-order change so journal rows stay comparable.
pub const QUESTION_VERSION: &str = "q1";
/// Version of the feature structs and their serialisation.
pub const FEATURE_VERSION: &str = "f1";

/// The deterministic fallback action id, present at every site and never masked.
pub const FALLBACK_ACTION: &str = "fallback";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum SiteId {
    #[serde(rename = "attempt.next.v1")]
    AttemptNext,
    #[serde(rename = "dispatch.worker.v1")]
    DispatchWorker,
    #[serde(rename = "dispatch.orchestrator.v1")]
    DispatchOrchestrator,
    #[serde(rename = "candidate.review.v1")]
    CandidateReview,
    #[serde(rename = "dag.parallelism.v1")]
    DagParallelism,
}

impl SiteId {
    pub const ALL: [SiteId; 5] = [
        SiteId::AttemptNext,
        SiteId::DispatchWorker,
        SiteId::DispatchOrchestrator,
        SiteId::CandidateReview,
        SiteId::DagParallelism,
    ];

    /// The stable site string stored in `decision_journal.site`.
    pub fn as_str(self) -> &'static str {
        match self {
            SiteId::AttemptNext => "attempt.next.v1",
            SiteId::DispatchWorker => "dispatch.worker.v1",
            SiteId::DispatchOrchestrator => "dispatch.orchestrator.v1",
            SiteId::CandidateReview => "candidate.review.v1",
            SiteId::DagParallelism => "dag.parallelism.v1",
        }
    }

    pub fn parse(value: &str) -> Option<SiteId> {
        SiteId::ALL.into_iter().find(|site| site.as_str() == value)
    }
}

// Action ids. Cost is never part of these.
pub mod action {
    pub const STOP_RETAIN_CANDIDATE: &str = "stop_retain_candidate";
    pub const STOP_UNRESOLVED: &str = "stop_unresolved";
    pub const CONTINUE_SAME_MODEL: &str = "continue_same_model";
    pub const ATTEMPT_WITH_PREFIX: &str = "attempt_with:";
    pub const WORKER_PREFIX: &str = "worker:";
    pub const ROUTINE_START: &str = "routine_start";
    pub const EXPLORATION_FIRST: &str = "exploration_first";
    pub const OMIT_REVIEW: &str = "omit_review";
    pub const REVIEW_WITH_PREFIX: &str = "review_with:";
    pub const WIDTH_PREFIX: &str = "width:";

    pub fn attempt_with(candidate_id: &str) -> String {
        format!("{ATTEMPT_WITH_PREFIX}{candidate_id}")
    }
    pub fn worker(candidate_id: &str) -> String {
        format!("{WORKER_PREFIX}{candidate_id}")
    }
    pub fn review_with(candidate_id: &str) -> String {
        format!("{REVIEW_WITH_PREFIX}{candidate_id}")
    }
    pub fn width(width: u32) -> String {
        format!("{WIDTH_PREFIX}{width}")
    }
}

/// Parallelism widths the site may choose between.
pub const PARALLELISM_WIDTHS: [u32; 3] = [1, 2, 4];
