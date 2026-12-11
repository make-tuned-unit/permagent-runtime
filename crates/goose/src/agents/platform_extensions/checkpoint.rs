//! G5b-1 / G5b-2: decision-boundary checkpoints and branch restore (default OFF).
//!
//! A *checkpoint* freezes the harness at the first post-attempt decision
//! boundary of a task trajectory (`attempt.next.v1`: the attempt is quiescent,
//! its tip and execution-check results are final, and nothing has landed,
//! stopped, been sent back, escalated or redispatched yet) so that offline
//! branches (`stop`, `continue_same`, one alternative, the accepted fallback)
//! can each be run from the SAME state. This is measurement scaffolding: with
//! `PERMAGENT_CHECKPOINT_CAPTURE` unset (the default) nothing here runs beyond
//! one environment read at each boundary, and no acting behaviour changes.
//!
//! Reviewed design: `recovery/harness-fix-2026-09-28/
//! G5B_CHECKPOINT_BRANCHING_DESIGN_DRAFT_2026-10-12.md` (Astra, 2026-10-12).
//! This module is the pure/IO core; the orchestrator glue (the capture hook
//! and the resume dispatch) is `orchestrator/checkpoint_wiring.rs`.
//!
//! # What is here
//!
//! - [`CaptureMode`] / [`classify`] / [`decide`]: the observable trigger
//!   strata and the seeded one-third audit of apparent successes (never the
//!   hidden label).
//! - [`Allowances`] / [`apply_allowances`]: the exact remaining balances,
//!   counters and elapsed time, restored with a rebased clock and no fresh
//!   budget.
//! - [`Branch`] / [`effective_pins`]: branch definitions and the EDIT role
//!   plus escalation-worker pins (F2), with auxiliaries pinned as recorded.
//! - [`write_repo_payloads`] / [`restore_workspace`]: the exact-commit
//!   `repo.bundle` plus the uncommitted/untracked delta `tree.tar.zst`.
//! - [`seal`] / [`verify_dir`]: content-addressed ids, checksums and an
//!   atomic rename; resume fails closed on any mismatch.
//!
//! # Storage (F4)
//!
//! Checkpoints live OUTSIDE every subtree `tools/post-run.sh` strips, at
//! `<task-run>/checkpoints/<checkpoint_id>/`, and no entry inside is named
//! `.git`, `workspace`, `venv`, `node_modules`, ... ([`STRIPPED_NAMES`]);
//! [`verify_dir`] and [`seal`] refuse a directory that would be damaged by the
//! strip. The workspace delta is one `tree.tar.zst`.

use std::collections::{BTreeMap, HashSet};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

// -- switches and names ---------------------------------------------------------

/// `off | observable_triggers | observable_plus_audit`; unset or anything else
/// is `off`.
pub const CAPTURE_ENV: &str = "PERMAGENT_CHECKPOINT_CAPTURE";
/// The directory checkpoints are written under: `<task-run>/checkpoints`. The
/// eval runner sets it; capture is off (and records why) when it is unset.
pub const DIR_ENV: &str = "PERMAGENT_CHECKPOINT_DIR";
/// Most bytes one checkpoint may take (default [`DEFAULT_MAX_BYTES`]). Over the
/// quota is a capture failure (missing data), never a silently smaller patch.
pub const MAX_BYTES_ENV: &str = "PERMAGENT_CHECKPOINT_MAX_BYTES";
/// The audit seed (the experiment's task-order seed).
pub const SEED_ENV: &str = "PERMAGENT_EXPERIMENT_TASK_ORDER_SEED";
/// The provider RNG seed the eval sent, when it sent one.
pub const PROVIDER_SEED_ENV: &str = "PERMAGENT_EXPERIMENT_PROVIDER_RNG_SEED";
/// Set by `permagent run --resume-checkpoint` for the rest of the process.
pub const RESUME_DIR_ENV: &str = "PERMAGENT_CHECKPOINT_RESUME_DIR";
/// Set by `permagent run --branch` for the rest of the process.
pub const RESUME_BRANCH_ENV: &str = "PERMAGENT_CHECKPOINT_RESUME_BRANCH";
/// Where the branch manifest is written (default: the working directory).
pub const BRANCH_OUT_ENV: &str = "PERMAGENT_BRANCH_OUT";

pub const SCHEMA: &str = "permagent.checkpoint.v1";
pub const BOUNDARY_VERSION: &str = "attempt.next.v1";
pub const DEFAULT_MAX_BYTES: u64 = 512 * 1024 * 1024;
/// One untracked file larger than this is left out of `tree.tar.zst` and listed
/// as skipped in the meta (never silently).
pub const MAX_UNTRACKED_FILE_BYTES: u64 = 20 * 1024 * 1024;

/// The audit fraction of apparent successes: exactly one third.
pub const AUDIT_PROBABILITY: f64 = 1.0 / 3.0;

pub const BRANCH_MANIFEST_FILE: &str = "branch-manifest.json";

/// Directory entry names `tools/post-run.sh` deletes recursively. Nothing
/// inside a checkpoint may carry one of them (F4).
pub const STRIPPED_NAMES: [&str; 7] = [
    "workspace",
    ".permagent-goal-worktrees",
    "uv-cache",
    "pip-cache",
    "venv",
    "node_modules",
    ".git",
];

/// Roles whose provider/model pins a branch records and restores.
pub const PIN_ROLES: [&str; 7] = [
    "orchestrate",
    "edit",
    "mechanical",
    "review",
    "local",
    "worker_escalation",
    "reproducer",
];

fn provider_key(role: &str) -> String {
    format!("PERMAGENT_ROLE_{}_PROVIDER", role.to_uppercase())
}

fn model_key(role: &str) -> String {
    format!("PERMAGENT_ROLE_{}_MODEL", role.to_uppercase())
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

// -- capture mode ----------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureMode {
    /// Capture nothing. The default.
    #[default]
    Off,
    /// Capture failure and uncertainty boundaries only.
    ObservableTriggers,
    /// Failure and uncertainty (probability 1) plus a seeded one-third audit
    /// sample of apparent successes.
    ObservablePlusAudit,
}

impl CaptureMode {
    /// Pure: an unrecognised or blank value is `Off` (fail closed).
    pub fn parse(text: Option<&str>) -> Self {
        match text.map(|t| t.trim().to_ascii_lowercase()).as_deref() {
            Some("observable_triggers") => CaptureMode::ObservableTriggers,
            Some("observable_plus_audit") => CaptureMode::ObservablePlusAudit,
            _ => CaptureMode::Off,
        }
    }

    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Self {
        Self::parse(get(CAPTURE_ENV).as_deref())
    }

    pub fn from_env() -> Self {
        Self::parse(std::env::var(CAPTURE_ENV).ok().as_deref())
    }

    pub fn as_str(self) -> &'static str {
        match self {
            CaptureMode::Off => "off",
            CaptureMode::ObservableTriggers => "observable_triggers",
            CaptureMode::ObservablePlusAudit => "observable_plus_audit",
        }
    }
}

// -- triggers --------------------------------------------------------------------

/// The tier of the candidate's deterministic execution filters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilterTier {
    Pass,
    Unverified,
    Fail,
}

/// Everything the trigger strata read: observations the harness already holds
/// at the boundary. Never the hidden label, never a later branch outcome.
#[derive(Debug, Clone, Default)]
pub struct TriggerObservation {
    /// An infra condition (provider refusal or outage, cancellation, a broken
    /// environment or an incomplete snapshot). Diagnostic only: not a model
    /// failure label.
    pub operational_invalid: Option<String>,
    /// The candidate's filter tier; `None` when no execution evidence exists.
    pub filter_tier: Option<FilterTier>,
    /// A successfully measured empty candidate diff.
    pub empty_candidate_diff: bool,
    /// How the attempt ended (`worker_finished | turn_cap | stalled | ...`).
    pub attempt_end: Option<String>,
    /// An ALREADY RECORDED reviewer score (never commissioned for this).
    pub review_score: Option<f64>,
    /// The frozen score bar below which a score is "low".
    pub score_bar: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stratum {
    /// Diagnostic record; protocol repair or exclusion, not a failure.
    OperationallyInvalid,
    Failure,
    Uncertain,
    ApparentSuccess,
}

impl Stratum {
    pub fn as_str(self) -> &'static str {
        match self {
            Stratum::OperationallyInvalid => "operationally_invalid",
            Stratum::Failure => "failure",
            Stratum::Uncertain => "uncertain",
            Stratum::ApparentSuccess => "apparent_success",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Classification {
    pub stratum: Stratum,
    /// Why the stratum (the individual flags that put it there).
    pub reasons: Vec<String>,
    /// Flags retained even when they do not change the stratum (a low score on
    /// a filter-passing candidate does not negate the filters).
    pub flags: Vec<String>,
}

/// Pure: first separate operationally invalid observations, then classify the
/// rest as failure, uncertain, then apparent success, keeping the individual
/// flags (reviewed design, 2).
pub fn classify(o: &TriggerObservation) -> Classification {
    let mut flags: Vec<String> = Vec::new();
    if let Some(why) = &o.operational_invalid {
        return Classification {
            stratum: Stratum::OperationallyInvalid,
            reasons: vec![why.clone()],
            flags,
        };
    }
    let low_score = matches!(o.review_score, Some(s) if s < o.score_bar);
    let mut failure: Vec<String> = Vec::new();
    if o.filter_tier == Some(FilterTier::Fail) {
        failure.push("failed_execution_filter".into());
    }
    if o.empty_candidate_diff {
        failure.push("no_candidate_diff".into());
    }
    if !failure.is_empty() {
        if low_score {
            flags.push("low_review_score".into());
        }
        return Classification {
            stratum: Stratum::Failure,
            reasons: failure,
            flags,
        };
    }
    let mut uncertain: Vec<String> = Vec::new();
    match o.attempt_end.as_deref() {
        Some("turn_cap") => uncertain.push("turn_cap".into()),
        Some("stalled") => uncertain.push("stalled".into()),
        Some("wall_timeout") => uncertain.push("wall_timeout".into()),
        _ => {}
    }
    match o.filter_tier {
        Some(FilterTier::Unverified) => {
            uncertain.push("unverified_execution_evidence".into());
            if low_score {
                uncertain.push("low_review_score_on_unverified_candidate".into());
            }
        }
        None => uncertain.push("missing_execution_evidence".into()),
        Some(FilterTier::Pass) => {
            if low_score {
                // A low reviewer score does not negate filter-passing
                // evidence or create a reviewer veto; keep it as a flag.
                flags.push("low_review_score_with_filter_pass".into());
            }
        }
        Some(FilterTier::Fail) => {}
    }
    if !uncertain.is_empty() {
        return Classification {
            stratum: Stratum::Uncertain,
            reasons: uncertain,
            flags,
        };
    }
    Classification {
        stratum: Stratum::ApparentSuccess,
        reasons: vec!["filters_pass".into()],
        flags,
    }
}

/// Pure: a deterministic draw in `[0, 1)` from the audit seed and a key that
/// names the task and source repetition. Independent of hidden outcomes and of
/// branch order.
pub fn audit_draw(seed: &str, key: &str) -> f64 {
    let mut hasher = Sha256::new();
    hasher.update(seed.as_bytes());
    hasher.update([0x1eu8]);
    hasher.update(key.as_bytes());
    hasher.update([0x1eu8]);
    hasher.update(b"checkpoint-audit-v1");
    let digest = hasher.finalize();
    let mut eight = [0u8; 8];
    eight.copy_from_slice(&digest[..8]);
    u64::from_be_bytes(eight) as f64 / (u64::MAX as f64 + 1.0)
}

#[derive(Debug, Clone, PartialEq)]
pub struct CaptureDecision {
    pub capture: bool,
    pub stratum: Stratum,
    pub reasons: Vec<String>,
    pub flags: Vec<String>,
    pub audit_sample: bool,
    pub audit_draw: Option<f64>,
    /// 1 for failure and uncertainty, 1/3 for an audited success; 0 for a
    /// stratum this mode does not sample.
    pub cohort_inclusion_probability: f64,
    /// Why nothing is captured (a mode, a stratum or a missing seed).
    pub skip_reason: Option<String>,
}

/// Pure: whether this boundary is captured under `mode`.
pub fn decide(
    mode: CaptureMode,
    class: &Classification,
    audit_seed: Option<&str>,
    audit_key: &str,
) -> CaptureDecision {
    let base = |capture: bool, p: f64, skip: Option<&str>| CaptureDecision {
        capture,
        stratum: class.stratum,
        reasons: class.reasons.clone(),
        flags: class.flags.clone(),
        audit_sample: false,
        audit_draw: None,
        cohort_inclusion_probability: p,
        skip_reason: skip.map(str::to_string),
    };
    if mode == CaptureMode::Off {
        return base(false, 0.0, Some("capture_off"));
    }
    match class.stratum {
        Stratum::OperationallyInvalid => base(false, 0.0, Some("operationally_invalid")),
        Stratum::Failure | Stratum::Uncertain => base(true, 1.0, None),
        Stratum::ApparentSuccess => {
            if mode != CaptureMode::ObservablePlusAudit {
                return base(false, 0.0, Some("success_stratum_not_sampled_in_this_mode"));
            }
            let Some(seed) = audit_seed.map(str::trim).filter(|s| !s.is_empty()) else {
                // No seed means no reproducible draw: skip rather than guess.
                return base(false, AUDIT_PROBABILITY, Some("no_audit_seed"));
            };
            let draw = audit_draw(seed, audit_key);
            let selected = draw < AUDIT_PROBABILITY;
            CaptureDecision {
                capture: selected,
                stratum: class.stratum,
                reasons: class.reasons.clone(),
                flags: class.flags.clone(),
                audit_sample: selected,
                audit_draw: Some(draw),
                cohort_inclusion_probability: AUDIT_PROBABILITY,
                skip_reason: (!selected).then(|| "audit_draw_not_selected".to_string()),
            }
        }
    }
}

static SEEN_BOUNDARIES: LazyLock<Mutex<HashSet<String>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

/// Only the FIRST boundary of a task trajectory is eligible for the cohort
/// (later sites need a separate cohort). `true` exactly once per `task_key`.
pub fn claim_first_boundary(task_key: &str) -> bool {
    SEEN_BOUNDARIES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(task_key.to_string())
}

/// The stable key of a task trajectory: the task contract text, the
/// experiment arm/block and the source repetition. Identical across a task's
/// own repetitions only in its text part, so repetitions draw independently.
pub fn task_key(task_text: &str, arm: &str, block: &str, repetition: &str) -> String {
    sha256_hex(format!("{task_text}\u{1e}{arm}\u{1e}{block}\u{1e}{repetition}").as_bytes())
}

// -- pins and branches -------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RolePin {
    pub provider: String,
    pub model: String,
}

impl RolePin {
    pub fn label(&self) -> String {
        format!("{}/{}", self.provider, self.model)
    }
}

/// The role pins in force at capture (names only; a role is pinned only when
/// BOTH its provider and model are set and non-empty, like every role map),
/// plus the model the first editing attempt actually ran on.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RecordedPins {
    pub roles: BTreeMap<String, RolePin>,
    pub first_attempt_worker: Option<RolePin>,
    pub first_attempt_role: Option<String>,
}

impl RecordedPins {
    /// Pure: read every [`PIN_ROLES`] pin through `get` (the config/environment
    /// in production, a map in tests).
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Self {
        let non_empty = |key: String| {
            get(&key)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        };
        let mut roles = BTreeMap::new();
        for role in PIN_ROLES {
            if let (Some(provider), Some(model)) =
                (non_empty(provider_key(role)), non_empty(model_key(role)))
            {
                roles.insert(role.to_string(), RolePin { provider, model });
            }
        }
        Self {
            roles,
            first_attempt_worker: None,
            first_attempt_role: None,
        }
    }
}

/// What a resumed run does at the checkpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Branch {
    /// Retain a legally retainable candidate, else `stop_unresolved`; no new
    /// model calls.
    Stop,
    /// One next attempt on the exact worker the first attempt ran on.
    ContinueSame,
    /// One next attempt on the alternative.
    ContinueWith(RolePin),
    /// The accepted policy's actual fallback action (the recorded escalation).
    Fallback,
}

