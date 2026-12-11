//! G1 / G1b: the per-step outcome journal (schema version 2).
//!
//! A per-step router can only learn from step-level outcomes, and none were
//! kept: `cost_ledger` rows carry provider, model and cost but not which STEP
//! of a goal made the call or how that step ended. This appends JSON lines to
//! `<state root>/logs/step_journal.jsonl` (same directory as
//! `shell_calls.jsonl` and `llm_request.*.jsonl`, not rotated).
//!
//! # Lifecycle (G1b)
//!
//! A step that has a start hook writes a `start` line when it begins and an
//! `end` line when it finishes, linked by `step_id`; a `start` with no `end`
//! is a step that never completed. A site with no start hook writes one
//! `end_only` line. Every line carries `schema_version`, `seq` (monotonic per
//! run, in file order), the goal/node attempt counters and the DAG lineage
//! the goal card offers (`null` plus `lineage_reason` otherwise).
//!
//! # Namespaces
//!
//! - `features`: what was known BEFORE the step acted, captured at the
//!   decision boundary (the `start` line), never derived from the final card.
//! - `action`: role, provider, requested model, pipeline mode, sampling.
//! - `outcome`: what happened. `behavior` (what the step did: a diff, a turn
//!   cap, an approval, ...) is NOT a correctness label; `correctness` is
//!   `null` in the live journal and filled only by the eval join, under
//!   `labels.*` (`rejudge::write_step_report`).
//!
//! Unknown is `null` plus a sibling `<field>_reason` string, never 0 or
//! false.
//!
//! # Cost provenance
//!
//! Each physical provider call belongs to exactly ONE leaf step: the ledger
//! row carries `step_id` (`cost_ledger.step_id`), stamped at write time from
//! the step in scope ([`CURRENT_STEP`], else the worker session a step is
//! bound to by [`attempt_started`]). A leaf step's `cost_usd` and `calls` are
//! the sum over its own `ledger_call_ids`; a parent step (`Coordinate`)
//! reports `inclusive_cost_usd` and never rebills its children. Workflow step
//! and physical call purpose stay orthogonal: `CallPurpose` is not used for
//! step attribution.
//!
//! Recording only. Nothing here changes routing; a failed write is a warning
//! and a `drops`/`errors` count in the receipt line, never an error for the
//! caller; only headless harness runs (receipts active) record, like
//! `developer::shell_call_log`. The journal holds ids, enums, numbers, hashes
//! and strings of at most [`MAX_DETAIL_CHARS`] characters - never prompt
//! text, replies, or secrets.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::paths::Paths;
use crate::cost_router::execution_plan::ExecutionDecision;

pub const LOG_FILE: &str = "step_journal.jsonl";

/// The record layout version. 1 was the flat G1 line; 2 adds identity,
/// lifecycle and the features/action/outcome namespaces.
pub const SCHEMA_VERSION: u32 = 2;

/// Version of the decision-time feature extraction ([`features_from_card_meta`]).
/// Bump it when a feature's meaning or derivation changes.
pub const FEATURE_RECIPE_VERSION: u32 = 1;

/// Longest `outcome.behavior_detail` kept, in characters.
pub const MAX_DETAIL_CHARS: usize = 200;

/// The kind of step a line describes. Add a variant when a new site is clear
/// rather than reusing `Other`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepType {
    Scout,
    Reproduce,
    Plan,
    Edit,
    TestSelect,
    ExecutionCheck,
    Review,
    Score,
    Escalate,
    Coordinate,
    /// G5b-1: a sealed decision-boundary checkpoint (default-off capture;
    /// never written unless `PERMAGENT_CHECKPOINT_CAPTURE` is on).
    Checkpoint,
    Other,
}

impl StepType {
    pub fn as_str(self) -> &'static str {
        match self {
            StepType::Scout => "scout",
            StepType::Reproduce => "reproduce",
            StepType::Plan => "plan",
            StepType::Edit => "edit",
            StepType::TestSelect => "test_select",
            StepType::ExecutionCheck => "execution_check",
            StepType::Review => "review",
            StepType::Score => "score",
            StepType::Escalate => "escalate",
            StepType::Coordinate => "coordinate",
            StepType::Checkpoint => "checkpoint",
            StepType::Other => "other",
        }
    }
}

/// What a step did (`outcome.behavior`). One flat vocabulary; each step type
/// uses its own subset. These are BEHAVIOUR labels: a reviewer approval, a
/// produced diff or an escalation firing is not evidence the step was right.
///
/// - Reproduce: `validated_pass | validated_fail | not_validated | absent`
///   (the values `routing_shadow` already uses for `reproducer`).
/// - Edit: `worker_finished | turn_cap | stalled | cancelled | error`
///   (`candidate_diff | no_candidate_diff` are reserved for a site that knows
///   the diff; the attempt-end site does not).
/// - ExecutionCheck: `pass | fail | unverified`.
/// - Review / Score: `approve | request_changes | uncertain | no_verdict`.
/// - Escalate: `triggered | not_triggered`.
/// - Coordinate: `dispatched | landed | parked`.
/// - Checkpoint: `captured`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepOutcome {
    ValidatedPass,
    ValidatedFail,
    NotValidated,
    Absent,
    CandidateDiff,
    NoCandidateDiff,
    WorkerFinished,
    TurnCap,
    Stalled,
    Cancelled,
    Error,
    Pass,
    Fail,
    Unverified,
    Approve,
    RequestChanges,
    Uncertain,
    NoVerdict,
    Triggered,
    NotTriggered,
    Dispatched,
    Landed,
    Parked,
    Captured,
}

/// Which line of a step's lifecycle a record is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepEvent {
    /// The step began (`features` and `action` as decided).
    Start,
    /// The step finished, linked to its `start` by `step_id`.
    End,
    /// A site with no start hook: one line, no start, `features` unknown.
    EndOnly,
}

/// How a step ended, as the harness knows it. `crashed` is never written
/// live (a crash writes nothing); the eval join infers it from a `start` with
/// no `end`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    Completed,
    Cancelled,
    Crashed,
    Unknown,
}

/// Where a step's `cost_usd` came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CostSource {
    /// Summed from ledger rows whose tokens the provider reported.
    Ledger,
    /// Summed from ledger rows where any row's tokens were estimated.
    Estimated,
    /// No attributed ledger rows (or the ledger could not be read). Never
    /// "free".
    #[default]
    Unknown,
}

/// A paired comparison against the counterfactual arm. Filled by the paired
/// analysis (G5b); always `null` in the live journal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PairedOutcome {
    Win,
    Tie,
    Loss,
}

fn default_reason(map: &mut BTreeMap<String, String>, field: &str, reason: &str) {
    map.entry(format!("{field}_reason"))
        .or_insert_with(|| reason.to_string());
}

/// What was known before the step acted. Compact and non-secret; every
/// unknown field is `null` with a sibling `<field>_reason`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StepFeatures {
    pub feature_recipe_version: u32,
    /// When the snapshot was taken (the decision boundary).
    pub captured_at: String,
    pub ecosystem: Option<String>,
    pub task_text_chars: Option<usize>,
    pub issue_has_runnable_snippet: Option<bool>,
    pub likely_files: Option<usize>,
    /// `ok` / `unverified`, or `null` when no baseline was recorded.
    pub baseline_status: Option<String>,
    pub baseline_failing: Option<usize>,
    /// `validated_pass | validated_fail | not_validated | absent`, as the card
    /// stood at the decision (an earlier attempt's tip result is legitimately
    /// known; the escalated worker and this step's own result are not).
    pub reproducer_status_at_decision: Option<String>,
    pub prior_attempts: Option<u32>,
    pub input_context_tokens: Option<u64>,
    pub remaining_budget_usd: Option<f64>,
    pub remaining_attempts: Option<u32>,
    pub remaining_wall_secs: Option<u64>,
    /// Hash of the goal card's metadata snapshot (no text kept).
    pub state_hash: Option<String>,
    /// `<field>_reason` strings for every unknown field above.
    #[serde(flatten)]
    pub reasons: BTreeMap<String, String>,
}

impl StepFeatures {
    /// Fill a `<field>_reason` for each unknown field that has none.
    fn finish_reasons(&mut self) {
        const WHY: &str = "not_available_at_decision";
        let r = &mut self.reasons;
        if self.ecosystem.is_none() {
            default_reason(r, "ecosystem", WHY);
        }
        if self.task_text_chars.is_none() {
            default_reason(r, "task_text_chars", WHY);
        }
        if self.issue_has_runnable_snippet.is_none() {
            default_reason(r, "issue_has_runnable_snippet", WHY);
        }
        if self.likely_files.is_none() {
            default_reason(r, "likely_files", WHY);
        }
        if self.baseline_status.is_none() {
            default_reason(r, "baseline_status", WHY);
        }
        if self.baseline_failing.is_none() {
            default_reason(r, "baseline_failing", WHY);
        }
        if self.reproducer_status_at_decision.is_none() {
            default_reason(r, "reproducer_status_at_decision", WHY);
        }
        if self.prior_attempts.is_none() {
            default_reason(r, "prior_attempts", WHY);
        }
        if self.input_context_tokens.is_none() {
            default_reason(r, "input_context_tokens", "not_measured_at_dispatch");
        }
        if self.remaining_budget_usd.is_none() {
            default_reason(r, "remaining_budget_usd", "not_exposed_to_the_journal");
        }
        if self.remaining_attempts.is_none() {
            default_reason(r, "remaining_attempts", "not_exposed_to_the_journal");
        }
        if self.remaining_wall_secs.is_none() {
            default_reason(r, "remaining_wall_secs", "not_exposed_to_the_journal");
        }
        if self.state_hash.is_none() {
            default_reason(r, "state_hash", WHY);
        }
    }
}

/// Pure: the decision-time features of a goal card, from its metadata AS IT
/// STANDS NOW. Call it at the decision boundary (before the worker starts),
/// never on the final card: `routing_shadow::record_from_meta` derives from
/// the final card and can include the tip reproducer result and the escalated
/// worker, which are not known at dispatch. Contains no card text.
pub fn features_from_card_meta(meta: &Value, captured_at: &str) -> StepFeatures {
    use super::baseline_tests::{BaselineStatus, BaselineTests};
    use super::developer::issue_observable::IssueReproducerRecord;
    use super::reproduce_step::GENERATED_REPRODUCER_CARD_KEY;

    let mut f = StepFeatures {
        feature_recipe_version: FEATURE_RECIPE_VERSION,
        captured_at: captured_at.to_string(),
        ecosystem: None,
        task_text_chars: None,
        issue_has_runnable_snippet: None,
        likely_files: None,
        baseline_status: None,
        baseline_failing: None,
        reproducer_status_at_decision: None,
        prior_attempts: None,
        input_context_tokens: None,
        remaining_budget_usd: None,
        remaining_attempts: None,
        remaining_wall_secs: None,
        state_hash: Some(state_hash(meta)),
        reasons: BTreeMap::new(),
    };
    match super::orchestrator::goal_task_contract_text(meta) {
        Some(text) => {
            f.task_text_chars = Some(text.chars().count());
            f.issue_has_runnable_snippet = Some(
                !super::developer::issue_observable::extract_issue_observable(&text)
                    .reproducers
                    .is_empty(),
            );
            f.likely_files = Some(super::goal_engine::likely_files_from(&[], &text).len());
        }
        None => {
            default_reason(
                &mut f.reasons,
                "task_text_chars",
                "no_task_contract_on_card",
            );
            default_reason(
                &mut f.reasons,
                "issue_has_runnable_snippet",
                "no_task_contract_on_card",
            );
            default_reason(&mut f.reasons, "likely_files", "no_task_contract_on_card");
        }
    }
    match BaselineTests::from_card_metadata(meta) {
        Some(baseline) => {
            f.ecosystem = super::ecosystem_pick::check_command_ecosystem(&baseline.command)
                .map(|e| e.slug().to_string());
            if f.ecosystem.is_none() {
                default_reason(
                    &mut f.reasons,
                    "ecosystem",
                    "baseline_command_not_recognised",
                );
            }
            f.baseline_status = Some(
                match baseline.status {
                    BaselineStatus::Verified => "ok",
                    BaselineStatus::Unverified => "unverified",
                }
                .to_string(),
            );
            f.baseline_failing = Some(baseline.failing_ids.len());
        }
        None => {
            default_reason(&mut f.reasons, "ecosystem", "no_baseline_recorded");
            default_reason(&mut f.reasons, "baseline_status", "no_baseline_recorded");
            default_reason(&mut f.reasons, "baseline_failing", "no_baseline_recorded");
        }
    }
    f.reproducer_status_at_decision = Some(
        match meta.get(GENERATED_REPRODUCER_CARD_KEY) {
            None | Some(Value::Null) => "absent",
            Some(v) => match serde_json::from_value::<IssueReproducerRecord>(v.clone()) {
                Ok(r) => super::routing_shadow::reproducer_label(&r),
                Err(_) => "not_validated",
            },
        }
        .to_string(),
    );
    let ends = meta
        .get("attempt_ends")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    f.prior_attempts = Some(
        meta.get("attempt_count")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            .max(ends as u64)
            .min(u32::MAX as u64) as u32,
    );
    f.finish_reasons();
    f
}

