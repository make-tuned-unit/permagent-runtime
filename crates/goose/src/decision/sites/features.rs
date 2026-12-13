//! Feature structs, one per site. Only values observable at the decision
//! instant belong here. `dispatch.orchestrator.v1` in particular must never
//! see a gold patch, hidden tests, the future DAG or future execution results;
//! `FORBIDDEN_FEATURE_KEYS` is enforced by a test over every serialised struct.

use super::super::{DecisionState, StateClass, StateRef};
use super::SiteId;
use serde::{Deserialize, Serialize};

/// Substrings no serialised feature key may contain.
pub const FORBIDDEN_FEATURE_KEYS: [&str; 5] = ["gold", "hidden", "future", "oracle", "solution"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TestOutcome {
    Pass,
    Fail,
    Error,
    NotRun,
}

/// Where a reproducer came from. An issue-derived, validated check is not the
/// same evidence as a model-generated test whose expectation may be wrong.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReproducerOrigin {
    IssueDerivedValidated,
    ModelGenerated,
    Absent,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReproducerEvidence {
    pub origin: ReproducerOrigin,
    /// Result at the seed (pre-change) tree; a real reproducer fails here.
    pub seed_result: TestOutcome,
    /// Result at the current candidate tip.
    pub tip_result: TestOutcome,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BaselineStatus {
    NotRun,
    CollectionFailed,
    Collected,
    Verified,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureCategory {
    None,
    NoPatch,
    FilterFailure,
    TestFailure,
    ToolError,
    CapReached,
    Stalled,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilterResult {
    pub filter_id: String,
    pub passed: bool,
    /// A hard filter failure can never be landed.
    pub hard: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffSize {
    pub files: u32,
    pub lines_added: u32,
    pub lines_removed: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct RemainingBudget {
    pub cost_usd: f64,
    pub seconds: u64,
    pub attempts: u32,
}

/// A candidate model/config as seen by a site. Cost and capability are
/// separate numeric records, never folded into the id.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CandidateRecord {
    pub candidate_id: String,
    pub max_context_tokens: u32,
    pub supported_tools: Vec<String>,
    pub estimated_cost_usd: Option<f64>,
    pub capability_score: Option<f64>,
}

/// Issue-derived signals available before any dispatch.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueFeatures {
    pub expected_behaviour_present: bool,
    pub observed_behaviour_present: bool,
    pub reproduction_details_present: bool,
    pub stated_scope_present: bool,
    /// Fields that could not be determined, by name (missingness is a signal).
    pub missing_fields: Vec<String>,
    pub language: Option<String>,
    pub ecosystem: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AttemptNextFeatures {
    pub prior_attempt_count: u32,
    pub prior_attempt_models: Vec<String>,
    pub diff_size: DiffSize,
    pub candidate_ids: Vec<String>,
    pub filter_results: Vec<FilterResult>,
    pub baseline_status: BaselineStatus,
    pub reproducer: ReproducerEvidence,
    pub failure_category: FailureCategory,
    pub turns: u32,
    pub tool_errors: u32,
    pub repeated_calls: u32,
    pub cap_reached: bool,
    pub stalled: bool,
    pub remaining: RemainingBudget,
    pub retained_candidate_ref: Option<String>,
    pub handoff_refs: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeRole {
    Scout,
    Implementer,
    Tester,
    Reviewer,
    Integrator,
    Other,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DispatchWorkerFeatures {
    pub node_role: NodeRole,
    pub contract_ref: Option<String>,
    pub context_tokens_needed: u32,
    pub issue: IssueFeatures,
    pub reproducer: Option<ReproducerEvidence>,
    pub estimated_scope_files: u32,
    pub dependency_count: u32,
    pub interface_count: u32,
    pub tool_needs: Vec<String>,
    /// References to already-observed scout evidence (never future results).
    pub scout_evidence_refs: Vec<String>,
    pub budget: RemainingBudget,
    pub candidates: Vec<CandidateRecord>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DispatchOrchestratorFeatures {
    pub issue: IssueFeatures,
    pub available_tools: Vec<String>,
    pub budget: RemainingBudget,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CandidateReviewFeatures {
    pub pool_size: u32,
    /// Fraction of candidate pairs that disagree, 0.0..=1.0, when measurable.
    pub pool_disagreement: Option<f64>,
    pub filter_results: Vec<FilterResult>,
    /// Fraction of the change covered by executable verification, 0.0..=1.0.
    pub verification_coverage: f64,
    pub cost_so_far_usd: f64,
    pub expected_review_cost_usd: f64,
    pub remaining_budget_usd: f64,
    pub reviewer_candidates: Vec<CandidateRecord>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DagParallelismFeatures {
    pub ready_antichain_size: u32,
    pub read_write_conflicts: u32,
    /// Largest subset of the ready set with no read/write conflict.
    pub max_conflict_free_width: u32,
    pub contract_test_coverage: f64,
    pub critical_path_len: u32,
    pub mean_task_seconds: Option<f64>,
    pub memory_headroom_mb: u64,
    pub disk_headroom_mb: u64,
    pub cpu_headroom_cores: f64,
    pub api_concurrency_limit: u32,
    pub integration_cost_usd: f64,
    /// Result of the Q4 write-ownership eligibility check.
    pub q4_eligible: bool,
}

/// Borrowed view over any site's features.
#[derive(Clone, Copy, Debug)]
pub enum SiteFeatures<'a> {
    AttemptNext(&'a AttemptNextFeatures),
    DispatchWorker(&'a DispatchWorkerFeatures),
    DispatchOrchestrator(&'a DispatchOrchestratorFeatures),
    CandidateReview(&'a CandidateReviewFeatures),
    DagParallelism(&'a DagParallelismFeatures),
}

impl SiteFeatures<'_> {
    pub fn site(&self) -> SiteId {
        match self {
            Self::AttemptNext(_) => SiteId::AttemptNext,
            Self::DispatchWorker(_) => SiteId::DispatchWorker,
            Self::DispatchOrchestrator(_) => SiteId::DispatchOrchestrator,
            Self::CandidateReview(_) => SiteId::CandidateReview,
            Self::DagParallelism(_) => SiteId::DagParallelism,
        }
    }

    pub fn to_value(&self) -> serde_json::Value {
        let result = match self {
            Self::AttemptNext(f) => serde_json::to_value(f),
            Self::DispatchWorker(f) => serde_json::to_value(f),
            Self::DispatchOrchestrator(f) => serde_json::to_value(f),
            Self::CandidateReview(f) => serde_json::to_value(f),
            Self::DagParallelism(f) => serde_json::to_value(f),
        };
        // Plain data structs always serialise; Null is unreachable in practice.
        result.unwrap_or(serde_json::Value::Null)
    }

    /// Deterministic state text: struct field order, compact JSON.
    pub fn state_text(&self) -> String {
        let text = match self {
            Self::AttemptNext(f) => serde_json::to_string(f),
            Self::DispatchWorker(f) => serde_json::to_string(f),
            Self::DispatchOrchestrator(f) => serde_json::to_string(f),
            Self::CandidateReview(f) => serde_json::to_string(f),
            Self::DagParallelism(f) => serde_json::to_string(f),
        };
        text.unwrap_or_default()
    }

    pub fn state_ref(&self) -> StateRef {
        StateRef::hashed(&self.state_text())
    }

    /// Always `Private`: run state may contain task-derived content, so it
    /// must never reach a non-local backend.
    pub fn decision_state(&self) -> DecisionState {
        DecisionState {
            text: self.state_text(),
            class: StateClass::Private,
        }
    }
}