impl Branch {
    pub fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim();
        match text {
            "stop" => return Ok(Branch::Stop),
            "continue_same" => return Ok(Branch::ContinueSame),
            "fallback" => return Ok(Branch::Fallback),
            _ => {}
        }
        let Some(rest) = text.strip_prefix("continue_with:") else {
            return Err(format!(
                "unknown branch '{text}': expected stop | continue_same | \
                 continue_with:<provider>/<model> | fallback"
            ));
        };
        let (provider, model) = rest
            .split_once('/')
            .ok_or_else(|| format!("branch '{text}': expected continue_with:<provider>/<model>"))?;
        let (provider, model) = (provider.trim(), model.trim());
        if provider.is_empty() || model.is_empty() {
            return Err(format!(
                "branch '{text}': provider and model must both be non-empty"
            ));
        }
        Ok(Branch::ContinueWith(RolePin {
            provider: provider.to_string(),
            model: model.to_string(),
        }))
    }

    /// The canonical spelling ([`Self::parse`] round-trips it).
    pub fn id(&self) -> String {
        match self {
            Branch::Stop => "stop".into(),
            Branch::ContinueSame => "continue_same".into(),
            Branch::ContinueWith(pin) => format!("continue_with:{}", pin.label()),
            Branch::Fallback => "fallback".into(),
        }
    }

    /// The kind without the alternative (`continue_with`), for support lists.
    pub fn kind(&self) -> &'static str {
        match self {
            Branch::Stop => "stop",
            Branch::ContinueSame => "continue_same",
            Branch::ContinueWith(_) => "continue_with",
            Branch::Fallback => "fallback",
        }
    }

    /// Whether the branch makes any editing model call.
    pub fn continues(&self) -> bool {
        !matches!(self, Branch::Stop)
    }
}

/// The pins a branch runs under, recorded in the branch manifest (F2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EffectivePins {
    /// Config/env key -> `Some(value)` to set, `None` to remove.
    pub env: BTreeMap<String, Option<String>>,
    /// The EDIT role pin in force.
    pub edit: Option<RolePin>,
    /// The escalation worker in force. A `continue_with` branch pins this to
    /// the alternative too, because the dispatch applies the escalation worker
    /// AFTER ordinary role resolution and would otherwise override the EDIT
    /// pin (and single-owner refuses a redispatch with no escalation worker).
    pub worker_escalation: Option<RolePin>,
    /// Auxiliary roles, pinned exactly as recorded at capture.
    pub auxiliaries: BTreeMap<String, RolePin>,
    pub makes_model_calls: bool,
    pub notes: Vec<String>,
}

/// Pure: the pins for `branch` over the pins recorded at capture.
///
/// - `stop`: no escalation worker at all, so neither the dispatch gate nor
///   single-owner's failure settlement can start another attempt.
/// - `continue_same`: EDIT and the escalation worker both pinned to the model
///   the first attempt ran on.
/// - `continue_with`: EDIT and the escalation worker both pinned to the
///   alternative (the escalation otherwise stays as the branch says: it IS the
///   continuation worker in the single-owner second slot).
/// - `fallback`: EDIT and the escalation worker as recorded.
///
/// Every other role is restored exactly as recorded; a role unset at capture
/// is removed, so a branch cannot inherit a stray value.
pub fn effective_pins(branch: &Branch, recorded: &RecordedPins) -> Result<EffectivePins, String> {
    let mut roles = recorded.roles.clone();
    let mut notes = Vec::new();
    let recorded_edit = recorded
        .roles
        .get("edit")
        .cloned()
        .or_else(|| recorded.first_attempt_worker.clone());
    let (edit, escalation): (Option<RolePin>, Option<RolePin>) = match branch {
        Branch::Stop => {
            notes.push("stop: escalation worker removed; no editing model can run".into());
            (recorded_edit, None)
        }
        Branch::ContinueSame => {
            let same = recorded.first_attempt_worker.clone().ok_or_else(|| {
                "continue_same needs the first attempt's worker, which the checkpoint did not record"
                    .to_string()
            })?;
            notes.push(format!(
                "continue_same: EDIT and escalation pinned to {}",
                same.label()
            ));
            (Some(same.clone()), Some(same))
        }
        Branch::ContinueWith(alt) => {
            notes.push(format!(
                "continue_with: EDIT and escalation pinned to {}",
                alt.label()
            ));
            if let Some(recorded_escalation) = recorded.roles.get("worker_escalation") {
                if recorded_escalation != alt {
                    notes.push(format!(
                        "recorded escalation {} replaced by the branch's alternative",
                        recorded_escalation.label()
                    ));
                }
            }
            (Some(alt.clone()), Some(alt.clone()))
        }
        Branch::Fallback => {
            let escalation = recorded
                .roles
                .get("worker_escalation")
                .cloned()
                .ok_or_else(|| {
                    "the checkpoint records no escalation worker, so the accepted policy has no \
                 fallback action to run"
                        .to_string()
                })?;
            notes.push(format!(
                "fallback: the accepted escalation {} as recorded",
                escalation.label()
            ));
            (recorded_edit, Some(escalation))
        }
    };
    match &edit {
        Some(pin) => {
            roles.insert("edit".into(), pin.clone());
        }
        None => {
            roles.remove("edit");
        }
    }
    match &escalation {
        Some(pin) => {
            roles.insert("worker_escalation".into(), pin.clone());
        }
        None => {
            roles.remove("worker_escalation");
        }
    }
    let mut env = BTreeMap::new();
    for role in PIN_ROLES {
        match roles.get(role) {
            Some(pin) => {
                env.insert(provider_key(role), Some(pin.provider.clone()));
                env.insert(model_key(role), Some(pin.model.clone()));
            }
            None => {
                env.insert(provider_key(role), None);
                env.insert(model_key(role), None);
            }
        }
    }
    let auxiliaries = roles
        .iter()
        .filter(|(role, _)| !matches!(role.as_str(), "edit" | "worker_escalation"))
        .map(|(role, pin)| (role.clone(), pin.clone()))
        .collect();
    Ok(EffectivePins {
        env,
        edit,
        worker_escalation: escalation,
        auxiliaries,
        makes_model_calls: branch.continues(),
        notes,
    })
}

/// Pure: whether the accepted fallback is a distinct action from `continue_same`
/// and the given alternative. When it is not distinct, its observation is the
/// existing branch's and a separate run adds nothing.
pub fn fallback_is_distinct(recorded: &RecordedPins, alternative: Option<&RolePin>) -> bool {
    let Some(escalation) = recorded.roles.get("worker_escalation") else {
        return false;
    };
    recorded.first_attempt_worker.as_ref() != Some(escalation) && alternative != Some(escalation)
}

/// Pure: the `fallback_action_id` the manifest freezes before branching.
pub fn fallback_action_id(recorded: &RecordedPins) -> String {
    match recorded.roles.get("worker_escalation") {
        Some(pin) => format!("continue_with:{}", pin.label()),
        None => "stop".to_string(),
    }
}

/// Pure: check that the process (after [`apply_pins_to_process`]) reads back
/// exactly the pins a branch asked for. `Err` lists every mismatch.
pub fn verify_pins_applied(
    pins: &EffectivePins,
    get: impl Fn(&str) -> Option<String>,
) -> Result<(), String> {
    let mut bad = Vec::new();
    for (key, want) in &pins.env {
        let got = get(key)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        if got != *want {
            bad.push(format!("{key}: wanted {want:?}, process reads {got:?}"));
        }
    }
    if bad.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "branch pins did not take effect: {}",
            bad.join("; ")
        ))
    }
}

/// Set or remove each pin in the process environment (the configuration reads
/// the environment before its file). Called once, at the start of a resumed
/// run, never by a test.
pub fn apply_pins_to_process(pins: &EffectivePins) {
    for (key, value) in &pins.env {
        match value {
            Some(v) => std::env::set_var(key, v),
            None => std::env::remove_var(key),
        }
    }
}

// -- allowances ----------------------------------------------------------------------