fn state_hash(meta: &Value) -> String {
    use sha2::{Digest, Sha256};
    let text = serde_json::to_string(meta).unwrap_or_default();
    let digest = Sha256::digest(text.as_bytes());
    hex::encode(&digest[..16])
}

/// What the step did and with what configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StepAction {
    /// Which role chose the model (`orchestrate`, `edit`, `review`,
    /// `reproducer`, `worker_escalation`, ...), when the site knows.
    pub role: Option<String>,
    pub provider: Option<String>,
    pub requested_model: Option<String>,
    /// `PipelineMode::as_str()`, filled when the record is written.
    pub pipeline_mode: String,
    pub temperature_sent: Option<f64>,
    pub reasoning_settings: Option<String>,
    #[serde(flatten)]
    pub reasons: BTreeMap<String, String>,
}

impl StepAction {
    fn empty() -> Self {
        Self {
            role: None,
            provider: None,
            requested_model: None,
            pipeline_mode: String::new(),
            temperature_sent: None,
            reasoning_settings: None,
            reasons: BTreeMap::new(),
        }
    }
}

/// The eval's label for what a step's outcome was worth. `null` in the live
/// journal; the eval join puts these under `labels.*` of the joined row.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Correctness {
    pub label_resolved: Option<bool>,
    pub candidate_judged_correct: Option<bool>,
    pub step_contract_result: Option<String>,
}

/// What happened.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StepOutcomeBlock {
    /// What the step did. `null` on a `start` line.
    pub behavior: Option<StepOutcome>,
    pub behavior_detail: Option<String>,
    /// A reviewer score, when the step produced one.
    pub score: Option<f64>,
    /// Always `null` live; see [`Correctness`].
    pub correctness: Option<Correctness>,
    /// `ended_at - started_at`, never a sum of overlapping child durations.
    pub wall_ms: Option<u64>,
    /// Leaf steps: the sum over `ledger_call_ids`. `null` for a parent step
    /// (see `inclusive_cost_usd`) and when nothing is attributed.
    pub cost_usd: Option<f64>,
    pub cost_source: CostSource,
    /// True when any summed row's tokens were estimated; `null` when unknown.
    pub cost_estimated: Option<bool>,
    /// Leaf steps: provider calls (ledger rows) attributed to this step.
    pub calls: Option<u32>,
    /// The exact `cost_ledger.call_id`s this step owns (each call belongs to
    /// one leaf step).
    pub ledger_call_ids: Vec<String>,
    /// Parent steps only: the whole subtree's ledger total.
    pub inclusive_cost_usd: Option<f64>,
    pub inclusive_calls: Option<u32>,
    /// The model the provider reported having served (the ledger row's
    /// `model`), when any call was attributed.
    pub served_model: Option<String>,
    pub endpoint_host: Option<String>,
    /// `<pricing source>:<fetched_at or newest upstream row date>` of the
    /// canonical registry the cost was priced from.
    pub price_version: Option<String>,
    #[serde(flatten)]
    pub reasons: BTreeMap<String, String>,
}

impl StepOutcomeBlock {
    fn empty() -> Self {
        Self {
            behavior: None,
            behavior_detail: None,
            score: None,
            correctness: None,
            wall_ms: None,
            cost_usd: None,
            cost_source: CostSource::Unknown,
            cost_estimated: None,
            calls: None,
            ledger_call_ids: Vec::new(),
            inclusive_cost_usd: None,
            inclusive_calls: None,
            served_model: None,
            endpoint_host: None,
            price_version: None,
            reasons: BTreeMap::new(),
        }
    }
}

/// Env var names (vendor-neutral, names only) the eval sets to say which
/// experiment cell a run belongs to.
pub const EXPERIMENT_ENV_PREFIX: &str = "PERMAGENT_EXPERIMENT_";

/// Which experiment cell the run belongs to, read from
/// `PERMAGENT_EXPERIMENT_{LABEL,ARM,BLOCK,REPETITION,TASK_ORDER_SEED,
/// PROVIDER_RNG_SEED,DATASET_SPLIT}`. Unset is `null` plus a reason.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Experiment {
    pub label: Option<String>,
    pub arm: Option<String>,
    pub block: Option<String>,
    pub repetition: Option<u64>,
    pub task_order_seed: Option<String>,
    pub provider_rng_seed: Option<String>,
    pub dataset_split: Option<String>,
    #[serde(flatten)]
    pub reasons: BTreeMap<String, String>,
}

impl Experiment {
    /// Pure: read each field through `get` (the process environment in
    /// production, a map in tests). Blank values count as unset.
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Self {
        let read = |suffix: &str| {
            get(&format!("{EXPERIMENT_ENV_PREFIX}{suffix}"))
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        let mut e = Experiment {
            label: read("LABEL"),
            arm: read("ARM"),
            block: read("BLOCK"),
            repetition: read("REPETITION").and_then(|v| v.parse().ok()),
            task_order_seed: read("TASK_ORDER_SEED"),
            provider_rng_seed: read("PROVIDER_RNG_SEED"),
            dataset_split: read("DATASET_SPLIT"),
            reasons: BTreeMap::new(),
        };
        const UNSET: &str = "env_not_set_by_the_eval";
        if e.label.is_none() {
            default_reason(&mut e.reasons, "label", UNSET);
        }
        if e.arm.is_none() {
            default_reason(&mut e.reasons, "arm", UNSET);
        }
        if e.block.is_none() {
            default_reason(&mut e.reasons, "block", UNSET);
        }
        if e.repetition.is_none() {
            default_reason(&mut e.reasons, "repetition", UNSET);
        }
        if e.task_order_seed.is_none() {
            default_reason(&mut e.reasons, "task_order_seed", UNSET);
        }
        if e.provider_rng_seed.is_none() {
            default_reason(&mut e.reasons, "provider_rng_seed", UNSET);
        }
        if e.dataset_split.is_none() {
            default_reason(&mut e.reasons, "dataset_split", UNSET);
        }
        e
    }

    fn from_env() -> Self {
        Self::from_lookup(|key| std::env::var(key).ok())
    }
}

/// An action the behaviour policy did not take, and why.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExcludedAction {
    pub id: String,
    pub reason: String,
}

/// Counterfactual identity. Selection is deterministic today, so the chosen
/// action has probability 1 and there is no evidence about the others.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Counterfactual {
    /// `null` until G5b.
    pub counterfactual_group_id: Option<String>,
    pub considered_actions: Vec<String>,
    pub excluded_actions: Vec<ExcludedAction>,
    pub acting_action_id: Option<String>,
    pub selection_probability: Option<f64>,
    pub policy_version: Option<String>,
    /// G5b: the content-addressed checkpoint this record belongs to (a
    /// captured prefix) or was branched from (a resumed run). Absent from the
    /// line unless a checkpoint run set it, so a default run's journal is
    /// byte-identical to before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_id: Option<String>,
    /// G5b: the branch a resumed run executes (`stop`, `continue_same`,
    /// `continue_with:<provider>/<model>`, `fallback`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_id: Option<String>,
    /// G5b: 1 for every enumerated scheduled legal branch (scheduling order
    /// is not action-selection randomness; see the reviewed design, 5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_inclusion_probability: Option<f64>,
    /// G5b: the checkpoint's cohort inclusion probability (1 for failure and
    /// uncertainty, 1/3 for a seeded success audit).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cohort_inclusion_probability: Option<f64>,
    #[serde(flatten)]
    pub reasons: BTreeMap<String, String>,
}

/// One line of the journal. Build with [`StepRecord::new`] (an `end_only`
/// line) or [`StepRecord::new_start`] and set the fields the site knows;
/// [`record`], [`begin`] and [`end`] fill identity, counters, `seq`, run id,
/// pipeline mode, experiment and price version.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StepRecord {
    pub schema_version: u32,
    pub event: StepEvent,
    /// Monotonic per run, in file order. 0 until written.
    pub seq: u64,
    pub recorded_at: String,
    pub run_id: String,
    /// Unique per step attempt; links a `start` to its `end`.
    pub step_id: String,
    pub step: StepType,
    pub session_id: Option<String>,
    pub goal_id: Option<String>,
    pub task_id: Option<String>,
    /// 1-based, per goal: the edit attempt this step belongs to. 0 until
    /// assigned.
    pub goal_attempt: u32,
    /// 1-based, per (goal, step type): how many times this step ran for the
    /// goal. 0 until assigned.
    pub node_attempt: u32,
    pub dag_id: Option<String>,
    pub node_id: Option<String>,
    pub parent_node_id: Option<String>,
    /// Why `dag_id` / `parent_node_id` are null, when they are.
    pub lineage_reason: Option<String>,
    pub started_at: Option<String>,
    pub ended_at: Option<String>,
    /// Why `started_at` / `ended_at` is null, when it is.
    pub timing_reason: Option<String>,
    /// `null` on a `start` line.
    pub status: Option<StepStatus>,
    /// `null` until a durable policy-decision ID is available. The typed
    /// execution decision below is recorded independently when known.
    pub decision_id: Option<String>,
    pub candidate_ids: Vec<String>,
    /// Decision-time state; only on a `start` line (an `end` points at it).
    pub features: Option<StepFeatures>,
    pub features_reason: Option<String>,
    pub action: StepAction,
    /// Typed routing/execution context. Absent on older journal lines and on
    /// steps without a recorded model selection or route decision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_decision: Option<ExecutionDecision>,
    pub outcome: StepOutcomeBlock,
    pub experiment: Experiment,
    pub counterfactual: Counterfactual,
    /// `null` until G5b.
    pub paired_outcome: Option<PairedOutcome>,
}

