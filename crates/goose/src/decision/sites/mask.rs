//! Pure action masking. Runs BEFORE any prediction so a backend can never
//! propose an action the acceptance and allowance rules forbid:
//! - a hard-filter failure is never landed;
//! - a required retained candidate is never discarded;
//! - no attempt beyond the cap (or beyond the remaining allowance);
//! - an optional reviewer never gets a veto.
//!
//! The deterministic fallback is never masked.

use super::features::{
    AttemptNextFeatures, CandidateReviewFeatures, DagParallelismFeatures,
    DispatchOrchestratorFeatures, DispatchWorkerFeatures, FilterResult, SiteFeatures,
};
use super::{action, ActionConstraint, FALLBACK_ACTION, PARALLELISM_WIDTHS};

/// The acceptance and allowance rules a site must respect. These come from the
/// existing pipeline configuration; this module only reads them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcceptanceRules {
    /// Maximum number of attempts for a task.
    pub attempt_cap: u32,
    /// A retained candidate exists and acceptance requires it be kept.
    pub retained_candidate_required: bool,
    /// Acceptance mandates a review (the reviewer is then not optional).
    pub review_required: bool,
    /// Widest parallelism the policy allows at all.
    pub max_parallel_width: u32,
    /// Per-worker resource needs; 0 disables the corresponding check.
    pub per_worker_memory_mb: u64,
    pub per_worker_disk_mb: u64,
}