/// The exact remaining rules and balances at capture. The card metadata is
/// restored verbatim; this is the auditable view of what it holds, plus the
/// elapsed-time offsets a rebased clock needs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Allowances {
    pub captured_at: String,
    /// `metadata.budget` verbatim (`null` when the goal has none).
    pub budget: Value,
    pub attempt_cap: u64,
    pub attempt_count: u64,
    pub attempts_remaining: u64,
    pub single_owner_attempts: Option<u64>,
    /// `metadata.headless_dispatch_budget` verbatim (the coordinator-scoped
    /// dispatch usage), `null` when none.
    pub headless_dispatch_budget: Value,
    pub dispatch_remaining: Option<u64>,
    pub first_dispatched_at: Option<String>,
    pub dispatched_at: Option<String>,
    /// Seconds from the first dispatch to capture.
    pub elapsed_secs: Option<u64>,
    /// Seconds from the last dispatch to capture (the last attempt's span).
    pub last_attempt_secs: Option<u64>,
    pub wallclock_cap_secs: Option<u64>,
    pub wall_remaining_secs: Option<u64>,
    pub token_budget: Option<u64>,
    pub spent_tokens: Option<u64>,
    pub spent_tokens_reason: Option<String>,
    pub tokens_remaining: Option<u64>,
    /// Consumed-once flags and counters, verbatim, when present.
    pub flags: BTreeMap<String, Value>,
    /// The prefix's ledger totals (cost and the exact call ids), `null` when
    /// the ledger could not be read.
    pub prefix_ledger: Value,
}

const FLAG_KEYS: [&str; 8] = [
    "worker_escalated",
    "acceptance_escalation_requested",
    "review_send_back_count",
    "worker_fallback_used",
    "zero_progress_escalation_used",
    "headless_recovery",
    "single_owner_execution_failure",
    "attempt_ends",
];

fn parse_ts(meta: &Value, key: &str) -> Option<DateTime<Utc>> {
    meta.get(key)
        .and_then(Value::as_str)
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|t| t.with_timezone(&Utc))
}

/// Pure: the allowances a goal card holds at `now`. `spent_tokens` is the
/// token accounting (`Err` carries why it is unknown).
pub fn allowances_from_meta(
    meta: &Value,
    now: DateTime<Utc>,
    spent_tokens: Result<u64, String>,
    prefix_ledger: Value,
) -> Allowances {
    let budget = crate::goal_transition::goal_budget(meta);
    let attempt_count = meta
        .get("attempt_count")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let first = parse_ts(meta, "first_dispatched_at");
    let last = parse_ts(meta, "dispatched_at");
    let elapsed_secs = first.map(|t| (now - t).num_seconds().max(0) as u64);
    let last_attempt_secs = last.map(|t| (now - t).num_seconds().max(0) as u64);
    let usage = meta
        .get("headless_dispatch_budget")
        .cloned()
        .unwrap_or(Value::Null);
    let dispatch_remaining = usage.as_object().map(|u| {
        let count = u.get("dispatch_count").and_then(Value::as_u64).unwrap_or(0);
        let limit = u
            .get("automatic_limit")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            .saturating_add(
                u.get("approved_extra_dispatches")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
            );
        limit.saturating_sub(count)
    });
    let (spent, spent_reason) = match spent_tokens {
        Ok(n) => (Some(n), None),
        Err(why) => (None, Some(why)),
    };
    let mut flags = BTreeMap::new();
    for key in FLAG_KEYS {
        if let Some(v) = meta.get(key).filter(|v| !v.is_null()) {
            flags.insert(key.to_string(), v.clone());
        }
    }
    Allowances {
        captured_at: now.to_rfc3339(),
        budget: meta.get("budget").cloned().unwrap_or(Value::Null),
        attempt_cap: budget.attempt_cap,
        attempt_count,
        attempts_remaining: budget.attempt_cap.saturating_sub(attempt_count),
        single_owner_attempts: meta.get("single_owner_attempts").and_then(Value::as_u64),
        headless_dispatch_budget: usage,
        dispatch_remaining,
        first_dispatched_at: first.map(|t| t.to_rfc3339()),
        dispatched_at: last.map(|t| t.to_rfc3339()),
        elapsed_secs,
        last_attempt_secs,
        wallclock_cap_secs: budget.wallclock_cap_secs,
        wall_remaining_secs: budget
            .wallclock_cap_secs
            .zip(elapsed_secs)
            .map(|(cap, spent)| cap.saturating_sub(spent)),
        token_budget: budget.token_budget,
        spent_tokens: spent,
        spent_tokens_reason: spent_reason,
        tokens_remaining: budget
            .token_budget
            .zip(spent)
            .map(|(cap, spent)| cap.saturating_sub(spent)),
        flags,
        prefix_ledger,
    }
}

impl Allowances {
    /// Whether these allowances can be restored exactly. A token budget needs
    /// the prior worker sessions' accumulated totals, which a fresh state does
    /// not hold; restoring would either reset the balance or fail the budget
    /// check, so the checkpoint is not continuable (a required unknown balance
    /// blocks eligibility).
    pub fn continuation_blocker(&self) -> Option<String> {
        if self.token_budget.is_some() {
            return Some(
                "token_budget_is_set_and_prior_worker_sessions_cannot_be_restored".to_string(),
            );
        }
        None
    }
}

/// Pure: restore `a` into the card metadata for a branch starting at `now`.
///
/// - The consumed counters and flags are already in `meta` (it is the captured
///   card); nothing is reset and no fresh budget is minted.
/// - Elapsed-time enforcement is rebased: `first_dispatched_at` and
///   `dispatched_at` are set so the elapsed and last-attempt spans equal the
///   captured ones at `now`. Archive and scheduler waiting is not charged.
/// - The coordinator-scoped dispatch usage is re-scoped to the new coordinator
///   session with its count intact (a new session must not reset the count).
/// - The stale dispatch claim is dropped.
///
/// Returns notes describing what was done.
pub fn apply_allowances(
    meta: &mut Value,
    a: &Allowances,
    now: DateTime<Utc>,
    coordinator_session_id: &str,
) -> Vec<String> {
    let mut notes = Vec::new();
    let Some(obj) = meta.as_object_mut() else {
        return vec!["metadata is not an object; nothing restored".to_string()];
    };
    if let Some(elapsed) = a.elapsed_secs {
        let first = now - chrono::Duration::seconds(elapsed as i64);
        obj.insert("first_dispatched_at".into(), json!(first.to_rfc3339()));
        notes.push(format!("first_dispatched_at rebased to {elapsed}s ago"));
    }
    if let Some(last) = a.last_attempt_secs {
        let at = now - chrono::Duration::seconds(last as i64);
        obj.insert("dispatched_at".into(), json!(at.to_rfc3339()));
        notes.push(format!("dispatched_at rebased to {last}s ago"));
    }
    if let Some(usage) = obj
        .get_mut("headless_dispatch_budget")
        .and_then(Value::as_object_mut)
    {
        usage.insert(
            "coordinator_session_id".into(),
            json!(coordinator_session_id),
        );
        notes.push("dispatch usage re-scoped to the new coordinator, count kept".into());
    }
    if obj.remove("dispatch_claim_id").is_some() {
        notes.push("stale dispatch claim dropped".into());
    }
    notes
}

// -- scrub and remap -----------------------------------------------------------------

/// Whether a metadata key names a credential. Exact shapes only: `token_budget`
/// and `*_tokens` are accounting, not secrets.
pub fn is_secret_key(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    if n.contains("secret")
        || n.contains("password")
        || n.contains("passwd")
        || n.contains("api_key")
        || n.contains("apikey")
        || n.contains("credential")
        || n.contains("keychain")
        || n.contains("bearer")
        || n.contains("private_key")
    {
        return true;
    }
    n == "token"
        || n.ends_with("_token")
        || n.ends_with("access_token")
        || n.ends_with("auth_token")
        || n.ends_with("refresh_token")
}

/// Top-level card keys whose text is the benchmark's own public task text.
/// They are not redacted, because redaction would alter the task the branch
/// is run on.
pub const REDACTION_EXEMPT_KEYS: [&str; 2] = ["original_task_contract", "task_contract"];

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScrubReport {
    pub removed_secret_keys: usize,
    pub changed_strings: usize,
}

/// Remove credential-named keys and redact secret-shaped strings (the harness's
/// own `redact_secrets`), reporting how many of each so any alteration is
/// visible. `exempt` top-level keys are only key-scrubbed.
pub fn scrub_value(
    value: &mut Value,
    redact: &dyn Fn(&str) -> String,
    exempt: &[&str],
) -> ScrubReport {
    fn walk(value: &mut Value, redact: &dyn Fn(&str) -> String, report: &mut ScrubReport) {
        match value {
            Value::Object(map) => {
                let secret: Vec<String> =
                    map.keys().filter(|k| is_secret_key(k)).cloned().collect();
                for key in secret {
                    map.remove(&key);
                    report.removed_secret_keys += 1;
                }
                for child in map.values_mut() {
                    walk(child, redact, report);
                }
            }
            Value::Array(items) => {
                for child in items {
                    walk(child, redact, report);
                }
            }
            Value::String(text) => {
                let redacted = redact(text);
                if redacted != *text {
                    report.changed_strings += 1;
                    *text = redacted;
                }
            }
            _ => {}
        }
    }
    let mut report = ScrubReport::default();
    match value {
        Value::Object(map) => {
            let secret: Vec<String> = map.keys().filter(|k| is_secret_key(k)).cloned().collect();
            for key in secret {
                map.remove(&key);
                report.removed_secret_keys += 1;
            }
            for (key, child) in map.iter_mut() {
                if exempt.contains(&key.as_str()) {
                    // Key-scrub only: walk with an identity redactor.
                    let identity = |s: &str| s.to_string();
                    walk(child, &identity, &mut report);
                } else {
                    walk(child, redact, &mut report);
                }
            }
        }
        other => walk(other, redact, &mut report),
    }
    report
}

/// Replace every `old` substring with `new` in every string of `value`,
/// longest `old` first, so a path remap never half-applies.
pub fn remap_strings(value: &mut Value, pairs: &[(String, String)]) {
    let mut sorted: Vec<&(String, String)> = pairs.iter().filter(|(o, _)| !o.is_empty()).collect();
    sorted.sort_by_key(|(old, _)| std::cmp::Reverse(old.len()));
    fn walk(value: &mut Value, pairs: &[&(String, String)]) {
        match value {
            Value::String(text) => {
                for (old, new) in pairs {
                    if text.contains(old.as_str()) {
                        *text = text.replace(old.as_str(), new);
                    }
                }
            }
            Value::Array(items) => items.iter_mut().for_each(|v| walk(v, pairs)),
            Value::Object(map) => map.values_mut().for_each(|v| walk(v, pairs)),
            _ => {}
        }
    }
    walk(value, &sorted);
}

// -- meta, ids, verification ------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PayloadEntry {
    /// Path relative to the checkpoint directory.
    pub path: String,
    pub sha256: String,
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CheckpointMeta {
    pub schema: String,
    pub checkpoint_id: String,
    /// Unique per observation; the id above is content identity.
    pub source_occurrence_id: String,
    pub created_at: String,
    pub boundary: String,
    /// Where the hook sits: `plan_landing` or `single_owner_no_diff`.
    pub boundary_site: String,
    pub stratum: Stratum,
    pub trigger_reasons: Vec<String>,
    pub trigger_flags: Vec<String>,
    pub audit_sample: bool,
    pub audit_draw: Option<f64>,
    pub cohort_inclusion_probability: f64,
    pub capture_mode: CaptureMode,
    pub task_key: String,
    /// The inputs the id hashes besides the payloads (task, arm, block,
    /// repetition, base commit, boundary, policy).
    pub identity: Value,
    pub goal_id: String,
    pub experiment: Value,
    pub pipeline_mode: String,
    pub policy_version: String,
    pub inventory_snapshot_id: Option<String>,
    pub price_snapshot_id: String,
    pub provider_rng_seed: Option<String>,
    pub provider_rng_seed_reason: Option<String>,
    pub base_commit: String,
    pub trunk_branch: Option<String>,
    pub trunk_tip: String,
    pub workspace_root: String,
    pub goal_worktree: String,
    /// The goal branch the worktree has checked out (`None` when detached).
    pub goal_branch: Option<String>,
    pub goal_head: String,
    /// Every `refs/heads/goal/*` branch bundled (the candidate pool's tips).
    pub goal_branches: Vec<String>,
    /// Hash of `git diff --binary HEAD` in the goal worktree at capture.
    pub uncommitted_patch_sha256: String,
    pub untracked_files: Vec<String>,
    pub untracked_skipped: Vec<String>,
    pub journal_cutoff: Value,
    pub session_provider: Option<String>,
    pub session_model: Option<String>,
    pub goal_state: Option<String>,
    pub fallback_action_id: String,
    /// What single-owner's failure settlement stores for the second slot
    /// (`{kind, summary}`), when this boundary has one.
    pub continuation_evidence: Option<Value>,
    pub resumable: bool,
    pub resumable_reasons: Vec<String>,
    pub branches_supported: Vec<String>,
    pub pins: RecordedPins,
    pub scrub: ScrubReport,
    pub payloads: BTreeMap<String, PayloadEntry>,
}