impl StepRecord {
    fn blank(step: StepType, event: StepEvent) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            event,
            seq: 0,
            recorded_at: chrono::Utc::now().to_rfc3339(),
            run_id: String::new(),
            step_id: uuid::Uuid::new_v4().to_string(),
            step,
            session_id: None,
            goal_id: None,
            task_id: None,
            goal_attempt: 0,
            node_attempt: 0,
            dag_id: None,
            node_id: None,
            parent_node_id: None,
            lineage_reason: None,
            started_at: None,
            ended_at: None,
            timing_reason: None,
            status: None,
            decision_id: None,
            candidate_ids: Vec::new(),
            features: None,
            features_reason: None,
            action: StepAction::empty(),
            execution_decision: None,
            outcome: StepOutcomeBlock::empty(),
            experiment: Experiment::default(),
            counterfactual: Counterfactual::default(),
            paired_outcome: None,
        }
    }

    /// An `end_only` line: a site with no start hook, one terminal record.
    pub fn new(step: StepType, behavior: StepOutcome) -> Self {
        let mut record = Self::blank(step, StepEvent::EndOnly);
        record.outcome.behavior = Some(behavior);
        record
    }

    /// The `start` line of a step that will be closed by [`end`].
    pub fn new_start(step: StepType) -> Self {
        Self::blank(step, StepEvent::Start)
    }

    pub fn with_goal(mut self, goal_id: &str) -> Self {
        self.goal_id = Some(goal_id.to_string());
        self.node_id = Some(goal_id.to_string());
        self
    }

    /// Goal identity, lineage and decision-time features from the goal card's
    /// metadata as it stands at the decision boundary.
    pub fn with_card_snapshot(mut self, card_id: &str, meta: &Value) -> Self {
        self = self.with_goal(card_id);
        let mut why: Vec<&str> = Vec::new();
        self.dag_id = ["dag_id", "roadmap_id"]
            .iter()
            .find_map(|key| meta.get(*key).and_then(Value::as_str))
            .map(str::to_string);
        if self.dag_id.is_none() {
            why.push("no_dag_id_on_goal_card");
        }
        let deps: Vec<&str> = meta
            .get("depends_on")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        match deps.as_slice() {
            [only] => self.parent_node_id = Some((*only).to_string()),
            [] => why.push("root_goal_no_dependencies"),
            _ => why.push("multiple_dependencies"),
        }
        if !why.is_empty() {
            self.lineage_reason = Some(why.join(";"));
        }
        self.features = Some(features_from_card_meta(
            meta,
            &chrono::Utc::now().to_rfc3339(),
        ));
        self
    }

    pub fn with_session(mut self, session_id: Option<&str>) -> Self {
        self.session_id = session_id.map(str::to_string);
        self
    }

    pub fn with_role(mut self, role: &str) -> Self {
        self.action.role = Some(role.to_string());
        self
    }

    pub fn with_model(mut self, provider: &str, requested_model: &str) -> Self {
        self.action.provider = Some(provider.to_string());
        self.action.requested_model = Some(requested_model.to_string());
        self
    }

    /// [`Self::with_model`] for a site that may know only part of it.
    pub fn with_model_opt(mut self, provider: Option<&str>, model: Option<&str>) -> Self {
        self.action.provider = provider.map(str::to_string);
        self.action.requested_model = model.map(str::to_string);
        self
    }

    pub fn with_execution_decision(mut self, decision: ExecutionDecision) -> Self {
        self.execution_decision = Some(decision);
        self
    }

    /// Attach the actual route resolved for a goal attempt and the optional
    /// separate Laya shadow receipt. Candidate and proposal facts are copied
    /// only from that receipt; shadow data never replaces the applied action.
    pub fn with_goal_dispatch_decision(
        mut self,
        provider: Option<&str>,
        requested_model: Option<&str>,
        route_source: Option<&str>,
        laya_receipt: Option<&serde_json::Value>,
    ) -> Self {
        let decision = ExecutionDecision::from_goal_dispatch(
            provider,
            requested_model,
            route_source,
            laya_receipt,
        );
        self.candidate_ids = decision
            .considered_candidates
            .iter()
            .map(|candidate| candidate.candidate_id.clone())
            .collect();
        self.execution_decision = Some(decision);
        self
    }

    pub fn with_served_model(mut self, served_model: Option<&str>) -> Self {
        self.outcome.served_model = served_model
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        self
    }

    pub fn with_detail(mut self, detail: &str) -> Self {
        self.outcome.behavior_detail = clamp_detail(detail);
        self
    }

    pub fn with_score(mut self, score: Option<f64>) -> Self {
        self.outcome.score = score;
        self
    }

    pub fn with_wall(mut self, wall_ms: u64) -> Self {
        self.outcome.wall_ms = Some(wall_ms);
        self
    }
}

/// `detail` cut to [`MAX_DETAIL_CHARS`] characters; `None` when blank.
pub fn clamp_detail(detail: &str) -> Option<String> {
    let trimmed = detail.trim();
    (!trimmed.is_empty()).then(|| trimmed.chars().take(MAX_DETAIL_CHARS).collect())
}

// -- timing ------------------------------------------------------------------

/// A step's start: a monotonic clock for `wall_ms` and the wall-clock stamp
/// the ledger's `ts` is compared against.
#[derive(Debug, Clone)]
pub struct StepClock {
    started: Instant,
    since: String,
}

impl StepClock {
    pub fn start() -> Self {
        Self {
            started: Instant::now(),
            since: chrono::Utc::now().to_rfc3339(),
        }
    }

    pub fn wall_ms(&self) -> u64 {
        self.started.elapsed().as_millis().min(u64::MAX as u128) as u64
    }

    /// RFC3339 start, for the ledger's `ts >= ?` filter.
    pub fn since(&self) -> &str {
        &self.since
    }
}

/// Milliseconds between two RFC3339 stamps; `None` when either fails to parse.
pub fn span_ms(first: Option<&str>, last: Option<&str>) -> Option<u64> {
    let first = chrono::DateTime::parse_from_rfc3339(first?).ok()?;
    let last = chrono::DateTime::parse_from_rfc3339(last?).ok()?;
    Some((last - first).num_milliseconds().max(0) as u64)
}

// -- process-wide run state ----------------------------------------------------

#[derive(Default)]
struct RunState {
    run_id: Option<String>,
    /// Edit attempts that began, per goal: the journal's `goal_attempt`.
    goal_attempts: HashMap<String, u32>,
    /// Steps of each type that began or were recorded, per goal:
    /// `node_attempt`.
    node_attempts: HashMap<(String, StepType), u32>,
    /// Worker session id -> the open `Edit` step of its attempt.
    attempt_handles: HashMap<String, StepHandle>,
    /// `Coordinate` lines already written, so a run summary built twice does
    /// not journal a goal twice.
    coordinated: HashSet<String>,
}

static RUN: LazyLock<Mutex<RunState>> = LazyLock::new(|| Mutex::new(RunState::default()));

fn run_state() -> std::sync::MutexGuard<'static, RunState> {
    RUN.lock().unwrap_or_else(|e| e.into_inner())
}

/// Ledger session id -> the open step whose calls that session makes (a
/// worker attempt's own session). Read at ledger-write time.
static SESSION_STEPS: LazyLock<Mutex<HashMap<String, String>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn session_steps() -> std::sync::MutexGuard<'static, HashMap<String, String>> {
    SESSION_STEPS.lock().unwrap_or_else(|e| e.into_inner())
}

tokio::task_local! {
    /// The step whose future is running: set by [`StepHandle::scope`] around a
    /// step's calls so the ledger write (in the same task) can stamp the row.
    static CURRENT_STEP: String;
}

/// Run `fut` with `step_id` as the current step (the ledger stamps rows
/// written inside it). [`StepHandle::scope`] is the usual entry; this one
/// takes a bare id.
pub async fn in_step_id<F: std::future::Future>(step_id: &str, fut: F) -> F::Output {
    CURRENT_STEP.scope(step_id.to_string(), fut).await
}

/// The step a ledger row written now, for `session_id`, belongs to: the step
/// in scope in this task, else the open step bound to that session
/// ([`attempt_started`]), else `None` (the row is unattributed and shows up
/// as `calls_without_step` in the eval join).
pub fn current_step_id_for_session(session_id: &str) -> Option<String> {
    if let Ok(id) = CURRENT_STEP.try_with(|id| id.clone()) {
        return Some(id);
    }
    session_steps().get(session_id).cloned()
}

fn assign_attempts(goal_id: Option<&str>, step: StepType) -> (u32, u32) {
    let goal = goal_id.unwrap_or("").to_string();
    let mut state = run_state();
    let goal_count = state.goal_attempts.entry(goal.clone()).or_insert(0);
    if step == StepType::Edit {
        *goal_count += 1;
    }
    let goal_attempt = (*goal_count).max(1);
    let node_count = state.node_attempts.entry((goal, step)).or_insert(0);
    *node_count += 1;
    (goal_attempt, *node_count)
}

fn current_run_id() -> String {
    run_state()
        .run_id
        .get_or_insert_with(|| uuid::Uuid::new_v4().to_string())
        .clone()
}

// -- the ledger ----------------------------------------------------------------

/// Which `cost_ledger` rows belong to a step. Unset fields do not filter.
#[derive(Debug, Clone, Default)]
pub struct LedgerFilter<'a> {
    pub session_id: Option<&'a str>,
    pub goal_id: Option<&'a str>,
    /// A `CallPurpose::as_str()` value.
    pub purpose: Option<&'a str>,
    /// RFC3339: rows at or after this `ts`.
    pub since: Option<&'a str>,
    /// `cost_ledger.step_id`: exactly the calls one leaf step made.
    pub step_id: Option<&'a str>,
}

/// What the matching ledger rows add up to.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LedgerSlice {
    pub cost_usd: f64,
    pub calls: u32,
    pub estimated: bool,
    pub task_id: Option<String>,
    pub goal_id: Option<String>,
    pub provider: Option<String>,
    pub served_model: Option<String>,
    pub first_ts: Option<String>,
    pub last_ts: Option<String>,
    /// The matching rows' `call_id`s, oldest first.
    pub call_ids: Vec<String>,
}

const LEDGER_WHERE: &str = "(? IS NULL OR session_id = ?) AND (? IS NULL OR goal_id = ?) \
     AND (? IS NULL OR call_purpose = ?) AND (? IS NULL OR ts >= ?) \
     AND (? IS NULL OR step_id = ?)";

macro_rules! bind_filter {
    ($query:expr, $s:expr, $g:expr, $p:expr, $t:expr, $st:expr) => {
        $query
            .bind(&$s)
            .bind(&$s)
            .bind(&$g)
            .bind(&$g)
            .bind(&$p)
            .bind(&$p)
            .bind(&$t)
            .bind(&$t)
            .bind(&$st)
            .bind(&$st)
    };
}

/// Sum the ledger rows `filter` selects. `None` when the run is not a
/// headless harness run or the ledger cannot be read; never an error.
pub async fn ledger_slice(filter: &LedgerFilter<'_>) -> Option<LedgerSlice> {
    if !crate::receipts::is_active() {
        return None;
    }
    let pool = crate::session::SessionManager::instance()
        .pool_clone()
        .await
        .ok()?;
    let s = filter.session_id.map(str::to_string);
    let g = filter.goal_id.map(str::to_string);
    let p = filter.purpose.map(str::to_string);
    let t = filter.since.map(str::to_string);
    let st = filter.step_id.map(str::to_string);

    let totals_sql = format!(
        "SELECT CAST(COALESCE(SUM(cost_usd), 0.0) AS REAL), COUNT(*), \
         COALESCE(MAX(is_estimated), 0), MAX(task_id), MAX(goal_id), MIN(ts), MAX(ts) \
         FROM cost_ledger WHERE {LEDGER_WHERE}"
    );
    #[allow(clippy::type_complexity)]
    let totals: (
        f64,
        i64,
        i64,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    ) = bind_filter!(
        sqlx::query_as(sqlx::AssertSqlSafe(totals_sql.clone())),
        s,
        g,
        p,
        t,
        st
    )
    .fetch_one(&pool)
    .await
    .ok()?;

    let latest_sql = format!(
        "SELECT provider, model FROM cost_ledger WHERE {LEDGER_WHERE} \
         ORDER BY ts DESC LIMIT 1"
    );
    let latest: Option<(Option<String>, Option<String>)> = bind_filter!(
        sqlx::query_as(sqlx::AssertSqlSafe(latest_sql.clone())),
        s,
        g,
        p,
        t,
        st
    )
    .fetch_optional(&pool)
    .await
    .ok()
    .flatten();
    let (provider, served_model) = latest.unwrap_or((None, None));

    let ids_sql =
        format!("SELECT call_id FROM cost_ledger WHERE {LEDGER_WHERE} ORDER BY ts, call_id");
    let ids: Vec<(String,)> = bind_filter!(
        sqlx::query_as(sqlx::AssertSqlSafe(ids_sql.clone())),
        s,
        g,
        p,
        t,
        st
    )
    .fetch_all(&pool)
    .await
    .ok()?;

    Some(LedgerSlice {
        cost_usd: totals.0,
        calls: totals.1.max(0) as u32,
        estimated: totals.2 != 0,
        task_id: totals.3,
        goal_id: totals.4,
        provider,
        served_model,
        first_ts: totals.5,
        last_ts: totals.6,
        call_ids: ids.into_iter().map(|(id,)| id).collect(),
    })
}