impl Default for AcceptanceRules {
    fn default() -> Self {
        Self {
            attempt_cap: 3,
            retained_candidate_required: false,
            review_required: false,
            max_parallel_width: 4,
            per_worker_memory_mb: 0,
            per_worker_disk_mb: 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MaskReason {
    HardFilterFailure,
    NoRetainedCandidate,
    RequiredRetainedCandidate,
    AttemptCapReached,
    BudgetExhausted,
    ContextTooShort,
    MissingTool(String),
    OverBudget,
    NoExplorationBudget,
    ReviewRequired,
    EmptyPool,
    ExceedsReadySet,
    ExceedsPolicyWidth,
    Q4Ineligible,
    ReadWriteConflict,
    ApiLimit,
    CpuHeadroom,
    MemoryHeadroom,
    DiskHeadroom,
}

impl MaskReason {
    pub fn code(&self) -> String {
        match self {
            Self::HardFilterFailure => "hard_filter_failure".into(),
            Self::NoRetainedCandidate => "no_retained_candidate".into(),
            Self::RequiredRetainedCandidate => "required_retained_candidate".into(),
            Self::AttemptCapReached => "attempt_cap_reached".into(),
            Self::BudgetExhausted => "budget_exhausted".into(),
            Self::ContextTooShort => "context_too_short".into(),
            Self::MissingTool(tool) => format!("missing_tool:{tool}"),
            Self::OverBudget => "over_budget".into(),
            Self::NoExplorationBudget => "no_exploration_budget".into(),
            Self::ReviewRequired => "review_required".into(),
            Self::EmptyPool => "empty_pool".into(),
            Self::ExceedsReadySet => "exceeds_ready_set".into(),
            Self::ExceedsPolicyWidth => "exceeds_policy_width".into(),
            Self::Q4Ineligible => "q4_ineligible".into(),
            Self::ReadWriteConflict => "read_write_conflict".into(),
            Self::ApiLimit => "api_limit".into(),
            Self::CpuHeadroom => "cpu_headroom".into(),
            Self::MemoryHeadroom => "memory_headroom".into(),
            Self::DiskHeadroom => "disk_headroom".into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MaskOutcome {
    /// Allowed action ids in enumeration order; always contains `fallback`.
    pub allowed: Vec<String>,
    pub excluded: Vec<ActionConstraint>,
}

impl MaskOutcome {
    fn new() -> Self {
        Self {
            allowed: Vec::new(),
            excluded: Vec::new(),
        }
    }

    fn push(&mut self, action_id: String, reason: Option<MaskReason>) {
        match reason {
            None => self.allowed.push(action_id),
            Some(reason) => self.excluded.push(ActionConstraint {
                action_id,
                reason: reason.code(),
            }),
        }
    }

    fn finish(mut self) -> Self {
        self.allowed.push(FALLBACK_ACTION.to_string());
        self
    }
}

/// Why a candidate with these filter results cannot be landed, if any.
pub fn landing_blocked_reason(filters: &[FilterResult]) -> Option<MaskReason> {
    filters
        .iter()
        .any(|f| f.hard && !f.passed)
        .then_some(MaskReason::HardFilterFailure)
}

pub fn can_land(filters: &[FilterResult]) -> bool {
    landing_blocked_reason(filters).is_none()
}

/// An optional reviewer never holds a veto, whatever a backend predicts. A
/// mandated review is enforced by acceptance, not by this site.
pub fn optional_reviewer_has_veto(_rules: &AcceptanceRules) -> bool {
    false
}

pub fn mask_actions(features: SiteFeatures<'_>, rules: &AcceptanceRules) -> MaskOutcome {
    match features {
        SiteFeatures::AttemptNext(f) => mask_attempt_next(f, rules),
        SiteFeatures::DispatchWorker(f) => mask_dispatch_worker(f),
        SiteFeatures::DispatchOrchestrator(f) => mask_dispatch_orchestrator(f),
        SiteFeatures::CandidateReview(f) => mask_candidate_review(f, rules),
        SiteFeatures::DagParallelism(f) => mask_dag_parallelism(f, rules),
    }
}

fn dedup(ids: &[String]) -> Vec<&String> {
    let mut seen: Vec<&String> = Vec::new();
    for id in ids {
        if !seen.contains(&id) {
            seen.push(id);
        }
    }
    seen
}

fn mask_attempt_next(f: &AttemptNextFeatures, rules: &AcceptanceRules) -> MaskOutcome {
    let mut out = MaskOutcome::new();

    let stop_retain = if f.retained_candidate_ref.is_none() {
        Some(MaskReason::NoRetainedCandidate)
    } else {
        landing_blocked_reason(&f.filter_results)
    };
    out.push(action::STOP_RETAIN_CANDIDATE.to_string(), stop_retain);

    let stop_unresolved = (rules.retained_candidate_required && f.retained_candidate_ref.is_some())
        .then_some(MaskReason::RequiredRetainedCandidate);
    out.push(action::STOP_UNRESOLVED.to_string(), stop_unresolved);

    // Another attempt needs both cap headroom and a remaining allowance.
    let more_attempts = if f.prior_attempt_count >= rules.attempt_cap || f.remaining.attempts == 0 {
        Some(MaskReason::AttemptCapReached)
    } else if f.remaining.cost_usd <= 0.0 || f.remaining.seconds == 0 {
        Some(MaskReason::BudgetExhausted)
    } else {
        None
    };
    out.push(
        action::CONTINUE_SAME_MODEL.to_string(),
        more_attempts.clone(),
    );
    for id in dedup(&f.candidate_ids) {
        out.push(action::attempt_with(id), more_attempts.clone());
    }
    out.finish()
}

fn mask_dispatch_worker(f: &DispatchWorkerFeatures) -> MaskOutcome {
    let mut out = MaskOutcome::new();
    let mut seen: Vec<&str> = Vec::new();
    for c in &f.candidates {
        if seen.contains(&c.candidate_id.as_str()) {
            continue;
        }
        seen.push(c.candidate_id.as_str());
        let reason = if c.max_context_tokens < f.context_tokens_needed {
            Some(MaskReason::ContextTooShort)
        } else if let Some(tool) = f.tool_needs.iter().find(|t| !c.supported_tools.contains(t)) {
            Some(MaskReason::MissingTool(tool.clone()))
        } else if c
            .estimated_cost_usd
            .is_some_and(|cost| cost > f.budget.cost_usd)
        {
            Some(MaskReason::OverBudget)
        } else {
            None
        };
        out.push(action::worker(&c.candidate_id), reason);
    }
    out.finish()
}

fn mask_dispatch_orchestrator(f: &DispatchOrchestratorFeatures) -> MaskOutcome {
    let mut out = MaskOutcome::new();
    out.push(action::ROUTINE_START.to_string(), None);
    let exploration = (f.budget.cost_usd <= 0.0 || f.budget.seconds == 0)
        .then_some(MaskReason::NoExplorationBudget);
    out.push(action::EXPLORATION_FIRST.to_string(), exploration);
    out.finish()
}

fn mask_candidate_review(f: &CandidateReviewFeatures, rules: &AcceptanceRules) -> MaskOutcome {
    let mut out = MaskOutcome::new();
    // Omission is excluded only when acceptance mandates a review. An optional
    // reviewer can never veto: nothing here lets a review block landing.
    let omit = rules.review_required.then_some(MaskReason::ReviewRequired);
    out.push(action::OMIT_REVIEW.to_string(), omit);
    let mut seen: Vec<&str> = Vec::new();
    for c in &f.reviewer_candidates {
        if seen.contains(&c.candidate_id.as_str()) {
            continue;
        }
        seen.push(c.candidate_id.as_str());
        let cost = c.estimated_cost_usd.unwrap_or(f.expected_review_cost_usd);
        let reason = if f.pool_size == 0 {
            Some(MaskReason::EmptyPool)
        } else if cost > f.remaining_budget_usd {
            Some(MaskReason::OverBudget)
        } else {
            None
        };
        out.push(action::review_with(&c.candidate_id), reason);
    }
    out.finish()
}

fn mask_dag_parallelism(f: &DagParallelismFeatures, rules: &AcceptanceRules) -> MaskOutcome {
    let mut out = MaskOutcome::new();
    for width in PARALLELISM_WIDTHS {
        let reason = if width == 1 {
            None
        } else if width > f.ready_antichain_size {
            Some(MaskReason::ExceedsReadySet)
        } else if width > rules.max_parallel_width {
            Some(MaskReason::ExceedsPolicyWidth)
        } else if !f.q4_eligible {
            Some(MaskReason::Q4Ineligible)
        } else if width > f.max_conflict_free_width {
            Some(MaskReason::ReadWriteConflict)
        } else if width > f.api_concurrency_limit {
            Some(MaskReason::ApiLimit)
        } else if f64::from(width) > f.cpu_headroom_cores {
            Some(MaskReason::CpuHeadroom)
        } else if rules.per_worker_memory_mb > 0
            && u64::from(width) * rules.per_worker_memory_mb > f.memory_headroom_mb
        {
            Some(MaskReason::MemoryHeadroom)
        } else if rules.per_worker_disk_mb > 0
            && u64::from(width) * rules.per_worker_disk_mb > f.disk_headroom_mb
        {
            Some(MaskReason::DiskHeadroom)
        } else {
            None
        };
        out.push(action::width(width), reason);
    }
    out.finish()
}
