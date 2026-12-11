//! Question builders. Each produces the decision module's real typed
//! `Question` (`Question::choice` / `Question::noul`), using neutral option
//! keys from an [`OptionMap`] so candidate ids and cost never appear as keys.

use super::super::{DecisionError, Question};
use super::mask::MaskOutcome;
use super::{action, OptionMap, SiteId, FALLBACK_ACTION};
use serde::{Deserialize, Serialize};

/// Neutral keys of the binary outcome choice. The assignment is FIXED
/// (`k0` = resolved) and versioned with `QUESTION_VERSION`; model label
/// sensitivity must be validated on our own fixtures before trusting it.
pub const OUTCOME_YES_KEY: &str = "k0";
pub const OUTCOME_NO_KEY: &str = "k1";
pub const PAIRED_KEYS: [&str; 3] = ["improves", "ties", "harms"];

fn describe_action(action_id: &str) -> String {
    if action_id == FALLBACK_ACTION {
        return "Defer to the deterministic rule.".into();
    }
    if let Some(id) = action_id.strip_prefix(action::ATTEMPT_WITH_PREFIX) {
        return format!("Make another attempt using candidate {id}.");
    }
    if let Some(id) = action_id.strip_prefix(action::WORKER_PREFIX) {
        return format!("Assign this node to candidate {id}.");
    }
    if let Some(id) = action_id.strip_prefix(action::REVIEW_WITH_PREFIX) {
        return format!("Run an optional review with candidate {id}.");
    }
    if let Some(width) = action_id.strip_prefix(action::WIDTH_PREFIX) {
        return format!("Run {width} nodes in parallel.");
    }
    match action_id {
        action::STOP_RETAIN_CANDIDATE => "Stop and keep the retained candidate.".into(),
        action::STOP_UNRESOLVED => "Stop and leave the task unresolved.".into(),
        action::CONTINUE_SAME_MODEL => "Continue with the same model and configuration.".into(),
        action::ROUTINE_START => "Start on the routine path.".into(),
        action::EXPLORATION_FIRST => "Explore the codebase first before committing.".into(),
        action::OMIT_REVIEW => "Skip the optional review.".into(),
        other => format!("Take action {other}."),
    }
}

fn site_instructions(site: SiteId) -> &'static str {
    match site {
        SiteId::AttemptNext => {
            "After this attempt, which next step is most likely to end with the task officially resolved?"
        }
        SiteId::DispatchWorker => {
            "Which candidate is the best fit to execute this ready node?"
        }
        SiteId::DispatchOrchestrator => {
            "Which starting branch best fits how well this issue is specified?"
        }
        SiteId::CandidateReview => {
            "Is an optional review worth running for this candidate pool, and with which candidate?"
        }
        SiteId::DagParallelism => "How many ready nodes should run in parallel right now?",
    }
}

/// The per-site action question over the ALLOWED actions only. Returns the
/// option map so the answer's neutral key can be mapped back to an action id.
/// `order_seed` permutes only the presentation order (0 = canonical).
pub fn action_question(
    site: SiteId,
    mask: &MaskOutcome,
    order_seed: u64,
) -> Result<(Question, OptionMap), DecisionError> {
    let map = OptionMap::new(mask.allowed.iter().cloned(), order_seed)
        .map_err(|e| DecisionError::Validation(e.to_string()))?;
    let mut builder =
        Question::choice(format!("{}.action", site.as_str()), site_instructions(site));
    for index in map.presentation_order() {
        builder = builder.option(
            OptionMap::key_at(index),
            describe_action(&map.option_ids[index]),
        );
    }
    Ok((builder.exhaustive().build()?, map))
}