/// Pure: the content-addressed id. Hashes the identity inputs and every
/// payload's hash by name; excludes the id itself, `meta.json`, the occurrence
/// id and `checksums.json`. The same inputs always give the same id.
pub fn checkpoint_id(identity: &Value, payload_hashes: &BTreeMap<String, String>) -> String {
    let canonical = json!({
        "v": 1,
        "identity": identity,
        "payloads": payload_hashes,
    });
    let text = serde_json::to_string(&canonical).unwrap_or_default();
    let digest = sha256_hex(text.as_bytes());
    format!("ckpt-{}", digest.get(..24).unwrap_or(&digest))
}

fn payload_hashes(payloads: &BTreeMap<String, PayloadEntry>) -> BTreeMap<String, String> {
    payloads
        .iter()
        .map(|(name, entry)| (name.clone(), entry.sha256.clone()))
        .collect()
}

pub fn sha256_file(path: &Path) -> std::io::Result<(String, u64)> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1 << 16];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
        total += n as u64;
    }
    Ok((hex::encode(hasher.finalize()), total))
}

fn walk_files(root: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(root)? {
        let entry = entry?;
        let path = entry.path();
        out.push(path.clone());
        if entry.file_type()?.is_dir() {
            walk_files(&path, out)?;
        }
    }
    Ok(())
}

/// Entries inside `dir` whose name `tools/post-run.sh` would delete (F4).
pub fn stripped_names_present(dir: &Path) -> Vec<PathBuf> {
    let mut all = Vec::new();
    if walk_files(dir, &mut all).is_err() {
        return Vec::new();
    }
    all.into_iter()
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| STRIPPED_NAMES.contains(&n))
        })
        .collect()
}