fn cost_source_of(estimated: bool) -> CostSource {
    if estimated {
        CostSource::Estimated
    } else {
        CostSource::Ledger
    }
}

/// Leaf step: cost and calls are the sum over the step's OWN ledger rows
/// (`slice`, selected by `step_id`). `None` (ledger unreadable) and an empty
/// slice are both unknown cost, never zero.
fn apply_leaf_slice(record: &mut StepRecord, slice: Option<LedgerSlice>) {
    let out = &mut record.outcome;
    match slice {
        Some(slice) if slice.calls > 0 => {
            out.cost_usd = Some(slice.cost_usd);
            out.calls = Some(slice.calls);
            out.cost_source = cost_source_of(slice.estimated);
            out.cost_estimated = Some(slice.estimated);
            out.ledger_call_ids = slice.call_ids;
            if out.served_model.is_none() {
                out.served_model = slice.served_model;
            }
            if record.task_id.is_none() {
                record.task_id = slice.task_id;
            }
            if record.goal_id.is_none() {
                record.goal_id = slice.goal_id;
            }
            if record.action.provider.is_none() {
                record.action.provider = slice.provider;
            }
        }
        Some(_) => {
            out.calls = Some(0);
            out.cost_source = CostSource::Unknown;
            out.reasons.insert(
                "cost_usd_reason".into(),
                "no_ledger_rows_attributed_to_step".into(),
            );
        }
        None => {
            out.cost_source = CostSource::Unknown;
            out.reasons
                .insert("cost_usd_reason".into(), "ledger_unavailable".into());
        }
    }
}

/// Parent step: report the subtree total as `inclusive_cost_usd`; the leaf
/// `cost_usd`/`calls`/`ledger_call_ids` stay empty so adding steps never
/// bills a call twice. `slice` is the goal's whole ledger.
fn apply_inclusive_slice(record: &mut StepRecord, slice: LedgerSlice) {
    let out = &mut record.outcome;
    out.inclusive_cost_usd = Some(slice.cost_usd);
    out.inclusive_calls = Some(slice.calls);
    out.cost_source = cost_source_of(slice.estimated);
    out.cost_estimated = Some(slice.estimated);
    out.reasons.insert(
        "cost_usd_reason".into(),
        "parent_step_see_inclusive_cost_usd".into(),
    );
    out.reasons.insert(
        "calls_reason".into(),
        "parent_step_see_inclusive_calls".into(),
    );
    if record.task_id.is_none() {
        record.task_id = slice.task_id;
    }
    if record.goal_id.is_none() {
        record.goal_id = slice.goal_id;
    }
}

// -- lifecycle -------------------------------------------------------------------

/// An open step: [`begin`] returns it, [`end`] closes it. Cheap to clone.
#[derive(Debug, Clone)]
pub struct StepHandle {
    step_id: String,
    /// False when the run is not a headless harness run: nothing is written.
    active: bool,
    clock: StepClock,
    start: StepRecord,
}

impl StepHandle {
    pub fn step_id(&self) -> &str {
        &self.step_id
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn wall_ms(&self) -> u64 {
        self.clock.wall_ms()
    }

    /// Run `fut` with this step as the current one: every ledger row written
    /// inside it (in this task) is stamped with `step_id`. A step's model
    /// calls must be awaited inside it; a call spawned onto another task is
    /// not attributed.
    pub async fn scope<F: std::future::Future>(&self, fut: F) -> F::Output {
        if self.active {
            CURRENT_STEP.scope(self.step_id.clone(), fut).await
        } else {
            fut.await
        }
    }
}

/// Pure but for the attempt counters: the handle of a step that begins now.
fn start_handle(mut start: StepRecord, active: bool) -> StepHandle {
    start.event = StepEvent::Start;
    let (goal_attempt, node_attempt) = assign_attempts(start.goal_id.as_deref(), start.step);
    start.goal_attempt = goal_attempt;
    start.node_attempt = node_attempt;
    let clock = StepClock::start();
    start.started_at = Some(clock.since().to_string());
    start.recorded_at = clock.since().to_string();
    StepHandle {
        step_id: start.step_id.clone(),
        active,
        clock,
        start,
    }
}

/// A step begins: write its `start` line (features and action as decided now)
/// and return the handle [`end`] closes. Writes nothing outside headless
/// harness runs.
pub fn begin(start: StepRecord) -> StepHandle {
    let active = crate::receipts::is_active();
    let handle = start_handle(start, active);
    if active {
        let mut line = handle.start.clone();
        finalize(&mut line);
        emit(line);
    }
    handle
}

fn status_for(behavior: Option<StepOutcome>) -> StepStatus {
    match behavior {
        Some(StepOutcome::Cancelled) => StepStatus::Cancelled,
        _ => StepStatus::Completed,
    }
}

/// Pure: the `end` line for `handle`, from the site's `record` (its
/// behaviour, detail, score, served model...) and the step's own ledger
/// `slice`. Identity, lineage, attempts, goal and action come from the start;
/// `wall_ms` is `ended_at - started_at`.
fn end_record(
    handle: &StepHandle,
    mut record: StepRecord,
    slice: Option<LedgerSlice>,
) -> StepRecord {
    let start = &handle.start;
    record.event = StepEvent::End;
    record.step_id = handle.step_id.clone();
    record.step = start.step;
    record.goal_attempt = start.goal_attempt;
    record.node_attempt = start.node_attempt;
    record.started_at = start.started_at.clone();
    record.ended_at = Some(chrono::Utc::now().to_rfc3339());
    record.outcome.wall_ms = Some(handle.wall_ms());
    record.status = Some(status_for(record.outcome.behavior));
    if record.goal_id.is_none() {
        record.goal_id = start.goal_id.clone();
    }
    if record.session_id.is_none() {
        record.session_id = start.session_id.clone();
    }
    if record.task_id.is_none() {
        record.task_id = start.task_id.clone();
    }
    record.node_id = record.node_id.or_else(|| start.node_id.clone());
    record.dag_id = record.dag_id.or_else(|| start.dag_id.clone());
    record.parent_node_id = record
        .parent_node_id
        .or_else(|| start.parent_node_id.clone());
    record.lineage_reason = record
        .lineage_reason
        .or_else(|| start.lineage_reason.clone());
    record.decision_id = record.decision_id.or_else(|| start.decision_id.clone());
    if record.candidate_ids.is_empty() {
        record.candidate_ids = start.candidate_ids.clone();
    }
    if record.action.role.is_none() {
        record.action.role = start.action.role.clone();
    }
    if record.action.provider.is_none() {
        record.action.provider = start.action.provider.clone();
    }
    if record.action.requested_model.is_none() {
        record.action.requested_model = start.action.requested_model.clone();
    }
    record.features = None;
    record.features_reason = Some("captured_on_the_start_record".into());
    apply_leaf_slice(&mut record, slice);
    record
}

/// A step ends: sum its own ledger rows by `step_id`, write its `end` line.
/// A handle from an inactive run writes nothing.
pub async fn end(handle: &StepHandle, record: StepRecord) {
    if !handle.active {
        return;
    }
    let slice = ledger_slice(&LedgerFilter {
        step_id: Some(handle.step_id()),
        ..Default::default()
    })
    .await;
    let mut line = end_record(handle, record, slice);
    finalize(&mut line);
    emit(line);
}

/// A worker attempt was just dispatched under `session_id`: open its `Edit`
/// step from `start` (built with [`StepRecord::new_start`] and the card
/// snapshot) and bind the worker session to it, so the ledger rows the worker
/// writes carry the step's id.
pub fn attempt_started(session_id: &str, start: StepRecord) {
    let handle = begin(start);
    if !handle.active {
        return;
    }
    session_steps().insert(session_id.to_string(), handle.step_id.clone());
    run_state()
        .attempt_handles
        .insert(session_id.to_string(), handle);
}

/// The open `Edit` step [`attempt_started`] left for `session_id`, taken
/// once; the session is no longer bound to it.
pub fn take_attempt_handle(session_id: &str) -> Option<StepHandle> {
    session_steps().remove(session_id);
    run_state().attempt_handles.remove(session_id)
}

// -- the journal ---------------------------------------------------------------

struct Summary {
    /// Terminal (`end` / `end_only`) lines written, per step type.
    steps: Mutex<BTreeMap<&'static str, u64>>,
    /// Lines written (every event).
    writes: AtomicU64,
    /// Records that never reached the file.
    drops: AtomicU64,
    /// Write or render failures.
    errors: AtomicU64,
}

impl Summary {
    const fn new() -> Self {
        Self {
            steps: Mutex::new(BTreeMap::new()),
            writes: AtomicU64::new(0),
            drops: AtomicU64::new(0),
            errors: AtomicU64::new(0),
        }
    }

    fn wrote(&self, step: StepType, terminal: bool) {
        self.writes.fetch_add(1, Ordering::Relaxed);
        if terminal {
            let mut steps = self.steps.lock().unwrap_or_else(|e| e.into_inner());
            *steps.entry(step.as_str()).or_insert(0) += 1;
        }
    }

    /// A record was lost to a render or I/O failure.
    fn failed(&self) {
        self.drops.fetch_add(1, Ordering::Relaxed);
        self.errors.fetch_add(1, Ordering::Relaxed);
    }

    fn reset(&self) {
        self.steps.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.writes.store(0, Ordering::Relaxed);
        self.drops.store(0, Ordering::Relaxed);
        self.errors.store(0, Ordering::Relaxed);
    }