/// Binary outcome as a neutral-key two-option `choice`.
pub fn binary_outcome_choice(site: SiteId, action_id: &str) -> Result<Question, DecisionError> {
    Question::choice(
        format!("{}.outcome.binary.{action_id}", site.as_str()),
        format!(
            "Under this action and the frozen continuation policy, will the task be officially landed and resolved? Action: {}",
            describe_action(action_id)
        ),
    )
    .option(OUTCOME_YES_KEY, "Officially landed and resolved.")
    .option(OUTCOME_NO_KEY, "Not officially landed and resolved.")
    .exhaustive()
    .build()
}

/// The same binary outcome as `noul`. Label-sensitive: do not assume it is
/// calibrated; validate against the neutral-key choice on our fixtures.
pub fn binary_outcome_noul(site: SiteId, action_id: &str) -> Result<Question, DecisionError> {
    Question::noul(
        format!("{}.outcome.noul.{action_id}", site.as_str()),
        format!(
            "Under this action and the frozen continuation policy, will the task be officially landed and resolved? Action: {}",
            describe_action(action_id)
        ),
        "Officially landed and resolved",
        "Not officially landed and resolved",
    )
}

/// Paired outcome versus the deterministic fallback, where paired branches exist.
pub fn paired_outcome_choice(site: SiteId, action_id: &str) -> Result<Question, DecisionError> {
    Question::choice(
        format!("{}.outcome.paired.{action_id}", site.as_str()),
        format!(
            "Compared with the deterministic fallback under the same continuation policy, does this action change the official outcome? Action: {}",
            describe_action(action_id)
        ),
    )
    .option("improves", "Resolved under this action but not under the fallback.")
    .option("ties", "Same official outcome under both.")
    .option("harms", "Resolved under the fallback but not under this action.")
    .exhaustive()
    .build()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Triage {
    WellSpecified,
    Underspecified,
    Uncertain,
}

impl Triage {
    pub const ALL: [Triage; 3] = [
        Triage::WellSpecified,
        Triage::Underspecified,
        Triage::Uncertain,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Triage::WellSpecified => "well_specified",
            Triage::Underspecified => "underspecified",
            Triage::Uncertain => "uncertain",
        }
    }

    pub fn from_key(key: &str) -> Option<Triage> {
        Triage::ALL.into_iter().find(|t| t.key() == key)
    }

    /// The frozen triage-to-branch mapping.
    pub fn branch_action(self) -> &'static str {
        match self {
            Triage::WellSpecified => action::ROUTINE_START,
            Triage::Underspecified => action::EXPLORATION_FIRST,
            Triage::Uncertain => FALLBACK_ACTION,
        }
    }
}

/// Coarse triage question that drives `dispatch.orchestrator.v1`.
pub fn triage_question() -> Result<Question, DecisionError> {
    Question::choice(
        format!("{}.triage", SiteId::DispatchOrchestrator.as_str()),
        "Does the issue state expected versus observed behaviour, give useful reproduction evidence and bound the affected area?",
    )
    .option("well_specified", "Expected and observed behaviour, reproduction and scope are all stated.")
    .option("underspecified", "One or more of behaviour, reproduction or scope is missing.")
    .option("uncertain", "Cannot tell from the issue alone.")
    .exhaustive()
    .build()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BranchTarget {
    /// Eligible orchestrator tier ids, in preference order.
    EligibleTiers(Vec<String>),
    HostOnly,
}

/// Frozen mapping from orchestrator branch to what executes it. Versioned;
/// changing it invalidates comparisons across journal rows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrozenBranchPolicy {
    pub version: String,
    pub routine_start: BranchTarget,
    pub exploration_first: BranchTarget,
    pub fallback: BranchTarget,
}

impl FrozenBranchPolicy {
    pub fn target_for(&self, branch_action_id: &str) -> Option<&BranchTarget> {
        match branch_action_id {
            action::ROUTINE_START => Some(&self.routine_start),
            action::EXPLORATION_FIRST => Some(&self.exploration_first),
            FALLBACK_ACTION => Some(&self.fallback),
            _ => None,
        }
    }
}