/// Verify a sealed checkpoint directory: the schema, every payload's hash and
/// size, the id recomputed from content, the directory name, and that nothing
/// inside would be removed by the strip. Resume fails closed on any `Err`.
pub fn verify_dir(dir: &Path) -> Result<CheckpointMeta, String> {
    let meta_text = std::fs::read_to_string(dir.join("meta.json"))
        .map_err(|e| format!("cannot read {}/meta.json: {e}", dir.display()))?;
    let meta: CheckpointMeta = serde_json::from_str(&meta_text)
        .map_err(|e| format!("{}/meta.json is not a checkpoint: {e}", dir.display()))?;
    if meta.schema != SCHEMA {
        return Err(format!(
            "checkpoint schema '{}' is not supported (want '{SCHEMA}')",
            meta.schema
        ));
    }
    let dir_name = dir.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if dir_name != meta.checkpoint_id {
        return Err(format!(
            "directory '{dir_name}' does not match checkpoint id '{}'",
            meta.checkpoint_id
        ));
    }
    for (name, entry) in &meta.payloads {
        let path = dir.join(&entry.path);
        let (sha, bytes) = sha256_file(&path)
            .map_err(|e| format!("payload '{name}' ({}): {e}", path.display()))?;
        if sha != entry.sha256 || bytes != entry.bytes {
            return Err(format!(
                "payload '{name}' does not match its recorded hash or size"
            ));
        }
    }
    let recomputed = checkpoint_id(&meta.identity, &payload_hashes(&meta.payloads));
    if recomputed != meta.checkpoint_id {
        return Err(format!(
            "checkpoint id {} does not match its content ({recomputed})",
            meta.checkpoint_id
        ));
    }
    let hazards = stripped_names_present(dir);
    if !hazards.is_empty() {
        return Err(format!(
            "checkpoint holds entries the post-run strip would delete: {}",
            hazards
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    Ok(meta)
}

/// Read `card.json`'s `metadata_json` back from a verified checkpoint.
pub fn load_card(dir: &Path) -> Result<Value, String> {
    let text = std::fs::read_to_string(dir.join("card.json"))
        .map_err(|e| format!("cannot read card.json: {e}"))?;
    serde_json::from_str(&text).map_err(|e| format!("card.json: {e}"))
}

pub fn load_allowances(dir: &Path) -> Result<Allowances, String> {
    let text = std::fs::read_to_string(dir.join("allowances.json"))
        .map_err(|e| format!("cannot read allowances.json: {e}"))?;
    serde_json::from_str(&text).map_err(|e| format!("allowances.json: {e}"))
}

/// Everything [`seal`] needs besides the payload files already written into
/// `tmp_dir`.
pub struct SealInput {
    /// A fresh directory under the checkpoints root holding the payload files.
    pub tmp_dir: PathBuf,
    /// The checkpoints root (`<task-run>/checkpoints`).
    pub root: PathBuf,
    /// Payload name -> path relative to `tmp_dir`.
    pub payload_files: BTreeMap<String, String>,
    /// A meta with everything but `checkpoint_id`, `payloads`, `identity`.
    pub meta: CheckpointMeta,
    pub identity: Value,
}

/// Hash the payloads, derive the content id, write `meta.json` and
/// `checksums.json`, then atomically rename `tmp_dir` to `<root>/<id>`.
/// Refuses a directory the strip would damage, one over the byte quota, and an
/// id that already exists.
pub fn seal(input: SealInput, max_bytes: u64) -> Result<CheckpointMeta, String> {
    let SealInput {
        tmp_dir,
        root,
        payload_files,
        mut meta,
        identity,
    } = input;
    let hazards = stripped_names_present(&tmp_dir);
    if !hazards.is_empty() {
        return Err(format!(
            "payload names collide with the post-run strip: {}",
            hazards
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    let mut payloads = BTreeMap::new();
    let mut total = 0u64;
    for (name, rel) in &payload_files {
        let (sha256, bytes) = sha256_file(&tmp_dir.join(rel))
            .map_err(|e| format!("cannot hash payload '{name}': {e}"))?;
        total = total.saturating_add(bytes);
        payloads.insert(
            name.clone(),
            PayloadEntry {
                path: rel.clone(),
                sha256,
                bytes,
            },
        );
    }
    if total > max_bytes {
        return Err(format!(
            "checkpoint is {total} bytes, over the {max_bytes}-byte quota; recorded as missing \
             data, not captured as a smaller patch"
        ));
    }
    let id = checkpoint_id(&identity, &payload_hashes(&payloads));
    meta.checkpoint_id = id.clone();
    meta.identity = identity;
    meta.payloads = payloads;
    let meta_text = serde_json::to_string_pretty(&meta).map_err(|e| e.to_string())?;
    std::fs::write(tmp_dir.join("meta.json"), meta_text).map_err(|e| e.to_string())?;
    let checksums: BTreeMap<&String, &String> = meta
        .payloads
        .iter()
        .map(|(name, entry)| (name, &entry.sha256))
        .collect();
    std::fs::write(
        tmp_dir.join("checksums.json"),
        serde_json::to_string_pretty(&checksums).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    let final_dir = root.join(&id);
    if final_dir.exists() {
        return Err(format!("checkpoint {id} already exists"));
    }
    std::fs::rename(&tmp_dir, &final_dir).map_err(|e| format!("cannot seal {id}: {e}"))?;
    Ok(meta)
}

/// The byte quota in force (env override, else the default).
pub fn max_bytes_from(get: impl Fn(&str) -> Option<String>) -> u64 {
    get(MAX_BYTES_ENV)
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(DEFAULT_MAX_BYTES)
}

// -- git and archive IO ------------------------------------------------------------------

async fn run_bytes(program: &str, dir: Option<&Path>, args: &[String]) -> Result<Vec<u8>, String> {
    let mut command = tokio::process::Command::new(program);
    if program == "git" {
        if let Some(dir) = dir {
            command.arg("-C").arg(dir);
        }
        command.env("GIT_TERMINAL_PROMPT", "0");
    } else if let Some(dir) = dir {
        command.current_dir(dir);
    }
    command.args(args).kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(600), command.output())
        .await
        .map_err(|_| format!("{program} {} timed out", args.join(" ")))?
        .map_err(|e| format!("cannot run {program}: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "{program} {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(output.stdout)
}

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|s| s.to_string()).collect()
}

async fn git_bytes(dir: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    run_bytes("git", Some(dir), &strings(args)).await
}

async fn git_text(dir: &Path, args: &[&str]) -> Result<String, String> {
    Ok(String::from_utf8_lossy(&git_bytes(dir, args).await?)
        .trim()
        .to_string())
}

/// `git diff --binary <base> <tip>` in `dir`: one candidate's patch against the
/// base, byte-exact (binary hunks included).
pub async fn diff_binary(dir: &Path, base: &str, tip: &str) -> Result<Vec<u8>, String> {
    git_bytes(dir, &["diff", "--binary", base, tip]).await
}

/// Whether `text` is a full 40- or 64-hex object id (safe as a file name).
pub fn is_object_id(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|b| b.is_ascii_hexdigit())
}

fn safe_relative(path: &str) -> bool {
    let p = Path::new(path);
    !path.is_empty()
        && p.is_relative()
        && p.components().all(|c| match c {
            Component::Normal(name) => name != ".git",
            _ => false,
        })
}

/// What [`write_repo_payloads`] found and wrote.
#[derive(Debug, Clone, PartialEq)]
pub struct RepoPayload {
    pub repo_root: PathBuf,
    pub trunk_branch: Option<String>,
    pub trunk_tip: String,
    pub goal_branch: Option<String>,
    pub goal_head: String,
    pub goal_branches: Vec<String>,
    pub uncommitted_patch_sha256: String,
    pub untracked_files: Vec<String>,
    pub untracked_skipped: Vec<String>,
}

/// Write `repo.bundle` (every bundled ref, exact commits, no live-repo ref is
/// created) and `tree.tar.zst` (the goal worktree's uncommitted patch and
/// untracked files) into `dest`.
///
/// The bundle holds the trunk branch and every `goal_branches` ref that exists,
/// with their full history, so the base commit and every candidate tip keep
/// their exact shas and a fresh repository can be rebuilt from it alone. The
/// live workspace is only read.
pub async fn write_repo_payloads(
    dest: &Path,
    worktree: &Path,
    goal_branches: &[String],
) -> Result<RepoPayload, String> {
    let common = git_text(
        worktree,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .await?;
    let common = PathBuf::from(common);
    let repo_root = if common.file_name().and_then(|n| n.to_str()) == Some(".git") {
        common
            .parent()
            .map(Path::to_path_buf)
            .ok_or("the repository has no working tree root")?
    } else {
        return Err(format!(
            "unsupported repository layout (git dir {}); expected <root>/.git",
            common.display()
        ));
    };
    let trunk_branch = git_text(&repo_root, &["symbolic-ref", "-q", "--short", "HEAD"])
        .await
        .ok()
        .filter(|b| !b.is_empty());
    let trunk_tip = git_text(&repo_root, &["rev-parse", "HEAD"]).await?;
    let goal_branch = git_text(worktree, &["symbolic-ref", "-q", "--short", "HEAD"])
        .await
        .ok()
        .filter(|b| !b.is_empty());
    let goal_head = git_text(worktree, &["rev-parse", "HEAD"]).await?;

    let mut refs: Vec<String> = Vec::new();
    if let Some(trunk) = &trunk_branch {
        refs.push(format!("refs/heads/{trunk}"));
    }
    let mut bundled_goal_branches: Vec<String> = Vec::new();
    let mut wanted: Vec<String> = goal_branches.to_vec();
    if let Some(current) = &goal_branch {
        wanted.push(current.clone());
    }
    wanted.sort();
    wanted.dedup();
    for branch in wanted {
        let full = format!("refs/heads/{branch}");
        if git_bytes(&repo_root, &["rev-parse", "--verify", "-q", full.as_str()])
            .await
            .is_ok()
            && !refs.contains(&full)
        {
            refs.push(full);
            bundled_goal_branches.push(branch);
        }
    }
    if refs.is_empty() {
        return Err("no ref to bundle".to_string());
    }
    let bundle = dest.join("repo.bundle");
    let mut args = vec!["bundle".to_string(), "create".to_string()];
    args.push(bundle.to_string_lossy().into_owned());
    args.extend(refs);
    run_bytes("git", Some(&repo_root), &args).await?;

    // The delta: the tracked changes against HEAD, plus the untracked files.
    let patch = git_bytes(worktree, &["diff", "--binary", "HEAD"]).await?;
    let untracked_raw = git_bytes(
        worktree,
        &["ls-files", "--others", "--exclude-standard", "-z"],
    )
    .await?;
    let stage = dest.join("stage");
    let untracked_dir = stage.join("untracked");
    std::fs::create_dir_all(&untracked_dir).map_err(|e| e.to_string())?;
    std::fs::write(stage.join("uncommitted.patch"), &patch).map_err(|e| e.to_string())?;
    let mut untracked_files = Vec::new();
    let mut untracked_skipped = Vec::new();
    for raw in untracked_raw.split(|b| *b == 0).filter(|s| !s.is_empty()) {
        let rel = String::from_utf8_lossy(raw).into_owned();
        if !safe_relative(&rel) {
            untracked_skipped.push(format!("{rel}: unsafe path"));
            continue;
        }
        let src = worktree.join(&rel);
        let meta = match std::fs::symlink_metadata(&src) {
            Ok(m) => m,
            Err(e) => {
                untracked_skipped.push(format!("{rel}: {e}"));
                continue;
            }
        };
        if meta.is_dir() {
            continue;
        }
        if meta.len() > MAX_UNTRACKED_FILE_BYTES {
            untracked_skipped.push(format!("{rel}: {} bytes over the per-file cap", meta.len()));
            continue;
        }
        let target = untracked_dir.join(&rel);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        if meta.file_type().is_symlink() {
            match std::fs::read_link(&src) {
                Ok(link) => {
                    #[cfg(unix)]
                    std::os::unix::fs::symlink(link, &target).map_err(|e| e.to_string())?;
                    #[cfg(not(unix))]
                    {
                        let _ = link;
                        untracked_skipped.push(format!("{rel}: symlink on a non-unix host"));
                        continue;
                    }
                }
                Err(e) => {
                    untracked_skipped.push(format!("{rel}: {e}"));
                    continue;
                }
            }
        } else {
            std::fs::copy(&src, &target).map_err(|e| format!("{rel}: {e}"))?;
        }
        untracked_files.push(rel);
    }
    untracked_files.sort();
    std::fs::write(
        stage.join("untracked.list"),
        untracked_files.join("\n").as_bytes(),
    )
    .map_err(|e| e.to_string())?;
    let tar_path = dest.join("tree.tar");
    run_bytes(
        "tar",
        None,
        &[
            "-cf".to_string(),
            tar_path.to_string_lossy().into_owned(),
            "-C".to_string(),
            stage.to_string_lossy().into_owned(),
            ".".to_string(),
        ],
    )
    .await?;
    run_bytes(
        "zstd",
        None,
        &[
            "-q".to_string(),
            "-f".to_string(),
            "-o".to_string(),
            dest.join("tree.tar.zst").to_string_lossy().into_owned(),
            tar_path.to_string_lossy().into_owned(),
        ],
    )
    .await
    .map_err(|e| format!("zstd is required to write tree.tar.zst: {e}"))?;
    let _ = std::fs::remove_file(&tar_path);
    let _ = std::fs::remove_dir_all(&stage);
    Ok(RepoPayload {
        repo_root,
        trunk_branch,
        trunk_tip,
        goal_branch,
        goal_head,
        goal_branches: bundled_goal_branches,
        uncommitted_patch_sha256: sha256_hex(&patch),
        untracked_files,
        untracked_skipped,
    })
}

/// What [`restore_workspace`] rebuilt.
#[derive(Debug, Clone, PartialEq)]
pub struct RestoredPaths {
    pub workspace_root: PathBuf,
    pub goal_worktree: PathBuf,
    /// Old path prefix -> new, for [`remap_strings`] over the card.
    pub remap: Vec<(String, String)>,
}

/// Rebuild the workspace for a branch in `dest_root` (empty or absent): a
/// fresh repository from `repo.bundle` at the captured trunk tip, a worktree
/// for the goal branch at the captured head, then the uncommitted patch and
/// untracked files from `tree.tar.zst`. Checks the trunk tip, the goal head and
/// (for the delta) the re-measured `git diff --binary HEAD` hash against the
/// capture, so a restore that differs from the captured state fails closed.
pub async fn restore_workspace(
    checkpoint_dir: &Path,
    meta: &CheckpointMeta,
    dest_root: &Path,
) -> Result<RestoredPaths, String> {
    if dest_root.exists() {
        let mut entries = std::fs::read_dir(dest_root).map_err(|e| e.to_string())?;
        if entries.next().is_some() {
            return Err(format!(
                "{} is not empty; a branch restores into a fresh workspace",
                dest_root.display()
            ));
        }
    } else {
        std::fs::create_dir_all(dest_root).map_err(|e| e.to_string())?;
    }
    let trunk = meta
        .trunk_branch
        .as_deref()
        .ok_or("the checkpoint records a detached trunk; it cannot be restored")?;
    let bundle = checkpoint_dir.join("repo.bundle");
    run_bytes(
        "git",
        None,
        &[
            "init".to_string(),
            "-q".to_string(),
            "-b".to_string(),
            trunk.to_string(),
            dest_root.to_string_lossy().into_owned(),
        ],
    )
    .await?;
    for (key, value) in [
        ("user.name", "permagent-checkpoint"),
        ("user.email", "checkpoint@localhost"),
    ] {
        git_bytes(dest_root, &["config", key, value]).await?;
    }
    let bundle_arg = bundle.to_string_lossy().into_owned();
    git_bytes(
        dest_root,
        &[
            "fetch",
            "-q",
            "--update-head-ok",
            bundle_arg.as_str(),
            "+refs/heads/*:refs/heads/*",
        ],
    )
    .await?;
    git_bytes(dest_root, &["reset", "-q", "--hard", "HEAD"]).await?;
    let tip = git_text(dest_root, &["rev-parse", "HEAD"]).await?;
    if tip != meta.trunk_tip {
        return Err(format!(
            "restored trunk tip {tip} differs from the captured {}",
            meta.trunk_tip
        ));
    }

    // Path remap: the workspace and its sibling goal-worktree directory.
    let old_root = PathBuf::from(&meta.workspace_root);
    let mut remap = vec![(
        meta.workspace_root.clone(),
        dest_root.to_string_lossy().into_owned(),
    )];
    if let (Some(old_parent), Some(new_parent)) = (old_root.parent(), dest_root.parent()) {
        remap.push((
            old_parent.to_string_lossy().into_owned(),
            new_parent.to_string_lossy().into_owned(),
        ));
    }
    let mut mapped = Value::String(meta.goal_worktree.clone());
    remap_strings(&mut mapped, &remap);
    let goal_worktree = PathBuf::from(mapped.as_str().unwrap_or_default());
    if goal_worktree.as_os_str().is_empty() || goal_worktree.exists() {
        return Err(format!(
            "cannot place the goal worktree at {}",
            goal_worktree.display()
        ));
    }
    if let Some(parent) = goal_worktree.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let wt = goal_worktree.to_string_lossy().into_owned();
    match &meta.goal_branch {
        Some(branch) => {
            git_bytes(
                dest_root,
                &["worktree", "add", "-q", wt.as_str(), branch.as_str()],
            )
            .await?
        }
        None => {
            git_bytes(
                dest_root,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "--detach",
                    wt.as_str(),
                    meta.goal_head.as_str(),
                ],
            )
            .await?
        }
    };
    let head = git_text(&goal_worktree, &["rev-parse", "HEAD"]).await?;
    if head != meta.goal_head {
        return Err(format!(
            "restored goal head {head} differs from the captured {}",
            meta.goal_head
        ));
    }

    // The delta.
    let stage = checkpoint_dir.join(".restore-stage");
    let _ = std::fs::remove_dir_all(&stage);
    std::fs::create_dir_all(&stage).map_err(|e| e.to_string())?;
    let result = apply_delta(checkpoint_dir, meta, &goal_worktree, &stage).await;
    let _ = std::fs::remove_dir_all(&stage);
    result?;
    Ok(RestoredPaths {
        workspace_root: dest_root.to_path_buf(),
        goal_worktree,
        remap,
    })
}

async fn apply_delta(
    checkpoint_dir: &Path,
    meta: &CheckpointMeta,
    goal_worktree: &Path,
    stage: &Path,
) -> Result<(), String> {
    let tar_path = stage.join("tree.tar");
    run_bytes(
        "zstd",
        None,
        &[
            "-q".to_string(),
            "-d".to_string(),
            "-f".to_string(),
            "-o".to_string(),
            tar_path.to_string_lossy().into_owned(),
            checkpoint_dir
                .join("tree.tar.zst")
                .to_string_lossy()
                .into_owned(),
        ],
    )
    .await?;
    let extracted = stage.join("x");
    std::fs::create_dir_all(&extracted).map_err(|e| e.to_string())?;
    run_bytes(
        "tar",
        None,
        &[
            "-xf".to_string(),
            tar_path.to_string_lossy().into_owned(),
            "-C".to_string(),
            extracted.to_string_lossy().into_owned(),
        ],
    )
    .await?;
    let patch_path = extracted.join("uncommitted.patch");
    let patch = std::fs::read(&patch_path).map_err(|e| format!("uncommitted.patch: {e}"))?;
    if !patch.is_empty() {
        let patch_arg = patch_path.to_string_lossy().into_owned();
        git_bytes(
            goal_worktree,
            &[
                "apply",
                "--binary",
                "--whitespace=nowarn",
                patch_arg.as_str(),
            ],
        )
        .await?;
    }
    for rel in &meta.untracked_files {
        if !safe_relative(rel) {
            return Err(format!("unsafe untracked path '{rel}' in the checkpoint"));
        }
        let src = extracted.join("untracked").join(rel);
        let dst = goal_worktree.join(rel);
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let meta_src = std::fs::symlink_metadata(&src).map_err(|e| format!("{rel}: {e}"))?;
        if meta_src.file_type().is_symlink() {
            #[cfg(unix)]
            {
                let link = std::fs::read_link(&src).map_err(|e| e.to_string())?;
                std::os::unix::fs::symlink(link, &dst).map_err(|e| e.to_string())?;
            }
        } else {
            std::fs::copy(&src, &dst).map_err(|e| format!("{rel}: {e}"))?;
        }
    }
    // The restored tracked delta must be the captured one.
    let again = git_bytes(goal_worktree, &["diff", "--binary", "HEAD"]).await?;
    if sha256_hex(&again) != meta.uncommitted_patch_sha256 {
        return Err("the restored uncommitted delta differs from the captured one".to_string());
    }
    Ok(())
}

// -- the branch run ------------------------------------------------------------------------

/// The branch a resumed process was asked for, from the environment
/// [`prepare_branch_run`] set.
pub fn resume_request() -> Option<(PathBuf, String)> {
    let dir = std::env::var(RESUME_DIR_ENV)
        .ok()
        .filter(|v| !v.trim().is_empty())?;
    let branch = std::env::var(RESUME_BRANCH_ENV)
        .ok()
        .filter(|v| !v.trim().is_empty())?;
    Some((PathBuf::from(dir), branch))
}

/// A prepared branch run.
#[derive(Debug, Clone)]
pub struct BranchPlan {
    pub dir: PathBuf,
    pub meta: CheckpointMeta,
    pub branch: Branch,
    pub pins: EffectivePins,
}

/// The branch manifest a run writes: what was asked and what was in force.
pub fn branch_manifest(meta: &CheckpointMeta, branch: &Branch, pins: &EffectivePins) -> Value {
    json!({
        "schema": "permagent.checkpoint.branch.v1",
        "checkpoint_id": meta.checkpoint_id,
        "source_occurrence_id": meta.source_occurrence_id,
        "branch_id": branch.id(),
        "branch_kind": branch.kind(),
        "stratum": meta.stratum.as_str(),
        "cohort_inclusion_probability": meta.cohort_inclusion_probability,
        "branch_inclusion_probability": 1.0,
        "selection_probability": 1.0,
        "audit_sample": meta.audit_sample,
        "fallback_action_id": meta.fallback_action_id,
        "makes_model_calls": pins.makes_model_calls,
        "effective_pins": {
            "edit": pins.edit,
            "worker_escalation": pins.worker_escalation,
            "auxiliaries": pins.auxiliaries,
            "env": pins.env,
            "notes": pins.notes,
        },
        "policy_version": meta.policy_version,
        "inventory_snapshot_id": meta.inventory_snapshot_id,
        "price_snapshot_id": meta.price_snapshot_id,
        "started_at": Utc::now().to_rfc3339(),
    })
}

/// Validate a checkpoint and a branch, apply the pins, publish the request to
/// the rest of the process, stamp the journal and write the branch manifest.
/// Fails closed (before any dispatch) on any mismatch. Only `permagent run
/// --resume-checkpoint` calls this.
pub fn prepare_branch_run(dir: &Path, branch_text: &str) -> Result<BranchPlan, String> {
    let meta = verify_dir(dir)?;
    let branch = Branch::parse(branch_text)?;
    if meta.pipeline_mode != "single_owner" {
        return Err(format!(
            "checkpoint was captured under the '{}' pipeline; resume supports single_owner only",
            meta.pipeline_mode
        ));
    }
    if !meta.resumable {
        return Err(format!(
            "checkpoint is not resumable: {}",
            meta.resumable_reasons.join("; ")
        ));
    }
    if !meta.branches_supported.iter().any(|b| b == branch.kind()) {
        return Err(format!(
            "branch '{}' is not supported at this checkpoint (supported: {})",
            branch.id(),
            meta.branches_supported.join(", ")
        ));
    }
    let pins = effective_pins(&branch, &meta.pins)?;
    apply_pins_to_process(&pins);
    let config = crate::config::Config::global();
    verify_pins_applied(&pins, |key| config.get_param::<String>(key).ok())?;
    std::env::set_var(RESUME_DIR_ENV, dir);
    std::env::set_var(RESUME_BRANCH_ENV, branch.id());
    super::step_journal::set_checkpoint_context(Some(super::step_journal::CheckpointContext {
        checkpoint_id: meta.checkpoint_id.clone(),
        branch_id: Some(branch.id()),
        cohort_inclusion_probability: Some(meta.cohort_inclusion_probability),
    }));
    let out_dir = std::env::var(BRANCH_OUT_ENV)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::current_dir().ok())
        .ok_or("no directory for the branch manifest")?;
    std::fs::create_dir_all(&out_dir).map_err(|e| e.to_string())?;
    let manifest = branch_manifest(&meta, &branch, &pins);
    std::fs::write(
        out_dir.join(BRANCH_MANIFEST_FILE),
        serde_json::to_string_pretty(&manifest).map_err(|e| e.to_string())?,
    )
    .map_err(|e| format!("cannot write the branch manifest: {e}"))?;
    Ok(BranchPlan {
        dir: dir.to_path_buf(),
        meta,
        branch,
        pins,
    })
}

/// Pure: a `stop` branch must make no new model call. `new_ledger_rows` is the
/// number of `cost_ledger` rows in the branch's own (fresh) state after the
/// landing path ran; any row is a model call that should not exist.
pub fn assert_stop_made_no_model_calls(new_ledger_rows: u64) -> Result<(), String> {
    if new_ledger_rows == 0 {
        Ok(())
    } else {
        Err(format!(
            "stop branch violated its contract: {new_ledger_rows} model call(s) were recorded"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pins_with(extra: &[(&str, &str, &str)]) -> RecordedPins {
        let mut roles = BTreeMap::new();
        for (role, provider, model) in extra {
            roles.insert(
                role.to_string(),
                RolePin {
                    provider: provider.to_string(),
                    model: model.to_string(),
                },
            );
        }
        RecordedPins {
            roles,
            first_attempt_worker: Some(RolePin {
                provider: "deepseek".into(),
                model: "deepseek-chat".into(),
            }),
            first_attempt_role: Some("edit".into()),
        }
    }

    fn recorded() -> RecordedPins {
        pins_with(&[
            ("edit", "deepseek", "deepseek-chat"),
            ("worker_escalation", "deepseek", "deepseek-reasoner"),
            ("review", "anthropic", "reviewer-1"),
            ("reproducer", "deepseek", "deepseek-chat"),
        ])
    }

    fn alt() -> RolePin {
        RolePin {
            provider: "openai".into(),
            model: "gpt-6-luna".into(),
        }
    }

    #[test]
    fn capture_is_off_unless_exactly_named() {
        assert_eq!(CaptureMode::default(), CaptureMode::Off);
        assert_eq!(CaptureMode::parse(None), CaptureMode::Off);
        for text in [
            "",
            " ",
            "on",
            "true",
            "1",
            "observable",
            "audit_sample",
            "OFF",
        ] {
            assert_eq!(CaptureMode::parse(Some(text)), CaptureMode::Off, "{text}");
        }
        assert_eq!(
            CaptureMode::parse(Some(" observable_triggers ")),
            CaptureMode::ObservableTriggers
        );
        assert_eq!(
            CaptureMode::parse(Some("OBSERVABLE_PLUS_AUDIT")),
            CaptureMode::ObservablePlusAudit
        );
        assert_eq!(
            CaptureMode::from_lookup(|k| (k == CAPTURE_ENV).then(|| "observable_triggers".into())),
            CaptureMode::ObservableTriggers
        );
        assert_eq!(CaptureMode::from_lookup(|_| None), CaptureMode::Off);
    }

    #[test]
    fn off_captures_nothing_in_any_stratum() {
        for stratum_obs in [
            TriggerObservation {
                filter_tier: Some(FilterTier::Fail),
                ..Default::default()
            },
            TriggerObservation {
                filter_tier: Some(FilterTier::Pass),
                ..Default::default()
            },
        ] {
            let class = classify(&stratum_obs);
            let d = decide(CaptureMode::Off, &class, Some("seed"), "k");
            assert!(!d.capture);
            assert_eq!(d.skip_reason.as_deref(), Some("capture_off"));
            assert_eq!(d.cohort_inclusion_probability, 0.0);
            assert!(d.audit_draw.is_none());
        }
    }

    #[test]
    fn strata_follow_the_observable_table() {
        let obs = |tier, empty, end: Option<&str>, score, invalid: Option<&str>| {
            classify(&TriggerObservation {
                operational_invalid: invalid.map(str::to_string),
                filter_tier: tier,
                empty_candidate_diff: empty,
                attempt_end: end.map(str::to_string),
                review_score: score,
                score_bar: 0.7,
            })
        };
        let c = obs(Some(FilterTier::Fail), false, None, None, None);
        assert_eq!(c.stratum, Stratum::Failure);
        assert_eq!(c.reasons, vec!["failed_execution_filter"]);
        let c = obs(None, true, Some("worker_finished"), None, None);
        assert_eq!(c.stratum, Stratum::Failure);
        assert_eq!(c.reasons, vec!["no_candidate_diff"]);
        let c = obs(Some(FilterTier::Pass), false, Some("turn_cap"), None, None);
        assert_eq!(c.stratum, Stratum::Uncertain);
        assert_eq!(c.reasons, vec!["turn_cap"]);
        let c = obs(Some(FilterTier::Pass), false, Some("stalled"), None, None);
        assert_eq!(c.stratum, Stratum::Uncertain);
        let c = obs(Some(FilterTier::Unverified), false, None, Some(0.5), None);
        assert_eq!(c.stratum, Stratum::Uncertain);
        assert!(c
            .reasons
            .contains(&"low_review_score_on_unverified_candidate".to_string()));
        let c = obs(None, false, Some("worker_finished"), None, None);
        assert_eq!(c.stratum, Stratum::Uncertain);
        assert_eq!(c.reasons, vec!["missing_execution_evidence"]);
        // A low score on a filter-passing candidate is a retained flag, not a
        // reviewer veto: still an apparent success.
        let c = obs(
            Some(FilterTier::Pass),
            false,
            Some("worker_finished"),
            Some(0.1),
            None,
        );
        assert_eq!(c.stratum, Stratum::ApparentSuccess);
        assert_eq!(c.flags, vec!["low_review_score_with_filter_pass"]);
        // Infra conditions are separated first and are never a model failure.
        let c = obs(
            Some(FilterTier::Fail),
            false,
            None,
            None,
            Some("provider_error"),
        );
        assert_eq!(c.stratum, Stratum::OperationallyInvalid);
        let d = decide(CaptureMode::ObservablePlusAudit, &c, Some("s"), "k");
        assert!(!d.capture);
        assert_eq!(d.skip_reason.as_deref(), Some("operationally_invalid"));
    }

    #[test]
    fn failure_and_uncertainty_have_probability_one_and_success_needs_the_audit_mode() {
        let fail = classify(&TriggerObservation {
            filter_tier: Some(FilterTier::Fail),
            ..Default::default()
        });
        for mode in [
            CaptureMode::ObservableTriggers,
            CaptureMode::ObservablePlusAudit,
        ] {
            let d = decide(mode, &fail, None, "k");
            assert!(d.capture && !d.audit_sample);
            assert_eq!(d.cohort_inclusion_probability, 1.0);
        }
        let ok = classify(&TriggerObservation {
            filter_tier: Some(FilterTier::Pass),
            ..Default::default()
        });
        let d = decide(CaptureMode::ObservableTriggers, &ok, Some("s"), "k");
        assert!(!d.capture);
        assert_eq!(d.cohort_inclusion_probability, 0.0);
        // No seed: no reproducible draw, so no capture and a stated reason.
        let d = decide(CaptureMode::ObservablePlusAudit, &ok, None, "k");
        assert!(!d.capture);
        assert_eq!(d.skip_reason.as_deref(), Some("no_audit_seed"));
    }

    #[test]
    fn the_audit_draw_is_seeded_deterministic_and_about_a_third() {
        assert_eq!(audit_draw("7", "task-a"), audit_draw("7", "task-a"));
        assert_ne!(audit_draw("7", "task-a"), audit_draw("8", "task-a"));
        assert_ne!(audit_draw("7", "task-a"), audit_draw("7", "task-b"));
        let n = 6000usize;
        let selected = (0..n)
            .filter(|i| audit_draw("20261007", &format!("task-{i}")) < AUDIT_PROBABILITY)
            .count();
        let share = selected as f64 / n as f64;
        assert!((0.31..0.355).contains(&share), "audit share {share}");
        let ok = classify(&TriggerObservation {
            filter_tier: Some(FilterTier::Pass),
            ..Default::default()
        });
        let key = "task-1";
        let d = decide(CaptureMode::ObservablePlusAudit, &ok, Some("20261007"), key);
        assert_eq!(d.audit_draw, Some(audit_draw("20261007", key)));
        assert_eq!(d.capture, d.audit_sample);
        assert_eq!(d.cohort_inclusion_probability, AUDIT_PROBABILITY);
    }

    #[test]
    fn only_the_first_boundary_of_a_task_is_claimed() {
        let key = format!("first-boundary-test-{}", uuid::Uuid::new_v4());
        assert!(claim_first_boundary(&key));
        assert!(!claim_first_boundary(&key));
        assert_ne!(task_key("t", "A", "b", "1"), task_key("t", "A", "b", "2"));
        assert_eq!(task_key("t", "A", "b", "1"), task_key("t", "A", "b", "1"));
    }

    #[test]
    fn branch_names_round_trip_and_bad_ones_are_refused() {
        for text in [
            "stop",
            "continue_same",
            "fallback",
            "continue_with:openai/gpt-6-luna",
        ] {
            assert_eq!(Branch::parse(text).unwrap().id(), text);
        }
        // A model id may itself contain a slash.
        let b = Branch::parse("continue_with:openrouter/meta/llama-4").unwrap();
        assert_eq!(b.id(), "continue_with:openrouter/meta/llama-4");
        for bad in [
            "",
            "go",
            "continue_with:",
            "continue_with:openai",
            "continue_with:/m",
            "continue_with:p/",
            "continue_with",
        ] {
            assert!(Branch::parse(bad).is_err(), "{bad:?} must be refused");
        }
        assert!(!Branch::Stop.continues());
        assert!(Branch::ContinueSame.continues());
    }

    #[test]
    fn a_continue_with_branch_pins_both_edit_and_the_escalation_worker() {
        // F2: the dispatch applies the escalation worker AFTER ordinary role
        // resolution, so an EDIT-only override can miss the continuation.
        let pins = effective_pins(&Branch::ContinueWith(alt()), &recorded()).unwrap();
        assert_eq!(pins.edit, Some(alt()));
        assert_eq!(pins.worker_escalation, Some(alt()));
        assert_eq!(
            pins.env["PERMAGENT_ROLE_EDIT_PROVIDER"].as_deref(),
            Some("openai")
        );
        assert_eq!(
            pins.env["PERMAGENT_ROLE_EDIT_MODEL"].as_deref(),
            Some("gpt-6-luna")
        );
        assert_eq!(
            pins.env["PERMAGENT_ROLE_WORKER_ESCALATION_PROVIDER"].as_deref(),
            Some("openai")
        );
        assert_eq!(
            pins.env["PERMAGENT_ROLE_WORKER_ESCALATION_MODEL"].as_deref(),
            Some("gpt-6-luna")
        );
        assert!(pins.makes_model_calls);
        assert!(pins.notes.iter().any(|n| n.contains("replaced")));
        // Auxiliaries stay exactly as recorded; unset roles are removed.
        assert_eq!(
            pins.auxiliaries["review"],
            RolePin {
                provider: "anthropic".into(),
                model: "reviewer-1".into()
            }
        );
        assert_eq!(pins.env["PERMAGENT_ROLE_LOCAL_PROVIDER"], None);
        assert_eq!(pins.env["PERMAGENT_ROLE_MECHANICAL_MODEL"], None);
    }

    #[test]
    fn continue_same_pins_both_to_the_first_attempts_worker() {
        let pins = effective_pins(&Branch::ContinueSame, &recorded()).unwrap();
        let first = recorded().first_attempt_worker.unwrap();
        assert_eq!(pins.edit, Some(first.clone()));
        assert_eq!(pins.worker_escalation, Some(first));
        // The recorded escalation (the stronger model) is NOT used.
        assert_eq!(
            pins.env["PERMAGENT_ROLE_WORKER_ESCALATION_MODEL"].as_deref(),
            Some("deepseek-chat")
        );
        let mut no_first = recorded();
        no_first.first_attempt_worker = None;
        assert!(effective_pins(&Branch::ContinueSame, &no_first).is_err());
    }

    #[test]
    fn fallback_is_the_recorded_escalation_and_needs_one() {
        let pins = effective_pins(&Branch::Fallback, &recorded()).unwrap();
        assert_eq!(
            pins.worker_escalation.as_ref().unwrap().model,
            "deepseek-reasoner"
        );
        assert_eq!(pins.edit.as_ref().unwrap().model, "deepseek-chat");
        let mut none = recorded();
        none.roles.remove("worker_escalation");
        assert!(effective_pins(&Branch::Fallback, &none).is_err());
        assert_eq!(fallback_action_id(&none), "stop");
        assert_eq!(
            fallback_action_id(&recorded()),
            "continue_with:deepseek/deepseek-reasoner"
        );
    }

    #[test]
    fn stop_removes_every_continuation_path() {
        // `stop` makes no new model call: with no escalation worker the dispatch
        // gate refuses a second attempt and a failed settlement parks the goal
        // instead of requeueing it.
        let pins = effective_pins(&Branch::Stop, &recorded()).unwrap();
        assert!(!pins.makes_model_calls);
        assert_eq!(pins.worker_escalation, None);
        assert_eq!(pins.env["PERMAGENT_ROLE_WORKER_ESCALATION_PROVIDER"], None);
        assert_eq!(pins.env["PERMAGENT_ROLE_WORKER_ESCALATION_MODEL"], None);
        assert!(assert_stop_made_no_model_calls(0).is_ok());
        assert!(assert_stop_made_no_model_calls(1).is_err());
    }

    #[test]
    fn pins_apply_check_reports_mismatches() {
        let pins = effective_pins(&Branch::Stop, &recorded()).unwrap();
        let ok = |key: &str| pins.env.get(key).cloned().flatten();
        assert!(verify_pins_applied(&pins, ok).is_ok());
        let stray = |key: &str| {
            if key == "PERMAGENT_ROLE_WORKER_ESCALATION_MODEL" {
                Some("leaked".to_string())
            } else {
                pins.env.get(key).cloned().flatten()
            }
        };
        let err = verify_pins_applied(&pins, stray).unwrap_err();
        assert!(err.contains("WORKER_ESCALATION_MODEL"), "{err}");
    }

    #[test]
    fn the_fallback_distinctness_rule() {
        let rec = recorded();
        assert!(fallback_is_distinct(&rec, Some(&alt())));
        let same_as_alt = RolePin {
            provider: "deepseek".into(),
            model: "deepseek-reasoner".into(),
        };
        assert!(!fallback_is_distinct(&rec, Some(&same_as_alt)));
        let mut same_as_first = recorded();
        same_as_first.first_attempt_worker = Some(same_as_alt);
        assert!(!fallback_is_distinct(&same_as_first, None));
        let mut none = recorded();
        none.roles.remove("worker_escalation");
        assert!(!fallback_is_distinct(&none, None));
    }

    #[test]
    fn recorded_pins_need_both_halves() {
        let pins = RecordedPins::from_lookup(|k| match k {
            "PERMAGENT_ROLE_EDIT_PROVIDER" => Some("p".into()),
            "PERMAGENT_ROLE_EDIT_MODEL" => Some("m".into()),
            "PERMAGENT_ROLE_REVIEW_PROVIDER" => Some("only-provider".into()),
            "PERMAGENT_ROLE_LOCAL_PROVIDER" => Some("  ".into()),
            "PERMAGENT_ROLE_LOCAL_MODEL" => Some("x".into()),
            _ => None,
        });
        assert_eq!(pins.roles.len(), 1);
        assert_eq!(pins.roles["edit"].label(), "p/m");
    }

    fn sample_meta_json() -> Value {
        json!({
            "budget": {"attempt_cap": 3, "wallclock_cap_secs": 1000},
            "attempt_count": 1,
            "single_owner_attempts": 1,
            "first_dispatched_at": "2026-10-12T10:00:00+00:00",
            "dispatched_at": "2026-10-12T10:05:00+00:00",
            "headless_dispatch_budget": {
                "coordinator_session_id": "old-coord",
                "dispatch_count": 1,
                "automatic_limit": 3,
                "approved_extra_dispatches": 0
            },
            "worker_session_id": "w1",
            "dispatch_claim_id": "stale",
            "review_send_back_count": 1
        })
    }

    #[test]
    fn allowances_are_restored_exactly_with_a_rebased_clock() {
        let captured_at = DateTime::parse_from_rfc3339("2026-10-12T10:10:00+00:00")
            .unwrap()
            .with_timezone(&Utc);
        let meta = sample_meta_json();
        let a = allowances_from_meta(&meta, captured_at, Ok(1234), Value::Null);
        assert_eq!(a.attempt_cap, 3);
        assert_eq!(a.attempt_count, 1);
        assert_eq!(a.attempts_remaining, 2);
        assert_eq!(a.dispatch_remaining, Some(2));
        assert_eq!(a.elapsed_secs, Some(600));
        assert_eq!(a.last_attempt_secs, Some(300));
        assert_eq!(a.wallclock_cap_secs, Some(1000));
        assert_eq!(a.wall_remaining_secs, Some(400));
        assert!(a.flags.contains_key("review_send_back_count"));
        assert!(a.continuation_blocker().is_none());

        // Restore long after (a day of archive waiting must not be charged).
        let now = DateTime::parse_from_rfc3339("2026-10-13T09:00:00+00:00")
            .unwrap()
            .with_timezone(&Utc);
        let mut restored = meta.clone();
        let notes = apply_allowances(&mut restored, &a, now, "new-coord");
        assert!(!notes.is_empty());
        // The same allowances read back from the restored card at `now`.
        let b = allowances_from_meta(&restored, now, Ok(1234), Value::Null);
        assert_eq!(b.attempts_remaining, a.attempts_remaining);
        assert_eq!(b.dispatch_remaining, a.dispatch_remaining);
        assert_eq!(b.elapsed_secs, a.elapsed_secs);
        assert_eq!(b.last_attempt_secs, a.last_attempt_secs);
        assert_eq!(b.wall_remaining_secs, a.wall_remaining_secs);
        // Counters were not reset, the count survives the new coordinator, the
        // stale claim is gone and the prior worker session is untouched.
        assert_eq!(restored["attempt_count"], 1);
        assert_eq!(restored["single_owner_attempts"], 1);
        assert_eq!(restored["headless_dispatch_budget"]["dispatch_count"], 1);
        assert_eq!(
            restored["headless_dispatch_budget"]["coordinator_session_id"],
            "new-coord"
        );
        assert!(restored.get("dispatch_claim_id").is_none());
        assert_eq!(restored["worker_session_id"], "w1");
        assert_eq!(restored["review_send_back_count"], 1);
    }

    #[test]
    fn allowances_without_timestamps_or_usage_are_left_alone() {
        let now = Utc::now();
        let meta = json!({"attempt_count": 0});
        let a = allowances_from_meta(&meta, now, Err("no sessions".into()), Value::Null);
        assert_eq!(a.elapsed_secs, None);
        assert_eq!(a.dispatch_remaining, None);
        assert_eq!(a.spent_tokens, None);
        assert_eq!(a.spent_tokens_reason.as_deref(), Some("no sessions"));
        let mut restored = meta.clone();
        apply_allowances(&mut restored, &a, now, "c");
        assert_eq!(restored, meta);
    }

    #[test]
    fn a_token_budget_blocks_continuation() {
        let meta = json!({"budget": {"token_budget": 1000}, "attempt_count": 1});
        let a = allowances_from_meta(&meta, Utc::now(), Ok(400), Value::Null);
        assert_eq!(a.tokens_remaining, Some(600));
        assert!(a.continuation_blocker().is_some());
    }

    #[test]
    fn secret_keys_are_removed_and_secret_shapes_redacted_but_the_task_text_is_kept() {
        assert!(is_secret_key("api_key"));
        assert!(is_secret_key("OPENAI_API_KEY"));
        assert!(is_secret_key("access_token"));
        assert!(is_secret_key("keychain_ref"));
        assert!(!is_secret_key("token_budget"));
        assert!(!is_secret_key("accumulated_total_tokens"));
        assert!(!is_secret_key("attempt_count"));
        let redact = |s: &str| s.replace("sk-abcdefghijklmnopqrstuvwx", "[REDACTED]");
        let mut v = json!({
            "api_key": "x",
            "note": "token sk-abcdefghijklmnopqrstuvwx here",
            "nested": {"client_secret": "y", "ok": 1},
            "original_task_contract": {"text": "sk-abcdefghijklmnopqrstuvwx is in the issue"},
        });
        let report = scrub_value(&mut v, &redact, &REDACTION_EXEMPT_KEYS);
        assert_eq!(report.removed_secret_keys, 2);
        assert_eq!(report.changed_strings, 1);
        assert!(v.get("api_key").is_none());
        assert!(v["nested"].get("client_secret").is_none());
        assert_eq!(v["note"], "token [REDACTED] here");
        assert_eq!(
            v["original_task_contract"]["text"],
            "sk-abcdefghijklmnopqrstuvwx is in the issue"
        );
    }

    #[test]
    fn remapping_replaces_the_longest_prefix_everywhere() {
        let mut v = json!({
            "a": "/old/run/workspace",
            "b": ["/old/run/.permagent-goal-worktrees/x", "keep"],
            "c": {"d": "/old/run"},
        });
        remap_strings(
            &mut v,
            &[
                ("/old/run".to_string(), "/new/branch".to_string()),
                (
                    "/old/run/workspace".to_string(),
                    "/new/branch/ws".to_string(),
                ),
            ],
        );
        assert_eq!(v["a"], "/new/branch/ws");
        assert_eq!(v["b"][0], "/new/branch/.permagent-goal-worktrees/x");
        assert_eq!(v["b"][1], "keep");
        assert_eq!(v["c"]["d"], "/new/branch");
    }

    #[test]
    fn the_checkpoint_id_is_stable_content_addressed_and_excludes_the_occurrence() {
        let identity = json!({"task_key": "t", "arm": "A", "block": "b", "repetition": "1"});
        let mut hashes = BTreeMap::new();
        hashes.insert("card".to_string(), "aa".to_string());
        hashes.insert("repo_bundle".to_string(), "bb".to_string());
        let id = checkpoint_id(&identity, &hashes);
        assert!(id.starts_with("ckpt-"));
        assert_eq!(id.len(), "ckpt-".len() + 24);
        assert_eq!(id, checkpoint_id(&identity, &hashes.clone()));
        // Any payload or identity change moves the id.
        let mut changed = hashes.clone();
        changed.insert("card".into(), "ab".into());
        assert_ne!(id, checkpoint_id(&identity, &changed));
        let other_rep = json!({"task_key": "t", "arm": "A", "block": "b", "repetition": "2"});
        assert_ne!(id, checkpoint_id(&other_rep, &hashes));
        // Insertion order of the payload map cannot matter.
        let mut reversed = BTreeMap::new();
        reversed.insert("repo_bundle".to_string(), "bb".to_string());
        reversed.insert("card".to_string(), "aa".to_string());
        assert_eq!(id, checkpoint_id(&identity, &reversed));
    }

    fn blank_meta() -> CheckpointMeta {
        CheckpointMeta {
            schema: SCHEMA.into(),
            checkpoint_id: String::new(),
            source_occurrence_id: "occ-1".into(),
            created_at: "2026-10-12T00:00:00Z".into(),
            boundary: BOUNDARY_VERSION.into(),
            boundary_site: "plan_landing".into(),
            stratum: Stratum::Failure,
            trigger_reasons: vec!["failed_execution_filter".into()],
            trigger_flags: vec![],
            audit_sample: false,
            audit_draw: None,
            cohort_inclusion_probability: 1.0,
            capture_mode: CaptureMode::ObservablePlusAudit,
            task_key: "tk".into(),
            identity: Value::Null,
            goal_id: "g".into(),
            experiment: json!({}),
            pipeline_mode: "single_owner".into(),
            policy_version: "single_owner/test".into(),
            inventory_snapshot_id: None,
            price_snapshot_id: "price-x".into(),
            provider_rng_seed: None,
            provider_rng_seed_reason: Some("env_not_set_by_the_eval".into()),
            base_commit: "b".into(),
            trunk_branch: Some("main".into()),
            trunk_tip: "t".into(),
            workspace_root: "/w".into(),
            goal_worktree: "/g".into(),
            goal_branch: None,
            goal_head: "h".into(),
            goal_branches: vec![],
            uncommitted_patch_sha256: String::new(),
            untracked_files: vec![],
            untracked_skipped: vec![],
            journal_cutoff: json!({"run_id": "r", "seq": 3}),
            session_provider: None,
            session_model: None,
            goal_state: Some("in_progress".into()),
            fallback_action_id: "stop".into(),
            continuation_evidence: None,
            resumable: true,
            resumable_reasons: vec![],
            branches_supported: vec!["stop".into()],
            pins: RecordedPins::default(),
            scrub: ScrubReport::default(),
            payloads: BTreeMap::new(),
        }
    }

    fn sealed_fixture(root: &Path) -> CheckpointMeta {
        let tmp = root.join(".tmp-occ-1");
        std::fs::create_dir_all(tmp.join("pool")).unwrap();
        std::fs::write(tmp.join("card.json"), b"{\"a\":1}").unwrap();
        std::fs::write(tmp.join("pool").join("candidates.json"), b"[]").unwrap();
        let mut files = BTreeMap::new();
        files.insert("card".to_string(), "card.json".to_string());
        files.insert("pool".to_string(), "pool/candidates.json".to_string());
        seal(
            SealInput {
                tmp_dir: tmp,
                root: root.to_path_buf(),
                payload_files: files,
                meta: blank_meta(),
                identity: json!({"task_key": "tk", "repetition": "1"}),
            },
            DEFAULT_MAX_BYTES,
        )
        .unwrap()
    }

    #[test]
    fn a_sealed_checkpoint_verifies_and_any_tamper_fails_closed() {
        let root = tempfile::tempdir().unwrap();
        let meta = sealed_fixture(root.path());
        let dir = root.path().join(&meta.checkpoint_id);
        assert!(dir.join("meta.json").is_file());
        assert!(dir.join("checksums.json").is_file());
        let loaded = verify_dir(&dir).unwrap();
        assert_eq!(loaded.checkpoint_id, meta.checkpoint_id);
        // A changed payload is caught by the hash.
        std::fs::write(dir.join("card.json"), b"{\"a\":2}").unwrap();
        assert!(verify_dir(&dir).unwrap_err().contains("hash or size"));
        std::fs::write(dir.join("card.json"), b"{\"a\":1}").unwrap();
        assert!(verify_dir(&dir).is_ok());
        // A renamed directory no longer matches its id.
        let moved = root.path().join("ckpt-renamed");
        std::fs::rename(&dir, &moved).unwrap();
        assert!(verify_dir(&moved).unwrap_err().contains("does not match"));
    }

    #[test]
    fn a_checkpoint_never_holds_a_name_the_post_run_strip_deletes() {
        // F4: the strip prunes directories named .git / workspace / venv / ...
        let root = tempfile::tempdir().unwrap();
        let meta = sealed_fixture(root.path());
        let dir = root.path().join(&meta.checkpoint_id);
        assert!(stripped_names_present(&dir).is_empty());
        std::fs::create_dir_all(dir.join("workspace")).unwrap();
        assert_eq!(stripped_names_present(&dir).len(), 1);
        assert!(verify_dir(&dir).unwrap_err().contains("strip"));
        // Sealing refuses such a tree outright.
        let tmp = root.path().join(".tmp-bad");
        std::fs::create_dir_all(tmp.join("node_modules")).unwrap();
        std::fs::write(tmp.join("node_modules").join("x"), b"1").unwrap();
        let mut files = BTreeMap::new();
        files.insert("x".to_string(), "node_modules/x".to_string());
        let err = seal(
            SealInput {
                tmp_dir: tmp,
                root: root.path().to_path_buf(),
                payload_files: files,
                meta: blank_meta(),
                identity: json!({}),
            },
            DEFAULT_MAX_BYTES,
        )
        .unwrap_err();
        assert!(err.contains("post-run strip"), "{err}");
    }

    #[test]
    fn the_byte_quota_is_a_capture_failure_not_a_smaller_patch() {
        let root = tempfile::tempdir().unwrap();
        let tmp = root.path().join(".tmp-q");
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(tmp.join("card.json"), vec![b'x'; 100]).unwrap();
        let mut files = BTreeMap::new();
        files.insert("card".to_string(), "card.json".to_string());
        let err = seal(
            SealInput {
                tmp_dir: tmp,
                root: root.path().to_path_buf(),
                payload_files: files,
                meta: blank_meta(),
                identity: json!({}),
            },
            50,
        )
        .unwrap_err();
        assert!(err.contains("quota"), "{err}");
        assert_eq!(max_bytes_from(|_| None), DEFAULT_MAX_BYTES);
        assert_eq!(max_bytes_from(|_| Some("1000".into())), 1000);
        assert_eq!(max_bytes_from(|_| Some("0".into())), DEFAULT_MAX_BYTES);
    }

    async fn git(dir: &Path, args: &[&str]) -> String {
        git_text(dir, args).await.unwrap()
    }

    /// A repository with a committed base, a goal branch one commit ahead, a
    /// goal worktree with an uncommitted tracked change (binary included) and
    /// an untracked file.
    async fn fixture_repo(root: &Path) -> (PathBuf, PathBuf) {
        let repo = root.join("run").join("ws");
        std::fs::create_dir_all(&repo).unwrap();
        let repo_arg = repo.to_string_lossy().into_owned();
        run_bytes(
            "git",
            None,
            &strings(&["init", "-q", "-b", "main", repo_arg.as_str()]),
        )
        .await
        .unwrap();
        for (k, v) in [("user.name", "t"), ("user.email", "t@t")] {
            git(&repo, &["config", k, v]).await;
        }
        std::fs::write(repo.join("a.txt"), "one\n").unwrap();
        std::fs::write(repo.join("bin.dat"), [0u8, 1, 2, 3, 255]).unwrap();
        git(&repo, &["add", "-A"]).await;
        git(&repo, &["commit", "-q", "-m", "base"]).await;
        let wt = root
            .join("run")
            .join(".permagent-goal-worktrees")
            .join("w1");
        std::fs::create_dir_all(wt.parent().unwrap()).unwrap();
        let wt_arg = wt.to_string_lossy().into_owned();
        git(
            &repo,
            &["worktree", "add", "-q", "-b", "goal/w1", wt_arg.as_str()],
        )
        .await;
        std::fs::write(wt.join("a.txt"), "one\ntwo\n").unwrap();
        git(&wt, &["commit", "-q", "-am", "attempt"]).await;
        // Uncommitted tracked change (text and binary) and an untracked file.
        std::fs::write(wt.join("a.txt"), "one\ntwo\nthree\n").unwrap();
        std::fs::write(wt.join("bin.dat"), [9u8, 8, 7, 0, 1]).unwrap();
        std::fs::create_dir_all(wt.join("sub")).unwrap();
        std::fs::write(wt.join("sub").join("new.txt"), "fresh\n").unwrap();
        (repo, wt)
    }

    #[tokio::test]
    async fn the_workspace_delta_round_trips_on_a_temp_git_repo() {
        let tmp = tempfile::tempdir().unwrap();
        let (repo, wt) = fixture_repo(tmp.path()).await;
        let ckpt = tmp.path().join("ckpt");
        std::fs::create_dir_all(&ckpt).unwrap();
        let payload = write_repo_payloads(&ckpt, &wt, &["goal/w1".to_string()])
            .await
            .unwrap();
        assert_eq!(payload.trunk_branch.as_deref(), Some("main"));
        assert_eq!(payload.goal_branch.as_deref(), Some("goal/w1"));
        assert_eq!(payload.goal_branches, vec!["goal/w1".to_string()]);
        assert_eq!(payload.untracked_files, vec!["sub/new.txt".to_string()]);
        assert!(ckpt.join("repo.bundle").is_file());
        assert!(ckpt.join("tree.tar.zst").is_file());
        // Capture only reads the live repository: nothing was staged or moved.
        assert!(git(&wt, &["status", "--porcelain"]).await.contains("a.txt"));
        assert_eq!(git(&repo, &["rev-parse", "HEAD"]).await, payload.trunk_tip);
        // The checkpoint dir is free of strip-able names (F4).
        assert!(stripped_names_present(&ckpt).is_empty());

        let mut meta = blank_meta();
        meta.workspace_root = repo.to_string_lossy().into_owned();
        meta.goal_worktree = wt.to_string_lossy().into_owned();
        meta.goal_branch = payload.goal_branch.clone();
        meta.goal_head = payload.goal_head.clone();
        meta.trunk_branch = payload.trunk_branch.clone();
        meta.trunk_tip = payload.trunk_tip.clone();
        meta.uncommitted_patch_sha256 = payload.uncommitted_patch_sha256.clone();
        meta.untracked_files = payload.untracked_files.clone();

        let dest = tmp.path().join("branch").join("ws");
        let restored = restore_workspace(&ckpt, &meta, &dest).await.unwrap();
        // The exact commits survive (shas preserved by the bundle).
        assert_eq!(git(&dest, &["rev-parse", "HEAD"]).await, payload.trunk_tip);
        assert_eq!(
            git(&restored.goal_worktree, &["rev-parse", "HEAD"]).await,
            payload.goal_head
        );
        // The restored worktree is the captured one, byte for byte.
        assert_eq!(
            std::fs::read_to_string(restored.goal_worktree.join("a.txt")).unwrap(),
            "one\ntwo\nthree\n"
        );
        assert_eq!(
            std::fs::read(restored.goal_worktree.join("bin.dat")).unwrap(),
            vec![9u8, 8, 7, 0, 1]
        );
        assert_eq!(
            std::fs::read_to_string(restored.goal_worktree.join("sub").join("new.txt")).unwrap(),
            "fresh\n"
        );
        // The worktree path was remapped under the new branch directory.
        assert!(restored
            .goal_worktree
            .starts_with(tmp.path().join("branch")));
        // Restoring into a non-empty workspace is refused.
        assert!(restore_workspace(&ckpt, &meta, &dest).await.is_err());
    }

    #[tokio::test]
    async fn a_restore_that_differs_from_the_capture_fails_closed() {
        let tmp = tempfile::tempdir().unwrap();
        let (repo, wt) = fixture_repo(tmp.path()).await;
        let ckpt = tmp.path().join("ckpt");
        std::fs::create_dir_all(&ckpt).unwrap();
        let payload = write_repo_payloads(&ckpt, &wt, &["goal/w1".to_string()])
            .await
            .unwrap();
        let mut meta = blank_meta();
        meta.workspace_root = repo.to_string_lossy().into_owned();
        meta.goal_worktree = wt.to_string_lossy().into_owned();
        meta.goal_branch = payload.goal_branch.clone();
        meta.goal_head = payload.goal_head.clone();
        meta.trunk_branch = payload.trunk_branch.clone();
        meta.trunk_tip = payload.trunk_tip.clone();
        meta.untracked_files = payload.untracked_files.clone();
        meta.uncommitted_patch_sha256 = "0".repeat(64);
        let dest = tmp.path().join("branch2").join("ws");
        let err = restore_workspace(&ckpt, &meta, &dest).await.unwrap_err();
        assert!(err.contains("differs"), "{err}");
    }
}