    fn receipt_line(&self) -> String {
        let steps = self.steps.lock().unwrap_or_else(|e| e.into_inner());
        let parts: Vec<String> = steps.iter().map(|(k, v)| format!("{k}:{v}")).collect();
        format!(
            "receipt step_journal n={} drops={} errors={} steps={{{}}}",
            self.writes.load(Ordering::Relaxed),
            self.drops.load(Ordering::Relaxed),
            self.errors.load(Ordering::Relaxed),
            parts.join(",")
        )
    }
}

static SUMMARY: Summary = Summary::new();
static WRITE_LOCK: Mutex<()> = Mutex::new(());
static SEQ: AtomicU64 = AtomicU64::new(0);

pub fn log_path() -> PathBuf {
    Paths::in_state_dir("logs").join(LOG_FILE)
}

/// Pure: the record as one line of JSON, or the serialisation error.
pub fn try_render_line(record: &StepRecord) -> Result<String, serde_json::Error> {
    serde_json::to_string(record)
}

/// Pure: the record as one line of JSON (no trailing newline); empty when it
/// cannot be serialised.
pub fn render_line(record: &StepRecord) -> String {
    try_render_line(record).unwrap_or_default()
}

/// Append one line, unlocked: the caller holds [`WRITE_LOCK`].
fn write_line(path: &Path, record: &StepRecord) -> std::io::Result<()> {
    let line = try_render_line(record).map_err(std::io::Error::other)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    writeln!(file, "{line}")
}

/// Append one line to `path`; a failure is logged and swallowed. Returns
/// whether the line was written.
pub fn append_line_at(path: &Path, record: &StepRecord) -> bool {
    let _guard = WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    match write_line(path, record) {
        Ok(()) => true,
        Err(e) => {
            tracing::warn!(
                target: "permagentd::brain",
                "step_journal: could not append {}: {e}",
                path.display()
            );
            false
        }
    }
}

/// Assign `seq` and append under one lock, so file order is `seq` order, and
/// count the write, or the drop and error, in `summary`.
fn emit_to(path: &Path, mut record: StepRecord, summary: &Summary) -> bool {
    let _guard = WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    record.seq = SEQ.fetch_add(1, Ordering::Relaxed) + 1;
    match write_line(path, &record) {
        Ok(()) => {
            summary.wrote(record.step, record.event != StepEvent::Start);
            true
        }
        Err(e) => {
            tracing::warn!(
                target: "permagentd::brain",
                "step_journal: could not append {}: {e}",
                path.display()
            );
            summary.failed();
            false
        }
    }
}

fn emit(record: StepRecord) {
    emit_to(&log_path(), record, &SUMMARY);
}

/// `<pricing source>:<fetched_at | newest upstream row date>` of the price
/// table in use, or `None` when none is loaded.
fn price_version() -> Option<String> {
    let status = crate::providers::canonical::pricing_status()?;
    let stamp = status
        .fetched_at
        .clone()
        .or_else(|| status.newest_last_updated.clone())?;
    Some(format!("{}:{stamp}", status.source.as_str()))
}

/// Pure: fill the fields every line shares and the unknown-with-reason
/// defaults. `run_id`, `pipeline_mode`, `experiment` and `price_version` are
/// injected so tests need no process state.
fn normalize(
    record: &mut StepRecord,
    run_id: &str,
    pipeline_mode: &str,
    experiment: Experiment,
    price_version: Option<String>,
) {
    record.schema_version = SCHEMA_VERSION;
    record.run_id = run_id.to_string();
    record.action.pipeline_mode = pipeline_mode.to_string();
    record.experiment = experiment;
    if record.execution_decision.is_some()
        || record.action.provider.is_some()
        || record.action.requested_model.is_some()
    {
        let mut decision = record.execution_decision.take().unwrap_or_else(|| {
            ExecutionDecision::from_recorded_model(
                record.action.provider.as_deref(),
                record.action.requested_model.as_deref(),
            )
        });
        decision.sync_applied_model(
            record.action.provider.as_deref(),
            record.action.requested_model.as_deref(),
        );
        decision.finish_unknown_reasons();
        record.execution_decision = Some(decision);
    }
    if record.node_id.is_none() {
        record.node_id = record.goal_id.clone();
    }
    if record.dag_id.is_none() || record.parent_node_id.is_none() {
        record
            .lineage_reason
            .get_or_insert_with(|| "goal_card_not_loaded_at_this_site".into());
    }
    match record.event {
        StepEvent::EndOnly => {
            record.ended_at = Some(record.recorded_at.clone());
            record.timing_reason = Some("end_only_site_has_no_start_hook".into());
            record.status = Some(status_for(record.outcome.behavior));
            if record.features.is_none() && record.features_reason.is_none() {
                record.features_reason = Some("end_only_site_no_decision_time_snapshot".into());
            }
            if record.outcome.cost_source == CostSource::Unknown
                && record.outcome.inclusive_cost_usd.is_none()
            {
                record
                    .outcome
                    .reasons
                    .entry("cost_usd_reason".into())
                    .or_insert_with(|| "no_model_call_attributed_to_this_step".into());
            }
        }
        StepEvent::Start => {
            if record.features.is_none() && record.features_reason.is_none() {
                record.features_reason = Some("card_not_in_scope_at_this_site".into());
            }
        }
        StepEvent::End => {}
    }
    // Sampling and endpoint identity are not exposed to the journal yet.
    if record.action.temperature_sent.is_none() {
        default_reason(
            &mut record.action.reasons,
            "temperature_sent",
            "not_exposed_to_the_journal",
        );
    }
    if record.action.reasoning_settings.is_none() {
        default_reason(
            &mut record.action.reasons,
            "reasoning_settings",
            "not_exposed_to_the_journal",
        );
    }
    if record.outcome.endpoint_host.is_none() {
        default_reason(
            &mut record.outcome.reasons,
            "endpoint_host",
            "not_exposed_to_the_journal",
        );
    }
    if record.event != StepEvent::Start {
        record.outcome.price_version = price_version;
        if record.outcome.price_version.is_none() {
            default_reason(
                &mut record.outcome.reasons,
                "price_version",
                "no_price_table_loaded",
            );
        }
    }
    // Counterfactual identity: deterministic selection, so the acting action
    // has probability 1 and nothing is known about the others.
    let cf = &mut record.counterfactual;
    if cf.acting_action_id.is_none() {
        cf.acting_action_id = match (&record.action.provider, &record.action.requested_model) {
            (Some(p), Some(m)) => Some(format!("{p}/{m}")),
            _ => record.action.role.clone(),
        };
    }
    match cf.acting_action_id.clone() {
        Some(id) => {
            if cf.considered_actions.is_empty() {
                cf.considered_actions = vec![id];
            }
            if cf.selection_probability.is_none() {
                cf.selection_probability = Some(1.0);
            }
        }
        None => {
            default_reason(
                &mut cf.reasons,
                "acting_action_id",
                "step_has_no_role_or_model",
            );
            default_reason(
                &mut cf.reasons,
                "selection_probability",
                "step_has_no_role_or_model",
            );
        }
    }
    if cf.counterfactual_group_id.is_none() {
        default_reason(
            &mut cf.reasons,
            "counterfactual_group_id",
            "not_wired_until_g5b",
        );
    }
    if cf.excluded_actions.is_empty() {
        default_reason(
            &mut cf.reasons,
            "excluded_actions",
            "alternatives_not_enumerated",
        );
    }
    if cf.policy_version.is_none() {
        default_reason(
            &mut cf.reasons,
            "policy_version",
            "not_exposed_to_the_journal",
        );
    }
}

fn finalize(record: &mut StepRecord) {
    normalize(
        record,
        &current_run_id(),
        super::orchestrator::pipeline_mode().as_str(),
        Experiment::from_env(),
        price_version(),
    );
    apply_checkpoint_context(record, checkpoint_context().as_ref());
}

// -- G5b: checkpoint identity -------------------------------------------------

/// G5b: the checkpoint a run captured or was branched from. Unset (the
/// default) leaves every journal line exactly as it was.
#[derive(Debug, Clone, PartialEq)]
pub struct CheckpointContext {
    pub checkpoint_id: String,
    /// The branch a resumed run executes; `None` in a capturing run.
    pub branch_id: Option<String>,
    pub cohort_inclusion_probability: Option<f64>,
}

static CHECKPOINT_CONTEXT: Mutex<Option<CheckpointContext>> = Mutex::new(None);

/// Set (or clear) the checkpoint identity every later line carries.
pub fn set_checkpoint_context(context: Option<CheckpointContext>) {
    *CHECKPOINT_CONTEXT.lock().unwrap_or_else(|e| e.into_inner()) = context;
}

fn checkpoint_context() -> Option<CheckpointContext> {
    CHECKPOINT_CONTEXT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// Pure: stamp the checkpoint identity on `record`'s counterfactual block.
/// `None` changes nothing. A forced branch action has selection probability
/// 1 conditional on its assignment (reviewed design, 5), so the existing
/// `selection_probability` stands; the branch's inclusion probability is 1
/// for every enumerated scheduled branch.
fn apply_checkpoint_context(record: &mut StepRecord, context: Option<&CheckpointContext>) {
    let Some(context) = context else {
        return;
    };
    let cf = &mut record.counterfactual;
    cf.checkpoint_id = Some(context.checkpoint_id.clone());
    if cf.counterfactual_group_id.is_none() {
        cf.counterfactual_group_id = Some(context.checkpoint_id.clone());
        cf.reasons.remove("counterfactual_group_id_reason");
    }
    cf.cohort_inclusion_probability = context.cohort_inclusion_probability;
    if let Some(branch) = &context.branch_id {
        cf.branch_id = Some(branch.clone());
        cf.branch_inclusion_probability = Some(1.0);
    }
}

/// The `seq` of the last line written in this run (0 before the first).
pub fn current_seq() -> u64 {
    SEQ.load(Ordering::Relaxed)
}

/// Pure: the journal lines of run `run_id` with `seq <= max_seq`, in file
/// order, plus the count of non-blank lines that were not a JSON object (a
/// prefix with parse errors is reported, never silently shortened).
pub fn prefix_from_text(text: &str, run_id: &str, max_seq: u64) -> (Vec<String>, usize) {
    let mut kept = Vec::new();
    let mut malformed = 0usize;
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        match serde_json::from_str::<Value>(line) {
            Ok(v) if v.is_object() => {
                let same_run = v.get("run_id").and_then(Value::as_str) == Some(run_id);
                let seq = v.get("seq").and_then(Value::as_u64).unwrap_or(u64::MAX);
                if same_run && seq <= max_seq {
                    kept.push(line.to_string());
                }
            }
            _ => malformed += 1,
        }
    }
    (kept, malformed)
}

/// G5b: this run's journal up to `max_seq`, read from the journal file.
/// Returns `(lines, malformed_count, run_id)`.
pub fn read_run_prefix(max_seq: u64) -> Result<(Vec<String>, usize, String), String> {
    let run_id = current_run_id();
    let path = log_path();
    let text = std::fs::read_to_string(&path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let (lines, malformed) = prefix_from_text(&text, &run_id, max_seq);
    Ok((lines, malformed, run_id))
}

/// Append one `end_only` step line and count it for the receipt. Never fails
/// the caller. Only headless harness runs (receipts active) record: an
/// interactive app session would otherwise grow an unrotated file forever.
pub fn record(mut record: StepRecord) {
    if !crate::receipts::is_active() {
        return;
    }
    if record.goal_attempt == 0 {
        let (goal_attempt, node_attempt) = assign_attempts(record.goal_id.as_deref(), record.step);
        record.goal_attempt = goal_attempt;
        record.node_attempt = node_attempt;
    }
    finalize(&mut record);
    emit(record);
}

/// Reset per-run state (the jsonl file is append-only for the session):
/// the summary counters, attempt counters, open steps, bound sessions, `seq`
/// and run id.
pub fn reset_run_summary() {
    SUMMARY.reset();
    SEQ.store(0, Ordering::Relaxed);
    session_steps().clear();
    *run_state() = RunState::default();
}

/// Stable harness receipt line for this run's step journal:
/// `receipt step_journal n=<lines written> drops=<records lost> errors=<write
/// or render failures> steps={<type>:<terminal lines>,...}`. A nonzero
/// `drops` means the run's measurement is incomplete.
pub fn receipt_line() -> String {
    SUMMARY.receipt_line()
}

/// One `Coordinate` line for a goal at the end-of-run summary: how the run
/// left it (`landed | dispatched | parked`). `goal_ledger` is the goal's WHOLE
/// ledger (every purpose and session carrying its id): it is the parent's
/// `inclusive_cost_usd`, and the line's leaf `cost_usd`, `calls` and
/// `ledger_call_ids` stay empty so the children are never rebilled. Once per
/// goal and outcome per run.
pub fn record_coordinate(goal_id: &str, outcome: StepOutcome, goal_ledger: Option<LedgerSlice>) {
    if !crate::receipts::is_active() {
        return;
    }
    let key = format!("{goal_id}|{outcome:?}");
    if !run_state().coordinated.insert(key) {
        return;
    }
    let mut line = StepRecord::new(StepType::Coordinate, outcome)
        .with_goal(goal_id)
        .with_detail("goal_total_cost");
    if let Some(slice) = goal_ledger {
        line.outcome.wall_ms = span_ms(slice.first_ts.as_deref(), slice.last_ts.as_deref());
        apply_inclusive_slice(&mut line, slice);
    }
    record(line);
}

// -- outcome vocabulary shared by the sites ------------------------------------

/// The `Score` outcome for one acceptance reviewer round: approval, else the
/// score's band (the reviewer scores approve 1, uncertain 0.5, request
/// changes 0), else no verdict at all.
pub fn score_outcome(approved: bool, score: Option<f64>) -> StepOutcome {
    match score {
        _ if approved => StepOutcome::Approve,
        Some(s) if s >= 1.0 => StepOutcome::Approve,
        Some(s) if s <= 0.0 => StepOutcome::RequestChanges,
        Some(_) => StepOutcome::Uncertain,
        None => StepOutcome::NoVerdict,
    }
}

/// The Edit outcome for an attempt-end reason (`checkpoint_reason_for_outcome`
/// and the cancelled/lost tags `record_last_attempt_end` also receives).
pub fn edit_outcome_for_reason(reason: &str) -> StepOutcome {
    match reason {
        "worker_finished" => StepOutcome::WorkerFinished,
        "turn_cap" => StepOutcome::TurnCap,
        "stalled" => StepOutcome::Stalled,
        "cancelled_by_user" => StepOutcome::Cancelled,
        _ => StepOutcome::Error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> StepRecord {
        StepRecord::new(StepType::Edit, StepOutcome::TurnCap)
            .with_goal("g1")
            .with_session(Some("s1"))
            .with_role("edit")
            .with_model("p", "m")
            .with_detail("turn_cap")
            .with_wall(1500)
    }

    fn slice(call_ids: &[&str], cost: f64, estimated: bool) -> LedgerSlice {
        LedgerSlice {
            cost_usd: cost,
            calls: call_ids.len() as u32,
            estimated,
            task_id: Some("t".into()),
            goal_id: Some("ledger-goal".into()),
            provider: Some("ledger-provider".into()),
            served_model: Some("served".into()),
            first_ts: None,
            last_ts: None,
            call_ids: call_ids.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn normalized(mut rec: StepRecord) -> StepRecord {
        normalize(
            &mut rec,
            "run-1",
            "single_owner",
            Experiment::from_lookup(|_| None),
            Some("bundled:2026-09-01".into()),
        );
        rec
    }

    #[test]
    fn step_and_outcome_names_are_stable() {
        let steps = [
            (StepType::Scout, "scout"),
            (StepType::Reproduce, "reproduce"),
            (StepType::Plan, "plan"),
            (StepType::Edit, "edit"),
            (StepType::TestSelect, "test_select"),
            (StepType::ExecutionCheck, "execution_check"),
            (StepType::Review, "review"),
            (StepType::Score, "score"),
            (StepType::Escalate, "escalate"),
            (StepType::Coordinate, "coordinate"),
            (StepType::Checkpoint, "checkpoint"),
            (StepType::Other, "other"),
        ];
        for (step, name) in steps {
            assert_eq!(serde_json::to_value(step).unwrap(), name);
            assert_eq!(step.as_str(), name);
        }
        let outcomes = [
            (StepOutcome::ValidatedPass, "validated_pass"),
            (StepOutcome::ValidatedFail, "validated_fail"),
            (StepOutcome::NotValidated, "not_validated"),
            (StepOutcome::Absent, "absent"),
            (StepOutcome::CandidateDiff, "candidate_diff"),
            (StepOutcome::NoCandidateDiff, "no_candidate_diff"),
            (StepOutcome::WorkerFinished, "worker_finished"),
            (StepOutcome::TurnCap, "turn_cap"),
            (StepOutcome::Stalled, "stalled"),
            (StepOutcome::Cancelled, "cancelled"),
            (StepOutcome::Error, "error"),
            (StepOutcome::Pass, "pass"),
            (StepOutcome::Fail, "fail"),
            (StepOutcome::Unverified, "unverified"),
            (StepOutcome::Approve, "approve"),
            (StepOutcome::RequestChanges, "request_changes"),
            (StepOutcome::Uncertain, "uncertain"),
            (StepOutcome::NoVerdict, "no_verdict"),
            (StepOutcome::Triggered, "triggered"),
            (StepOutcome::NotTriggered, "not_triggered"),
            (StepOutcome::Dispatched, "dispatched"),
            (StepOutcome::Landed, "landed"),
            (StepOutcome::Parked, "parked"),
            (StepOutcome::Captured, "captured"),
        ];
        for (outcome, name) in outcomes {
            assert_eq!(serde_json::to_value(outcome).unwrap(), name);
        }
        for (event, name) in [
            (StepEvent::Start, "start"),
            (StepEvent::End, "end"),
            (StepEvent::EndOnly, "end_only"),
        ] {
            assert_eq!(serde_json::to_value(event).unwrap(), name);
        }
        for (status, name) in [
            (StepStatus::Completed, "completed"),
            (StepStatus::Cancelled, "cancelled"),
            (StepStatus::Crashed, "crashed"),
            (StepStatus::Unknown, "unknown"),
        ] {
            assert_eq!(serde_json::to_value(status).unwrap(), name);
        }
        for (source, name) in [
            (CostSource::Ledger, "ledger"),
            (CostSource::Estimated, "estimated"),
            (CostSource::Unknown, "unknown"),
        ] {
            assert_eq!(serde_json::to_value(source).unwrap(), name);
        }
    }

    #[test]
    fn schema_v2_line_is_one_line_stable_and_round_trips() {
        let rec = normalized(sample());
        let line = render_line(&rec);
        assert!(!line.contains('\n'));
        let value: serde_json::Value = serde_json::from_str(&line).unwrap();
        let obj = value.as_object().unwrap();
        for key in [
            "schema_version",
            "event",
            "seq",
            "recorded_at",
            "run_id",
            "step_id",
            "step",
            "session_id",
            "goal_id",
            "task_id",
            "goal_attempt",
            "node_attempt",
            "dag_id",
            "node_id",
            "parent_node_id",
            "lineage_reason",
            "started_at",
            "ended_at",
            "status",
            "decision_id",
            "candidate_ids",
            "features",
            "action",
            "outcome",
            "experiment",
            "counterfactual",
            "paired_outcome",
        ] {
            assert!(obj.contains_key(key), "missing {key}");
        }
        assert_eq!(value["schema_version"], 2);
        assert_eq!(value["event"], "end_only");
        assert_eq!(value["step"], "edit");
        assert_eq!(value["status"], "completed");
        assert_eq!(value["goal_id"], "g1");
        assert_eq!(value["node_id"], "g1");
        assert_eq!(value["action"]["role"], "edit");
        assert_eq!(value["action"]["provider"], "p");
        assert_eq!(value["action"]["pipeline_mode"], "single_owner");
        assert_eq!(value["execution_decision"]["policy_source"], "unknown");
        assert_eq!(
            value["execution_decision"]["applied_action"]["provider"],
            "p"
        );
        assert_eq!(
            value["execution_decision"]["applied_action"]["requested_model"],
            "m"
        );
        assert!(value["execution_decision"]["applied_action"]["execution_method"].is_null());
        assert_eq!(
            value["execution_decision"]["applied_action"]["reasons"]["execution_method"],
            "execution_method_not_exposed_to_step_journal"
        );
        assert!(value["execution_decision"]["inventory_hash"].is_null());
        assert_eq!(
            value["execution_decision"]["reasons"]["inventory_hash"],
            "inventory_snapshot_not_exposed_to_step_journal"
        );
        assert_eq!(value["outcome"]["behavior"], "turn_cap");
        assert_eq!(value["outcome"]["wall_ms"], 1500);
        // Behaviour and correctness are separate; correctness is never live.
        assert!(value["outcome"]["correctness"].is_null());
        // Unknown is null plus a reason, never 0/false.
        assert!(value["outcome"]["cost_usd"].is_null());
        assert_eq!(value["outcome"]["cost_source"], "unknown");
        assert!(value["outcome"]["cost_usd_reason"].is_string());
        assert!(value["features"].is_null());
        assert!(value["features_reason"].is_string());
        assert!(value["paired_outcome"].is_null());
        assert_eq!(value["counterfactual"]["acting_action_id"], "p/m");
        assert_eq!(value["counterfactual"]["selection_probability"], 1.0);
        assert!(value["counterfactual"]["counterfactual_group_id"].is_null());
        assert!(value["counterfactual"]["counterfactual_group_id_reason"].is_string());
        assert_eq!(value["experiment"]["label"], serde_json::Value::Null);
        assert!(value["experiment"]["label_reason"].is_string());
        assert_eq!(value["outcome"]["price_version"], "bundled:2026-09-01");
        let back: StepRecord = serde_json::from_str(&line).unwrap();
        assert_eq!(back, rec);
    }

    #[test]
    fn legacy_step_records_decode_without_the_optional_execution_decision() {
        let current = normalized(sample());
        let mut legacy = serde_json::to_value(current).unwrap();
        legacy.as_object_mut().unwrap().remove("execution_decision");
        let decoded: StepRecord = serde_json::from_value(legacy).unwrap();
        assert!(decoded.execution_decision.is_none());
    }

    #[test]
    fn model_builder_clearing_selection_clears_applied_model_route() {
        let mut rec = sample()
            .with_execution_decision(ExecutionDecision::from_recorded_model(Some("p"), Some("m")));
        rec = rec.with_model_opt(None, None);
        let normalized = normalized(rec);
        let decision = normalized.execution_decision.unwrap();
        assert!(decision.applied_action.is_none());
    }

    #[test]
    fn shadow_proposal_stays_separate_from_the_applied_model_route() {
        use crate::cost_router::execution_plan::{
            AppliedPolicySource, DecisionProposal, ExecutionAction, PolicyProvenance, PolicySource,
        };

        let mut decision = ExecutionDecision::from_recorded_model(Some("p"), Some("m"));
        decision.policy_source = AppliedPolicySource::DeterministicControl;
        decision.policy_version = Some("control-v1".into());
        decision.shadow_proposal = Some(DecisionProposal {
            action: ExecutionAction {
                provider: Some("proposal-provider".into()),
                requested_model: Some("proposal-model".into()),
                ..ExecutionAction::default()
            },
            provenance: PolicyProvenance {
                source: PolicySource::ShadowProposal,
                version: Some("shadow-v2".into()),
                ..PolicyProvenance::default()
            },
        });
        let normalized = normalized(sample().with_execution_decision(decision));
        let decision = normalized.execution_decision.unwrap();
        let applied = decision.applied_action.unwrap();
        let proposal = decision.shadow_proposal.unwrap();
        assert_eq!(applied.provider.as_deref(), Some("p"));
        assert_eq!(applied.requested_model.as_deref(), Some("m"));
        assert_eq!(
            decision.policy_source,
            AppliedPolicySource::DeterministicControl
        );
        assert_eq!(decision.policy_version.as_deref(), Some("control-v1"));
        assert_eq!(
            proposal.action.provider.as_deref(),
            Some("proposal-provider")
        );
        assert_eq!(
            proposal.action.requested_model.as_deref(),
            Some("proposal-model")
        );
        assert_eq!(proposal.provenance.source, PolicySource::ShadowProposal);
        assert_eq!(proposal.provenance.version.as_deref(), Some("shadow-v2"));
        assert!(applied.execution_method.is_none());
    }

    #[test]
    fn goal_dispatch_builder_round_trips_applied_route_and_conflicting_laya_proposal() {
        use crate::cost_router::execution_plan::{AppliedPolicySource, PolicySource};

        let laya = serde_json::json!({
            "status": "proposed",
            "policy_version": "laya-local-first-shortlist-v1",
            "policy_hash": "sha256:policy",
            "inventory_snapshot_id": "inventory-17",
            "price_snapshot_id": "prices-3",
            "input_hash": "sha256:private-task",
            "question_hash": "sha256:question",
            "client_config_hash": "sha256:client",
            "context_gate_status": "unknown_not_required",
            "labels": [{
                "label": "c0", "candidate_id": "local-candidate",
                "provider": "ollama", "model": "qwen-local",
                "provider_kind": "local", "billing": "self_hosted",
                "locality": "local", "evidence": "graduated",
                "cost_basis": "zero_marginal_by_contract",
                "comparison_cost_usd": 0.0, "description": "graduated edit model"
            }],
            "exclusions": [{
                "candidate_id": "remote-candidate", "reason": "laya_local_only",
                "detail": "remote routes are excluded"
            }],
            "omitted_candidate_ids": [],
            "proposal": {
                "label": "c0", "candidate_id": "local-candidate",
                "provider": "ollama", "model": "qwen-local",
                "answer_confidence": 0.97,
                "probabilities": {"c0": 0.99, "c1": 0.01},
                "inference_model": "laya-rl-agent", "checkpoint": "english",
                "checkpoint_repo": "pinned/repo", "routing_reason_hash": "sha256:reason",
                "input_tokens": 14, "output_tokens": 3, "state_tokens": 17,
                "abstention_threshold": 0.9
            }
        });
        let record = normalized(
            StepRecord::new_start(StepType::Edit)
                .with_card_snapshot(
                    "goal-17",
                    &serde_json::json!({"dag_id": "roadmap-4", "depends_on": ["goal-3"]}),
                )
                .with_session(Some("worker-session"))
                .with_role("edit")
                .with_model("pinned-provider", "pinned-model")
                .with_goal_dispatch_decision(
                    Some("pinned-provider"),
                    Some("pinned-model"),
                    Some("configured"),
                    Some(&laya),
                ),
        );
        let line = render_line(&record);
        let decoded: StepRecord = serde_json::from_str(&line).expect("journal line round-trips");
        assert_eq!(decoded, record);
        assert_eq!(decoded.goal_id.as_deref(), Some("goal-17"));
        assert_eq!(decoded.node_id.as_deref(), Some("goal-17"));
        assert_eq!(decoded.dag_id.as_deref(), Some("roadmap-4"));
        assert_eq!(decoded.parent_node_id.as_deref(), Some("goal-3"));
        assert_eq!(decoded.session_id.as_deref(), Some("worker-session"));
        let decision = decoded
            .execution_decision
            .expect("dispatch decision attached");
        assert_eq!(decision.policy_source, AppliedPolicySource::ExplicitPin);
        let applied = decision.applied_action.expect("applied action recorded");
        assert_eq!(applied.provider.as_deref(), Some("pinned-provider"));
        assert_eq!(applied.requested_model.as_deref(), Some("pinned-model"));
        assert_eq!(applied.execution_method, None);
        let proposal = decision
            .shadow_proposal
            .expect("Laya proposal retained separately");
        assert_eq!(proposal.action.provider.as_deref(), Some("ollama"));
        assert_eq!(
            proposal.action.requested_model.as_deref(),
            Some("qwen-local")
        );
        assert_eq!(proposal.provenance.source, PolicySource::ShadowProposal);
        assert_eq!(proposal.provenance.inventory_hash, None);
        assert_eq!(decision.considered_candidates.len(), 1);
        assert_eq!(
            decision.considered_candidates[0].candidate_id,
            "local-candidate"
        );
        assert_eq!(
            decision.excluded_candidates[0].candidate_id,
            "remote-candidate"
        );
        assert!(!decision.reasons.contains_key("considered_candidates"));
        assert!(!decision.reasons.contains_key("excluded_candidates"));
        assert_eq!(decoded.candidate_ids, ["local-candidate"]);
        assert_eq!(
            decision
                .reasons
                .get("laya_inventory_snapshot_id")
                .map(String::as_str),
            Some("inventory-17")
        );

        let escalation = ExecutionDecision::from_goal_dispatch(
            Some("escalation-provider"),
            Some("escalation-model"),
            Some("worker_escalation"),
            None,
        );
        assert_eq!(
            escalation.policy_source,
            AppliedPolicySource::DeterministicControl,
            "a configured escalation worker was selected by retry policy, not an explicit route pin"
        );
    }

    #[test]
    fn a_start_and_an_end_are_linked_by_step_id() {
        let start = StepRecord::new_start(StepType::Review)
            .with_goal("link-goal")
            .with_session(Some("s"))
            .with_role("review")
            .with_model("p", "m");
        let handle = start_handle(start, true);
        assert_eq!(handle.start.event, StepEvent::Start);
        assert_eq!(handle.start.goal_attempt, 1);
        assert_eq!(handle.start.node_attempt, 1);
        assert!(handle.start.started_at.is_some());

        let site = StepRecord::new(StepType::Review, StepOutcome::Approve)
            .with_detail("approved")
            .with_served_model(Some(" served-m "));
        let end = end_record(&handle, site, Some(slice(&["c1", "c2"], 0.5, false)));
        assert_eq!(end.event, StepEvent::End);
        assert_eq!(end.step_id, handle.step_id());
        assert_ne!(end.step_id, "");
        assert_eq!(end.started_at, handle.start.started_at);
        assert!(end.ended_at.is_some());
        assert_eq!(end.status, Some(StepStatus::Completed));
        // Identity, goal and action come from the start.
        assert_eq!(end.goal_id.as_deref(), Some("link-goal"));
        assert_eq!(end.session_id.as_deref(), Some("s"));
        assert_eq!(end.action.role.as_deref(), Some("review"));
        assert_eq!(end.action.requested_model.as_deref(), Some("m"));
        assert_eq!(end.outcome.served_model.as_deref(), Some("served-m"));
        // Features live on the start line only.
        assert!(end.features.is_none());
        assert_eq!(
            end.features_reason.as_deref(),
            Some("captured_on_the_start_record")
        );
        assert!(end.outcome.wall_ms.is_some());

        // A second step of the same type for the goal is a new node attempt
        // with a new id; a start with no end stays visible as never-ended.
        let second = start_handle(
            StepRecord::new_start(StepType::Review).with_goal("link-goal"),
            true,
        );
        assert_eq!(second.start.node_attempt, 2);
        assert_ne!(second.step_id(), handle.step_id());

        // Written to a file with a local summary: seq follows file order and
        // the receipt counts writes, terminal steps and no drops.
        let dir = std::env::temp_dir().join(format!("step-journal-link-{}", std::process::id()));
        let path = dir.join(LOG_FILE);
        let _ = std::fs::remove_dir_all(&dir);
        let summary = Summary::new();
        let mut a = normalized(handle.start.clone());
        let mut b = normalized(end);
        a.run_id = "r".into();
        b.run_id = "r".into();
        assert!(emit_to(&path, a, &summary));
        assert!(emit_to(&path, b, &summary));
        let lines: Vec<serde_json::Value> = std::fs::read_to_string(&path)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines[0]["event"], "start");
        assert_eq!(lines[1]["event"], "end");
        assert_eq!(lines[0]["step_id"], lines[1]["step_id"]);
        assert!(lines[0]["seq"].as_u64().unwrap() < lines[1]["seq"].as_u64().unwrap());
        assert!(lines[0]["features"].is_null());
        assert_eq!(
            summary.receipt_line(),
            "receipt step_journal n=2 drops=0 errors=0 steps={review:1}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_cancelled_edit_ends_cancelled() {
        let handle = start_handle(StepRecord::new_start(StepType::Edit).with_goal("cx"), true);
        let end = end_record(
            &handle,
            StepRecord::new(StepType::Edit, StepOutcome::Cancelled),
            None,
        );
        assert_eq!(end.status, Some(StepStatus::Cancelled));
        // The ledger could not be read: unknown cost, never zero.
        assert!(end.outcome.cost_usd.is_none());
        assert_eq!(end.outcome.cost_source, CostSource::Unknown);
        assert_eq!(
            end.outcome
                .reasons
                .get("cost_usd_reason")
                .map(String::as_str),
            Some("ledger_unavailable")
        );
    }

    #[test]
    fn edit_attempts_count_per_goal_and_node_attempts_per_step_type() {
        let first = start_handle(StepRecord::new_start(StepType::Edit).with_goal("cnt"), true);
        let review = start_handle(
            StepRecord::new_start(StepType::Review).with_goal("cnt"),
            true,
        );
        let second = start_handle(StepRecord::new_start(StepType::Edit).with_goal("cnt"), true);
        assert_eq!(first.start.goal_attempt, 1);
        assert_eq!(review.start.goal_attempt, 1);
        assert_eq!(second.start.goal_attempt, 2);
        assert_eq!(first.start.node_attempt, 1);
        assert_eq!(review.start.node_attempt, 1);
        assert_eq!(second.start.node_attempt, 2);
    }

    #[test]
    fn leaf_cost_is_its_own_ledger_rows_and_a_parent_reports_inclusive_only() {
        let mut leaf = StepRecord::new(StepType::Edit, StepOutcome::WorkerFinished);
        apply_leaf_slice(&mut leaf, Some(slice(&["a", "b"], 0.25, true)));
        assert_eq!(leaf.outcome.cost_usd, Some(0.25));
        assert_eq!(leaf.outcome.calls, Some(2));
        assert_eq!(leaf.outcome.ledger_call_ids, vec!["a", "b"]);
        assert_eq!(leaf.outcome.cost_source, CostSource::Estimated);
        assert_eq!(leaf.outcome.cost_estimated, Some(true));
        assert_eq!(leaf.outcome.served_model.as_deref(), Some("served"));
        assert!(leaf.outcome.inclusive_cost_usd.is_none());

        let mut parent =
            StepRecord::new(StepType::Coordinate, StepOutcome::Landed).with_goal("mine");
        apply_inclusive_slice(&mut parent, slice(&["a", "b", "c"], 1.0, false));
        assert_eq!(parent.outcome.inclusive_cost_usd, Some(1.0));
        assert_eq!(parent.outcome.inclusive_calls, Some(3));
        // The parent never rebills its children.
        assert!(parent.outcome.cost_usd.is_none());
        assert!(parent.outcome.calls.is_none());
        assert!(parent.outcome.ledger_call_ids.is_empty());
        assert_eq!(parent.goal_id.as_deref(), Some("mine"));
        assert_eq!(parent.outcome.cost_source, CostSource::Ledger);
        let n = normalized(parent);
        assert_eq!(
            n.outcome.reasons.get("cost_usd_reason").map(String::as_str),
            Some("parent_step_see_inclusive_cost_usd")
        );

        // A leaf with no attributed rows has unknown cost, not free.
        let mut empty = StepRecord::new(StepType::Plan, StepOutcome::Pass);
        apply_leaf_slice(&mut empty, Some(slice(&[], 0.0, false)));
        assert_eq!(empty.outcome.calls, Some(0));
        assert!(empty.outcome.cost_usd.is_none());
        assert_eq!(empty.outcome.cost_source, CostSource::Unknown);
    }

    #[tokio::test]
    async fn the_current_step_reaches_the_ledger_lookup() {
        assert_eq!(current_step_id_for_session("no-such-session-g1b"), None);
        let seen = in_step_id("step-in-scope", async {
            current_step_id_for_session("no-such-session-g1b")
        })
        .await;
        assert_eq!(seen.as_deref(), Some("step-in-scope"));
        // The scope ends with the future.
        assert_eq!(current_step_id_for_session("no-such-session-g1b"), None);

        // A worker session bound to its Edit step is attributed outside any
        // scope; once taken it is unattributed again.
        session_steps().insert("bound-session-g1b".into(), "edit-step".into());
        assert_eq!(
            current_step_id_for_session("bound-session-g1b").as_deref(),
            Some("edit-step")
        );
        assert!(take_attempt_handle("bound-session-g1b").is_none());
        assert_eq!(current_step_id_for_session("bound-session-g1b"), None);

        // An inactive handle does not scope.
        let inactive = start_handle(StepRecord::new_start(StepType::Plan), false);
        let seen = inactive
            .scope(async { current_step_id_for_session("x") })
            .await;
        assert_eq!(seen, None);
        let active = start_handle(StepRecord::new_start(StepType::Plan), true);
        let seen = active
            .scope(async { current_step_id_for_session("x") })
            .await;
        assert_eq!(seen.as_deref(), Some(active.step_id()));
    }

    #[test]
    fn append_writes_one_line_per_call_in_a_temp_dir() {
        let dir = std::env::temp_dir().join(format!("step-journal-append-{}", std::process::id()));
        let path = dir.join(LOG_FILE);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(append_line_at(&path, &sample()));
        assert!(append_line_at(
            &path,
            &StepRecord::new(StepType::Review, StepOutcome::Approve),
        ));
        let text = std::fs::read_to_string(&path).unwrap();
        let steps: Vec<String> = text
            .lines()
            .map(|l| {
                serde_json::from_str::<serde_json::Value>(l).unwrap()["step"]
                    .as_str()
                    .unwrap()
                    .to_string()
            })
            .collect();
        assert_eq!(steps, vec!["edit", "review"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_write_is_counted_as_a_drop_and_an_error() {
        // A path whose parent is a file cannot be created.
        let dir = std::env::temp_dir().join(format!("step-journal-fail-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let blocker = dir.join("blocker");
        std::fs::write(&blocker, "x").unwrap();
        let summary = Summary::new();
        assert!(!emit_to(&blocker.join(LOG_FILE), sample(), &summary));
        assert_eq!(
            summary.receipt_line(),
            "receipt step_journal n=0 drops=1 errors=1 steps={}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn receipt_line_format_is_stable() {
        // A local summary: the process-wide one is shared with every test.
        let summary = Summary::new();
        assert_eq!(
            summary.receipt_line(),
            "receipt step_journal n=0 drops=0 errors=0 steps={}"
        );
        summary.wrote(StepType::Review, true);
        summary.wrote(StepType::Edit, false);
        summary.wrote(StepType::Edit, true);
        summary.wrote(StepType::Edit, true);
        assert_eq!(
            summary.receipt_line(),
            "receipt step_journal n=4 drops=0 errors=0 steps={edit:2,review:1}"
        );
        summary.failed();
        assert_eq!(
            summary.receipt_line(),
            "receipt step_journal n=4 drops=1 errors=1 steps={edit:2,review:1}"
        );
        summary.reset();
        assert_eq!(
            summary.receipt_line(),
            "receipt step_journal n=0 drops=0 errors=0 steps={}"
        );
    }

    #[test]
    fn detail_is_clamped_and_blank_is_none() {
        assert_eq!(clamp_detail("   "), None);
        let long = "x".repeat(500);
        assert_eq!(
            clamp_detail(&long).unwrap().chars().count(),
            MAX_DETAIL_CHARS
        );
    }

    #[test]
    fn edit_outcome_follows_the_attempt_end_reason() {
        assert_eq!(
            edit_outcome_for_reason("worker_finished"),
            StepOutcome::WorkerFinished
        );
        assert_eq!(edit_outcome_for_reason("turn_cap"), StepOutcome::TurnCap);
        assert_eq!(edit_outcome_for_reason("stalled"), StepOutcome::Stalled);
        assert_eq!(
            edit_outcome_for_reason("cancelled_by_user"),
            StepOutcome::Cancelled
        );
        assert_eq!(
            edit_outcome_for_reason("provider_error"),
            StepOutcome::Error
        );
        assert_eq!(edit_outcome_for_reason("anything else"), StepOutcome::Error);
    }

    #[test]
    fn score_outcome_bands() {
        assert_eq!(score_outcome(true, None), StepOutcome::Approve);
        assert_eq!(score_outcome(false, Some(1.0)), StepOutcome::Approve);
        assert_eq!(score_outcome(false, Some(0.5)), StepOutcome::Uncertain);
        assert_eq!(score_outcome(false, Some(0.0)), StepOutcome::RequestChanges);
        assert_eq!(score_outcome(false, None), StepOutcome::NoVerdict);
    }

    #[test]
    fn span_ms_reads_two_stamps() {
        assert_eq!(
            span_ms(
                Some("2026-10-12T00:00:00+00:00"),
                Some("2026-10-12T00:00:02.500+00:00")
            ),
            Some(2500)
        );
        assert_eq!(span_ms(None, Some("2026-10-12T00:00:00+00:00")), None);
        assert_eq!(
            span_ms(Some("nope"), Some("2026-10-12T00:00:00+00:00")),
            None
        );
    }

    #[test]
    fn a_leaf_slice_fills_only_what_the_site_left_unset() {
        let mut rec = StepRecord::new(StepType::Review, StepOutcome::Approve)
            .with_goal("mine")
            .with_model("asked-provider", "asked-model");
        apply_leaf_slice(&mut rec, Some(slice(&["x"], 0.25, true)));
        assert_eq!(rec.outcome.cost_usd, Some(0.25));
        assert_eq!(rec.outcome.calls, Some(1));
        assert_eq!(rec.outcome.cost_estimated, Some(true));
        assert_eq!(rec.task_id.as_deref(), Some("t"));
        assert_eq!(rec.goal_id.as_deref(), Some("mine"));
        assert_eq!(rec.action.provider.as_deref(), Some("asked-provider"));
        assert_eq!(rec.outcome.served_model.as_deref(), Some("served"));
    }

    #[test]
    fn experiment_is_read_through_the_lookup_and_unset_is_null_with_a_reason() {
        let env: HashMap<&str, &str> = [
            ("PERMAGENT_EXPERIMENT_LABEL", "iter33"),
            ("PERMAGENT_EXPERIMENT_ARM", "B"),
            ("PERMAGENT_EXPERIMENT_REPETITION", "4"),
            ("PERMAGENT_EXPERIMENT_TASK_ORDER_SEED", "20261104"),
            ("PERMAGENT_EXPERIMENT_BLOCK", "  "),
        ]
        .into_iter()
        .collect();
        let e = Experiment::from_lookup(|k| env.get(k).map(|v| v.to_string()));
        assert_eq!(e.label.as_deref(), Some("iter33"));
        assert_eq!(e.arm.as_deref(), Some("B"));
        assert_eq!(e.repetition, Some(4));
        assert_eq!(e.task_order_seed.as_deref(), Some("20261104"));
        assert!(e.block.is_none());
        assert!(e.reasons.contains_key("block_reason"));
        assert!(e.reasons.contains_key("provider_rng_seed_reason"));
        assert!(e.reasons.contains_key("dataset_split_reason"));
        assert!(!e.reasons.contains_key("label_reason"));
    }

    #[test]
    fn decision_time_features_are_null_with_a_reason_when_unknown() {
        let f = features_from_card_meta(&serde_json::json!({}), "2026-10-12T00:00:00Z");
        assert_eq!(f.feature_recipe_version, FEATURE_RECIPE_VERSION);
        assert_eq!(f.captured_at, "2026-10-12T00:00:00Z");
        // No baseline: null with a reason, not 0 / false.
        assert!(f.baseline_status.is_none());
        assert!(f.baseline_failing.is_none());
        assert_eq!(
            f.reasons.get("baseline_failing_reason").map(String::as_str),
            Some("no_baseline_recorded")
        );
        assert!(f.task_text_chars.is_none());
        assert!(f.issue_has_runnable_snippet.is_none());
        assert!(f.reasons.contains_key("task_text_chars_reason"));
        // Known facts are values.
        assert_eq!(f.reproducer_status_at_decision.as_deref(), Some("absent"));
        assert_eq!(f.prior_attempts, Some(0));
        assert_eq!(f.state_hash.as_deref().map(str::len), Some(32));
        // Not wired at the dispatch site.
        assert!(f.input_context_tokens.is_none());
        assert!(f.reasons.contains_key("remaining_budget_usd_reason"));
        assert!(f.reasons.contains_key("remaining_attempts_reason"));
        assert!(f.reasons.contains_key("remaining_wall_secs_reason"));
        // The hash moves with the card; no card text is kept.
        let other = features_from_card_meta(&serde_json::json!({"attempt_count": 2}), "t");
        assert_ne!(other.state_hash, f.state_hash);
        assert_eq!(other.prior_attempts, Some(2));
        let line = serde_json::to_string(&f).unwrap();
        assert!(line.contains("\"state_hash\""));
    }

    #[test]
    fn a_card_snapshot_sets_lineage_and_start_features() {
        let rec = StepRecord::new_start(StepType::Edit).with_card_snapshot(
            "goal-9",
            &serde_json::json!({"depends_on": ["goal-8"], "attempt_count": 1}),
        );
        assert_eq!(rec.goal_id.as_deref(), Some("goal-9"));
        assert_eq!(rec.node_id.as_deref(), Some("goal-9"));
        assert_eq!(rec.parent_node_id.as_deref(), Some("goal-8"));
        assert!(rec.dag_id.is_none());
        assert_eq!(
            rec.lineage_reason.as_deref(),
            Some("no_dag_id_on_goal_card")
        );
        assert_eq!(rec.features.as_ref().unwrap().prior_attempts, Some(1));
        let root = StepRecord::new_start(StepType::Edit)
            .with_card_snapshot("g", &serde_json::json!({"dag_id": "d1", "depends_on": []}));
        assert_eq!(root.dag_id.as_deref(), Some("d1"));
        assert!(root.parent_node_id.is_none());
        assert_eq!(
            root.lineage_reason.as_deref(),
            Some("root_goal_no_dependencies")
        );
    }

    #[test]
    fn a_default_line_has_no_checkpoint_keys_and_a_context_stamps_them() {
        // Zero behaviour change when off: no checkpoint field on the line.
        let plain = normalized(sample());
        let value: serde_json::Value = serde_json::from_str(&render_line(&plain)).unwrap();
        for key in [
            "checkpoint_id",
            "branch_id",
            "branch_inclusion_probability",
            "cohort_inclusion_probability",
        ] {
            assert!(
                value["counterfactual"].get(key).is_none(),
                "{key} must be absent from a default line"
            );
        }
        // A context is applied purely, on top of a normalised record.
        let mut rec = plain.clone();
        apply_checkpoint_context(&mut rec, None);
        assert_eq!(rec, plain);
        apply_checkpoint_context(
            &mut rec,
            Some(&CheckpointContext {
                checkpoint_id: "ckpt-abc".into(),
                branch_id: Some("continue_same".into()),
                cohort_inclusion_probability: Some(1.0 / 3.0),
            }),
        );
        let cf = &rec.counterfactual;
        assert_eq!(cf.checkpoint_id.as_deref(), Some("ckpt-abc"));
        assert_eq!(cf.counterfactual_group_id.as_deref(), Some("ckpt-abc"));
        assert!(!cf.reasons.contains_key("counterfactual_group_id_reason"));
        assert_eq!(cf.branch_id.as_deref(), Some("continue_same"));
        assert_eq!(cf.branch_inclusion_probability, Some(1.0));
        assert_eq!(cf.selection_probability, Some(1.0));
        assert_eq!(cf.cohort_inclusion_probability, Some(1.0 / 3.0));
        let back: StepRecord = serde_json::from_str(&render_line(&rec)).unwrap();
        assert_eq!(back, rec);
    }

    #[test]
    fn a_capturing_run_context_sets_no_branch() {
        let mut rec = normalized(sample());
        apply_checkpoint_context(
            &mut rec,
            Some(&CheckpointContext {
                checkpoint_id: "ckpt-1".into(),
                branch_id: None,
                cohort_inclusion_probability: Some(1.0),
            }),
        );
        assert!(rec.counterfactual.branch_id.is_none());
        assert!(rec.counterfactual.branch_inclusion_probability.is_none());
    }

    #[test]
    fn prefix_keeps_one_run_up_to_seq_and_counts_malformed_lines() {
        let line = |run: &str, seq: u64| format!("{{\"run_id\":\"{run}\",\"seq\":{seq}}}");
        let text = [
            line("a", 1),
            line("b", 2),
            line("a", 2),
            "not json".to_string(),
            line("a", 3),
            String::new(),
        ]
        .join("\n");
        let (kept, malformed) = prefix_from_text(&text, "a", 2);
        assert_eq!(kept, vec![line("a", 1), line("a", 2)]);
        assert_eq!(malformed, 1);
    }
}
