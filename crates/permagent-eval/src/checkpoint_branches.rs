//! G5b-3: the checkpoint branch scheduler (`permagent-eval swe-branch`).
//!
//! Given sealed checkpoints (`<task-run>/checkpoints/<checkpoint_id>/`, written
//! by `PERMAGENT_CHECKPOINT_CAPTURE`) it runs each legal branch from the SAME
//! frozen state, serially (one live run at a time), in a seeded order, for a
//! number of repetitions, and records one row per branch run. This module is the
//! pure core: the schedule, the checkpoint index, the infra-rerun handling and
//! the report. The live process that runs one branch and judges its workspace
//! is `main.rs`'s `LiveBranchExecutor`, injected through [`BranchExecutor`]
//! (so the order, the rerun rule and the row shape are unit-tested with a
//! fake).
//!
//! Reviewed design: `recovery/harness-fix-2026-09-28/
//! G5B_CHECKPOINT_BRANCHING_DESIGN_DRAFT_2026-10-12.md` sections 4-6.
//!
//! # Rows (F3)
//!
//! Every row carries `landed_resolved` and `candidate_resolved` SEPARATELY,
//! from the rejudge machinery's verdict: `landed_resolved` is the official
//! judge on the final landed diff; `candidate_resolved` is the judge on the
//! best unlanded goal-branch candidate (only graded when the landed diff did
//! not resolve and a candidate existed). They are never merged here;
//! `rejudge::shadow_label`, which does merge them, is not used.
//!
//! # Cost
//!
//! `cost_usd` is the branch's own ledger total (its state is fresh, so it holds
//! only the calls the branch made, successful or not); the checkpoint's prefix
//! cost is carried as `prefix_cost_usd` so a deployable-trajectory view never
//! double-bills the shared prefix.
//!
//! # Infra (the protocol's paired rule)
//!
//! A branch run that ends with an infra reason is rerun ONCE, after the rest of
//! the schedule. Both attempts stay in the report (`attempt` 1 and 2); the
//! analysis excludes the pair when the rerun is also infra.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

pub const REPORT_SCHEMA: &str = "permagent.swe-branch.v1";

fn splitmix64(mut x: u64) -> u64 {
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// A seed derived from the order seed and named parts, independent of the
/// order the parts are visited in elsewhere.
fn mix_seed(order_seed: u64, parts: &[&str]) -> u64 {
    let mut hasher = Sha256::new();
    hasher.update(order_seed.to_be_bytes());
    for part in parts {
        hasher.update([0x1eu8]);
        hasher.update(part.as_bytes());
    }
    let digest = hasher.finalize();
    let mut eight = [0u8; 8];
    eight.copy_from_slice(&digest[..8]);
    u64::from_be_bytes(eight)
}

/// Fisher-Yates keyed by `seed` (SplitMix64), as `shuffle::shuffle_tasks`.
fn shuffle<T>(items: &mut [T], seed: u64) {
    if items.len() <= 1 {
        return;
    }
    let mut state = seed;
    for i in (1..items.len()).rev() {
        state = splitmix64(state);
        let j = (state as usize) % (i + 1);
        items.swap(i, j);
    }
}

// -- branches ----------------------------------------------------------------------

/// The branch kind (`continue_with:<p>/<m>` -> `continue_with`).
pub fn branch_kind(id: &str) -> &str {
    id.split(':').next().unwrap_or(id)
}

/// Validate a branch id with the same grammar the harness's
/// `checkpoint::Branch::parse` accepts, returning its canonical spelling.
pub fn validate_branch(text: &str) -> Result<String> {
    let text = text.trim();
    match text {
        "stop" | "continue_same" | "fallback" => return Ok(text.to_string()),
        _ => {}
    }
    let Some(rest) = text.strip_prefix("continue_with:") else {
        bail!(
            "unknown branch '{text}': expected stop | continue_same | \
             continue_with:<provider>/<model> | fallback"
        );
    };
    match rest.split_once('/') {
        Some((p, m)) if !p.trim().is_empty() && !m.trim().is_empty() => {
            Ok(format!("continue_with:{}/{}", p.trim(), m.trim()))
        }
        _ => bail!("branch '{text}': expected continue_with:<provider>/<model>"),
    }
}

/// Parse `--branches a,b,c` (ids contain no comma), refusing duplicates.
pub fn parse_branches(list: &str) -> Result<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for raw in list.split(',').filter(|s| !s.trim().is_empty()) {
        let id = validate_branch(raw)?;
        if out.contains(&id) {
            bail!("branch '{id}' is listed twice");
        }
        out.push(id);
    }
    if out.is_empty() {
        bail!("--branches names no branch");
    }
    Ok(out)
}

// -- the checkpoint index ------------------------------------------------------------

/// What the scheduler needs to know about one sealed checkpoint. The harness
/// re-verifies the checkpoint (hashes, id, strip-safety) before it runs a
/// branch, so a tampered one fails closed there.
#[derive(Debug, Clone, PartialEq)]
pub struct CheckpointRef {
    pub dir: PathBuf,
    pub checkpoint_id: String,
    pub task_id: String,
    pub tier: String,
    pub stratum: String,
    pub audit_sample: bool,
    pub cohort_inclusion_probability: f64,
    /// Branch KINDS the checkpoint supports (`stop`, `continue_same`,
    /// `continue_with`, `fallback`).
    pub branches_supported: Vec<String>,
    pub fallback_action_id: String,
    pub prefix_cost_usd: Option<f64>,
    pub session_provider: Option<String>,
    pub session_model: Option<String>,
    /// `provider/model` of the recorded escalation worker, when any.
    pub recorded_escalation: Option<String>,
    /// `provider/model` of the first attempt's worker, when known.
    pub first_worker: Option<String>,
}

impl CheckpointRef {
    /// The requested branches that are legal at this checkpoint, in request
    /// order. `continue_with` needs `continue_with` support; `fallback` is run
    /// only when it is a distinct action (a recorded escalation that is neither
    /// the first worker nor one of the requested alternatives).
    pub fn legal_branches(&self, requested: &[String]) -> Vec<String> {
        let alternatives: Vec<&str> = requested
            .iter()
            .filter_map(|b| b.strip_prefix("continue_with:"))
            .collect();
        requested
            .iter()
            .filter(|b| {
                let kind = branch_kind(b);
                if !self.branches_supported.iter().any(|k| k == kind) {
                    return false;
                }
                if kind == "fallback" {
                    return match &self.recorded_escalation {
                        Some(esc) => {
                            self.first_worker.as_deref() != Some(esc.as_str())
                                && !alternatives.contains(&esc.as_str())
                        }
                        None => false,
                    };
                }
                true
            })
            .cloned()
            .collect()
    }

    /// The requested branches that are NOT legal here, each with the reason.
    pub fn unsupported_branches(&self, requested: &[String]) -> Vec<(String, String)> {
        let legal = self.legal_branches(requested);
        requested
            .iter()
            .filter(|b| !legal.contains(b))
            .map(|b| {
                let kind = branch_kind(b);
                let reason = if kind == "fallback"
                    && self.branches_supported.iter().any(|k| k == "fallback")
                {
                    "fallback_is_not_a_distinct_action".to_string()
                } else {
                    format!("{kind}_not_supported_at_this_checkpoint")
                };
                (b.clone(), reason)
            })
            .collect()
    }
}

/// `<tier>-<task>-<nanos>-<n>` -> `(tier, task)`, the task being the longest id
/// of `task_ids` the prefix ends with (as `rejudge::discover_run_dirs`).
pub fn parse_run_dir_name(name: &str, task_ids: &[String]) -> Option<(String, String)> {
    let mut parts = name.rsplitn(3, '-');
    let n = parts.next()?;
    let nanos = parts.next()?;
    let prefix = parts.next()?;
    if n.is_empty()
        || nanos.is_empty()
        || !n.bytes().all(|b| b.is_ascii_digit())
        || !nanos.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let task = task_ids
        .iter()
        .filter(|t| prefix.len() > t.len() + 1 && prefix.ends_with(&format!("-{t}")))
        .max_by_key(|t| t.len())?;
    let tier = prefix.strip_suffix(&format!("-{task}"))?;
    Some((tier.to_string(), task.clone()))
}

fn text_at(value: &Value, pointer: &str) -> Option<String> {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .map(str::to_string)
}

fn pin_label(value: &Value, pointer: &str) -> Option<String> {
    let provider = text_at(value, &format!("{pointer}/provider"))?;
    let model = text_at(value, &format!("{pointer}/model"))?;
    Some(format!("{provider}/{model}"))
}

/// Read a checkpoint directory's `meta.json` (and `allowances.json`'s prefix
/// cost). The task and tier come from the task-run directory the checkpoint
/// sits in (`<run>/checkpoints/<id>`).
pub fn load_checkpoint(dir: &Path, task_ids: &[String]) -> Result<CheckpointRef> {
    let meta: Value = serde_json::from_str(
        &std::fs::read_to_string(dir.join("meta.json"))
            .with_context(|| format!("reading {}/meta.json", dir.display()))?,
    )
    .with_context(|| format!("{}/meta.json is not JSON", dir.display()))?;
    let checkpoint_id =
        text_at(&meta, "/checkpoint_id").context("meta.json has no checkpoint_id")?;
    if dir.file_name().and_then(|n| n.to_str()) != Some(checkpoint_id.as_str()) {
        bail!(
            "{} is not named after its checkpoint id {checkpoint_id}",
            dir.display()
        );
    }
    let run_dir_name = dir
        .parent()
        .and_then(Path::parent)
        .and_then(Path::file_name)
        .and_then(|n| n.to_str())
        .unwrap_or("");
    let (tier, task_id) = parse_run_dir_name(run_dir_name, task_ids).with_context(|| {
        format!(
            "cannot tell the tier and task of {} from its run directory '{run_dir_name}'",
            dir.display()
        )
    })?;
    let prefix_cost_usd = std::fs::read_to_string(dir.join("allowances.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|a| a.pointer("/prefix_ledger/cost_usd").and_then(Value::as_f64));
    Ok(CheckpointRef {
        dir: dir.to_path_buf(),
        checkpoint_id,
        task_id,
        tier,
        stratum: text_at(&meta, "/stratum").unwrap_or_default(),
        audit_sample: meta
            .get("audit_sample")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        cohort_inclusion_probability: meta
            .get("cohort_inclusion_probability")
            .and_then(Value::as_f64)
            .unwrap_or(0.0),
        branches_supported: meta
            .get("branches_supported")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default(),
        fallback_action_id: text_at(&meta, "/fallback_action_id").unwrap_or_default(),
        prefix_cost_usd,
        session_provider: text_at(&meta, "/session_provider"),
        session_model: text_at(&meta, "/session_model"),
        recorded_escalation: pin_label(&meta, "/pins/roles/worker_escalation"),
        first_worker: pin_label(&meta, "/pins/first_attempt_worker"),
    })
}

fn wildcard_match(pattern: &[u8], text: &[u8]) -> bool {
    match pattern.split_first() {
        None => text.is_empty(),
        Some((b'*', rest)) => (0..=text.len()).any(|i| wildcard_match(rest, &text[i..])),
        Some((b'?', rest)) => !text.is_empty() && wildcard_match(rest, &text[1..]),
        Some((c, rest)) => text.first() == Some(c) && wildcard_match(rest, &text[1..]),
    }
}

/// Expand a path glob (`*` and `?` within a path segment) to the existing
/// directories it names, sorted. No shell is involved.
pub fn expand_glob(pattern: &str) -> Vec<PathBuf> {
    let mut current: Vec<PathBuf> = vec![if pattern.starts_with('/') {
        PathBuf::from("/")
    } else {
        PathBuf::new()
    }];
    for segment in pattern.split('/').filter(|s| !s.is_empty()) {
        let mut next: Vec<PathBuf> = Vec::new();
        for base in &current {
            if segment.contains('*') || segment.contains('?') {
                let read_from = if base.as_os_str().is_empty() {
                    PathBuf::from(".")
                } else {
                    base.clone()
                };
                let Ok(entries) = std::fs::read_dir(&read_from) else {
                    continue;
                };
                for entry in entries.flatten() {
                    let name = entry.file_name();
                    let Some(name) = name.to_str() else { continue };
                    if wildcard_match(segment.as_bytes(), name.as_bytes()) {
                        next.push(base.join(name));
                    }
                }
            } else {
                next.push(base.join(segment));
            }
        }
        current = next;
    }
    let mut dirs: Vec<PathBuf> = current.into_iter().filter(|p| p.is_dir()).collect();
    dirs.sort();
    dirs.dedup();
    dirs
}

// -- the schedule ---------------------------------------------------------------------

/// One scheduled branch run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BranchJob {
    pub checkpoint_id: String,
    pub branch: String,
    pub rep: u32,
    /// 1 for the scheduled run, 2 for the single infra rerun.
    pub attempt: u32,
    /// Position in the whole serial execution (rerun jobs continue the count).
    pub order_index: usize,
}

/// Pure: the serial schedule. Repetition is the OUTER loop (every checkpoint
/// gets repetition 1 before repetition 2, so a matched repetition completes
/// whole); within a repetition the checkpoints go in a seeded order; within a
/// checkpoint the branches go in a seeded rotation of a seeded base
/// permutation, with the rotation offsets a seeded permutation as well, so over
/// `n` repetitions each branch occupies each position exactly once (balanced)
/// while the first position is still randomised. Same inputs and seed always
/// give the same schedule.
pub fn plan_schedule(
    checkpoints: &[(String, Vec<String>)],
    reps: u32,
    order_seed: u64,
) -> Vec<BranchJob> {
    let mut jobs = Vec::new();
    for rep in 1..=reps {
        let mut order: Vec<usize> = (0..checkpoints.len()).collect();
        let rep_text = rep.to_string();
        shuffle(
            &mut order,
            mix_seed(order_seed, &["checkpoint-order", rep_text.as_str()]),
        );
        for index in order {
            let (id, legal) = &checkpoints[index];
            let n = legal.len();
            if n == 0 {
                continue;
            }
            let mut base: Vec<String> = legal.clone();
            base.sort();
            shuffle(&mut base, mix_seed(order_seed, &[id.as_str(), "base"]));
            let mut offsets: Vec<usize> = (0..n).collect();
            shuffle(
                &mut offsets,
                mix_seed(order_seed, &[id.as_str(), "offsets"]),
            );
            let offset = offsets[(rep as usize - 1) % n];
            for k in 0..n {
                jobs.push(BranchJob {
                    checkpoint_id: id.clone(),
                    branch: base[(k + offset) % n].clone(),
                    rep,
                    attempt: 1,
                    order_index: jobs.len(),
                });
            }
        }
    }
    jobs
}

// -- running and reporting --------------------------------------------------------------

/// What one live branch run produced.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BranchRun {
    /// The official judge on the final landed diff (`None`: not graded).
    pub landed_resolved: Option<bool>,
    /// The judge on the best unlanded candidate (`None`: not graded, e.g.
    /// because the landed diff resolved or no candidate existed).
    pub candidate_resolved: Option<bool>,
    pub candidate_source: Option<String>,
    /// All calls the branch made, successful or failed; `None` when unknown.
    pub cost_usd: Option<f64>,
    pub cost_estimated: bool,
    pub ledger_rows: u64,
    pub wall_secs: Option<f64>,
    /// Why the run is not a valid observation (provider outage, judge infra,
    /// restore failure, ...). Not a low-quality label.
    pub infra_reason: Option<String>,
    /// The pins the branch process reported in force (`branch-manifest.json`).
    pub effective_pins: Value,
    pub run_dir: Option<String>,
    pub harness_exit: Option<i32>,
    pub timed_out: bool,
    pub notes: Vec<String>,
}

/// Runs one branch to completion and judges it. The live implementation spawns
/// `permagent run --resume-checkpoint ... --branch ...`; tests inject a fake.
pub trait BranchExecutor {
    fn execute(&mut self, checkpoint: &CheckpointRef, job: &BranchJob) -> BranchRun;
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BranchRow {
    pub checkpoint_id: String,
    pub task_id: String,
    pub tier: String,
    /// The trigger cohort (`failure | uncertain | apparent_success`).
    pub cohort: String,
    pub audit_sample: bool,
    pub cohort_inclusion_probability: f64,
    pub branch: String,
    pub rep: u32,
    pub attempt: u32,
    pub order_index: Option<usize>,
    /// `run` or `unsupported_at_checkpoint`.
    pub status: String,
    pub landed_resolved: Option<bool>,
    pub candidate_resolved: Option<bool>,
    pub candidate_source: Option<String>,
    pub cost_usd: Option<f64>,
    pub cost_estimated: bool,
    pub ledger_rows: u64,
    pub prefix_cost_usd: Option<f64>,
    pub wall_secs: Option<f64>,
    pub infra_reason: Option<String>,
    pub effective_pins: Value,
    pub run_dir: Option<String>,
    pub harness_exit: Option<i32>,
    pub timed_out: bool,
    pub notes: Vec<String>,
}

fn row_for(checkpoint: &CheckpointRef, job: &BranchJob, run: BranchRun) -> BranchRow {
    BranchRow {
        checkpoint_id: checkpoint.checkpoint_id.clone(),
        task_id: checkpoint.task_id.clone(),
        tier: checkpoint.tier.clone(),
        cohort: checkpoint.stratum.clone(),
        audit_sample: checkpoint.audit_sample,
        cohort_inclusion_probability: checkpoint.cohort_inclusion_probability,
        branch: job.branch.clone(),
        rep: job.rep,
        attempt: job.attempt,
        order_index: Some(job.order_index),
        status: "run".to_string(),
        landed_resolved: run.landed_resolved,
        candidate_resolved: run.candidate_resolved,
        candidate_source: run.candidate_source,
        cost_usd: run.cost_usd,
        cost_estimated: run.cost_estimated,
        ledger_rows: run.ledger_rows,
        prefix_cost_usd: checkpoint.prefix_cost_usd,
        wall_secs: run.wall_secs,
        infra_reason: run.infra_reason,
        effective_pins: run.effective_pins,
        run_dir: run.run_dir,
        harness_exit: run.harness_exit,
        timed_out: run.timed_out,
        notes: run.notes,
    }
}

/// Rows for requested branches that are not legal at a checkpoint: visible in
/// the report so the analysis counts them as missing, never silently absent.
pub fn unsupported_rows(checkpoints: &[CheckpointRef], requested: &[String]) -> Vec<BranchRow> {
    let mut rows = Vec::new();
    for checkpoint in checkpoints {
        for (branch, reason) in checkpoint.unsupported_branches(requested) {
            rows.push(BranchRow {
                checkpoint_id: checkpoint.checkpoint_id.clone(),
                task_id: checkpoint.task_id.clone(),
                tier: checkpoint.tier.clone(),
                cohort: checkpoint.stratum.clone(),
                audit_sample: checkpoint.audit_sample,
                cohort_inclusion_probability: checkpoint.cohort_inclusion_probability,
                branch,
                rep: 0,
                attempt: 0,
                order_index: None,
                status: "unsupported_at_checkpoint".to_string(),
                landed_resolved: None,
                candidate_resolved: None,
                candidate_source: None,
                cost_usd: None,
                cost_estimated: false,
                ledger_rows: 0,
                prefix_cost_usd: checkpoint.prefix_cost_usd,
                wall_secs: None,
                infra_reason: Some(reason),
                effective_pins: Value::Null,
                run_dir: None,
                harness_exit: None,
                timed_out: false,
                notes: Vec::new(),
            });
        }
    }
    rows
}

/// Run `jobs` serially through `executor`, then rerun each infra-failed first
/// attempt ONCE. Every attempt is kept as its own row.
pub fn run_schedule(
    jobs: &[BranchJob],
    checkpoints: &[CheckpointRef],
    executor: &mut dyn BranchExecutor,
) -> Vec<BranchRow> {
    let by_id = |id: &str| checkpoints.iter().find(|c| c.checkpoint_id == id);
    let mut rows: Vec<BranchRow> = Vec::new();
    let mut next_index = jobs.len();
    let mut reruns: Vec<BranchJob> = Vec::new();
    for job in jobs {
        let Some(checkpoint) = by_id(&job.checkpoint_id) else {
            continue;
        };
        let run = executor.execute(checkpoint, job);
        if run.infra_reason.is_some() {
            reruns.push(BranchJob {
                attempt: 2,
                order_index: next_index,
                ..job.clone()
            });
            next_index += 1;
        }
        rows.push(row_for(checkpoint, job, run));
    }
    for job in reruns {
        let Some(checkpoint) = by_id(&job.checkpoint_id) else {
            continue;
        };
        let run = executor.execute(checkpoint, &job);
        rows.push(row_for(checkpoint, &job, run));
    }
    rows
}

/// The report: the schedule's parameters, the checkpoint index, every row and
/// a small tally (no verdict; the analysis is `tools/analyse-branches.py`).
pub fn render_report(
    checkpoints: &[CheckpointRef],
    requested: &[String],
    reps: u32,
    order_seed: u64,
    rows: &[BranchRow],
) -> Value {
    let infra = rows
        .iter()
        .filter(|r| r.status == "run" && r.infra_reason.is_some())
        .count();
    let total_cost: f64 = rows.iter().filter_map(|r| r.cost_usd).sum();
    let unknown_cost = rows
        .iter()
        .filter(|r| r.status == "run" && r.cost_usd.is_none())
        .count();
    json!({
        "schema": REPORT_SCHEMA,
        "order_seed": order_seed,
        "reps": reps,
        "branches_requested": requested,
        "checkpoints": checkpoints.iter().map(|c| json!({
            "checkpoint_id": c.checkpoint_id,
            "task_id": c.task_id,
            "tier": c.tier,
            "cohort": c.stratum,
            "audit_sample": c.audit_sample,
            "cohort_inclusion_probability": c.cohort_inclusion_probability,
            "branches_supported": c.branches_supported,
            "fallback_action_id": c.fallback_action_id,
            "prefix_cost_usd": c.prefix_cost_usd,
        })).collect::<Vec<_>>(),
        "rows": rows,
        "summary": {
            "rows": rows.len(),
            "run_rows": rows.iter().filter(|r| r.status == "run").count(),
            "infra_rows": infra,
            "unsupported_rows": rows.iter().filter(|r| r.status != "run").count(),
            "total_branch_cost_usd": total_cost,
            "rows_with_unknown_cost": unknown_cost,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn checkpoint(id: &str, supported: &[&str]) -> CheckpointRef {
        CheckpointRef {
            dir: PathBuf::from(id),
            checkpoint_id: id.to_string(),
            task_id: format!("task-{id}"),
            tier: "t".to_string(),
            stratum: "failure".to_string(),
            audit_sample: false,
            cohort_inclusion_probability: 1.0,
            branches_supported: supported.iter().map(|s| s.to_string()).collect(),
            fallback_action_id: "continue_with:p/esc".to_string(),
            prefix_cost_usd: Some(0.25),
            session_provider: None,
            session_model: None,
            recorded_escalation: Some("p/esc".to_string()),
            first_worker: Some("p/first".to_string()),
        }
    }

    const ALL: [&str; 4] = ["stop", "continue_same", "continue_with", "fallback"];

    fn requested() -> Vec<String> {
        ["stop", "continue_same", "continue_with:o/luna", "fallback"]
            .iter()
            .map(|s| s.to_string())
            .collect()
    }

    #[test]
    fn branch_ids_are_validated_and_listed_without_duplicates() {
        assert_eq!(validate_branch(" stop ").unwrap(), "stop");
        assert_eq!(
            validate_branch("continue_with: o / luna").unwrap(),
            "continue_with:o/luna"
        );
        for bad in [
            "",
            "go",
            "continue_with:",
            "continue_with:x",
            "continue_with:/m",
        ] {
            assert!(validate_branch(bad).is_err(), "{bad:?}");
        }
        assert_eq!(
            parse_branches("stop,continue_same").unwrap(),
            vec!["stop", "continue_same"]
        );
        assert!(parse_branches("stop,stop").is_err());
        assert!(parse_branches(" , ").is_err());
        assert_eq!(branch_kind("continue_with:o/luna"), "continue_with");
        assert_eq!(branch_kind("stop"), "stop");
    }

    #[test]
    fn legality_follows_support_and_the_distinct_fallback_rule() {
        let full = checkpoint("a", &ALL);
        assert_eq!(full.legal_branches(&requested()), requested());
        // Stop-only checkpoints (a success audit, or a spent escalation).
        let stop_only = checkpoint("b", &["stop"]);
        assert_eq!(stop_only.legal_branches(&requested()), vec!["stop"]);
        let reasons = stop_only.unsupported_branches(&requested());
        assert_eq!(reasons.len(), 3);
        assert!(reasons
            .iter()
            .all(|(_, why)| why.ends_with("not_supported_at_this_checkpoint")));
        // A fallback equal to the requested alternative is not distinct.
        let mut same = checkpoint("c", &ALL);
        same.recorded_escalation = Some("o/luna".to_string());
        let legal = same.legal_branches(&requested());
        assert!(!legal.contains(&"fallback".to_string()));
        assert!(same
            .unsupported_branches(&requested())
            .iter()
            .any(|(b, why)| b == "fallback" && why == "fallback_is_not_a_distinct_action"));
        // Nor is one equal to the first attempt's worker.
        let mut first = checkpoint("d", &ALL);
        first.recorded_escalation = first.first_worker.clone();
        assert!(!first
            .legal_branches(&requested())
            .contains(&"fallback".into()));
        // And with no recorded escalation there is none to run.
        let mut none = checkpoint("e", &ALL);
        none.recorded_escalation = None;
        assert!(!none
            .legal_branches(&requested())
            .contains(&"fallback".into()));
    }

    fn plan(reps: u32, seed: u64) -> Vec<BranchJob> {
        let legal: Vec<String> = ["stop", "continue_same", "continue_with:o/luna"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let cps: Vec<(String, Vec<String>)> = (0..5)
            .map(|i| (format!("ckpt-{i}"), legal.clone()))
            .collect();
        plan_schedule(&cps, reps, seed)
    }

    #[test]
    fn the_schedule_is_seeded_and_complete() {
        let a = plan(3, 20261007);
        assert_eq!(a, plan(3, 20261007));
        assert_ne!(
            a.iter().map(|j| &j.branch).collect::<Vec<_>>(),
            plan(3, 7).iter().map(|j| &j.branch).collect::<Vec<_>>()
        );
        // 5 checkpoints x 3 branches x 3 reps, each (checkpoint, rep, branch) once.
        assert_eq!(a.len(), 45);
        let mut seen = std::collections::BTreeSet::new();
        for job in &a {
            assert!(seen.insert((job.checkpoint_id.clone(), job.rep, job.branch.clone())));
            assert_eq!(job.attempt, 1);
        }
        // order_index is the position in the serial execution.
        assert!(a.iter().enumerate().all(|(i, j)| j.order_index == i));
        // Repetition is the outer loop: a matched repetition completes whole.
        let reps: Vec<u32> = a.iter().map(|j| j.rep).collect();
        let mut sorted = reps.clone();
        sorted.sort();
        assert_eq!(reps, sorted);
    }

    #[test]
    fn each_branch_takes_each_position_once_over_a_full_set_of_reps() {
        let jobs = plan(3, 99);
        let mut positions: BTreeMap<(String, String), Vec<usize>> = BTreeMap::new();
        for id in (0..5).map(|i| format!("ckpt-{i}")) {
            for rep in 1..=3u32 {
                let order: Vec<&BranchJob> = jobs
                    .iter()
                    .filter(|j| j.checkpoint_id == id && j.rep == rep)
                    .collect();
                assert_eq!(order.len(), 3);
                for (pos, job) in order.iter().enumerate() {
                    positions
                        .entry((id.clone(), job.branch.clone()))
                        .or_default()
                        .push(pos);
                }
            }
        }
        for ((id, branch), mut seen) in positions {
            seen.sort();
            assert_eq!(seen, vec![0, 1, 2], "{id} {branch}");
        }
    }

    #[test]
    fn checkpoints_with_no_legal_branch_schedule_nothing() {
        let cps = vec![
            ("a".to_string(), vec![]),
            ("b".to_string(), vec!["stop".to_string()]),
        ];
        let jobs = plan_schedule(&cps, 2, 1);
        assert_eq!(jobs.len(), 2);
        assert!(jobs.iter().all(|j| j.checkpoint_id == "b"));
    }

    struct Fake {
        calls: Vec<(String, String, u32, u32)>,
        infra_once: Vec<(String, u32)>,
    }

    impl BranchExecutor for Fake {
        fn execute(&mut self, checkpoint: &CheckpointRef, job: &BranchJob) -> BranchRun {
            self.calls.push((
                checkpoint.checkpoint_id.clone(),
                job.branch.clone(),
                job.rep,
                job.attempt,
            ));
            let infra =
                job.attempt == 1 && self.infra_once.contains(&(job.branch.clone(), job.rep));
            BranchRun {
                // Landed failed but the candidate was right: both survive.
                landed_resolved: Some(false),
                candidate_resolved: Some(true),
                candidate_source: Some("goal/x@abc1234".into()),
                cost_usd: Some(0.5),
                ledger_rows: 4,
                wall_secs: Some(12.0),
                infra_reason: infra.then(|| "provider_unavailable".to_string()),
                effective_pins: json!({"edit": job.branch}),
                ..Default::default()
            }
        }
    }

    #[test]
    fn rows_keep_landed_and_candidate_separate_and_every_cost() {
        let cps = vec![checkpoint("a", &ALL)];
        let jobs = plan_schedule(&[("a".to_string(), vec!["stop".to_string()])], 1, 1);
        let mut fake = Fake {
            calls: vec![],
            infra_once: vec![],
        };
        let rows = run_schedule(&jobs, &cps, &mut fake);
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(row.landed_resolved, Some(false));
        assert_eq!(row.candidate_resolved, Some(true));
        assert_eq!(row.candidate_source.as_deref(), Some("goal/x@abc1234"));
        assert_eq!(row.cost_usd, Some(0.5));
        assert_eq!(row.prefix_cost_usd, Some(0.25));
        assert_eq!(row.cohort, "failure");
        assert_eq!(row.status, "run");
        assert_eq!(row.effective_pins["edit"], "stop");
    }

    #[test]
    fn an_infra_run_is_rerun_once_and_both_attempts_are_kept() {
        let cps = vec![checkpoint("a", &ALL)];
        let legal: Vec<String> = vec!["stop".into(), "continue_same".into()];
        let jobs = plan_schedule(&[("a".to_string(), legal)], 2, 5);
        assert_eq!(jobs.len(), 4);
        let mut fake = Fake {
            calls: vec![],
            infra_once: vec![("continue_same".to_string(), 2)],
        };
        let rows = run_schedule(&jobs, &cps, &mut fake);
        assert_eq!(rows.len(), 5);
        let attempts: Vec<&BranchRow> = rows
            .iter()
            .filter(|r| r.branch == "continue_same" && r.rep == 2)
            .collect();
        assert_eq!(attempts.len(), 2);
        assert_eq!(attempts[0].attempt, 1);
        assert!(attempts[0].infra_reason.is_some());
        assert_eq!(attempts[1].attempt, 2);
        assert!(attempts[1].infra_reason.is_none());
        // The rerun is last, after the whole scheduled list, with the next index.
        assert_eq!(rows.last().unwrap().attempt, 2);
        assert_eq!(rows.last().unwrap().order_index, Some(4));
        // A rerun that is infra again is NOT rerun a second time.
        struct Always;
        impl BranchExecutor for Always {
            fn execute(&mut self, _: &CheckpointRef, _: &BranchJob) -> BranchRun {
                BranchRun {
                    infra_reason: Some("judge_infra".into()),
                    ..Default::default()
                }
            }
        }
        let rows = run_schedule(&jobs[..1], &cps, &mut Always);
        assert_eq!(rows.len(), 2);
    }

    #[test]
    fn unsupported_branches_are_rows_not_silence() {
        let cps = vec![checkpoint("a", &["stop"])];
        let rows = unsupported_rows(&cps, &requested());
        assert_eq!(rows.len(), 3);
        assert!(rows.iter().all(|r| r.status == "unsupported_at_checkpoint"
            && r.order_index.is_none()
            && r.infra_reason.is_some()));
        let report = render_report(&cps, &requested(), 3, 7, &rows);
        assert_eq!(report["schema"], REPORT_SCHEMA);
        assert_eq!(report["summary"]["unsupported_rows"], 3);
        assert_eq!(report["rows"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn run_directory_names_give_the_tier_and_the_longest_task() {
        let tasks = vec!["django-1".to_string(), "x-django-1".to_string()];
        assert_eq!(
            parse_run_dir_name("deepseek-django-1-123456-0", &tasks),
            Some(("deepseek".to_string(), "django-1".to_string()))
        );
        assert_eq!(
            parse_run_dir_name("t-x-django-1-123456-0", &tasks),
            Some(("t".to_string(), "x-django-1".to_string()))
        );
        assert_eq!(parse_run_dir_name("deepseek-other-123-0", &tasks), None);
        assert_eq!(parse_run_dir_name("not-a-run-dir", &tasks), None);
    }

    #[test]
    fn a_checkpoint_loads_from_its_meta_and_run_directory() {
        let root = tempfile::tempdir().unwrap();
        let dir = root
            .path()
            .join("deepseek-django-1-123456-0")
            .join("checkpoints")
            .join("ckpt-abc");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("meta.json"),
            json!({
                "checkpoint_id": "ckpt-abc",
                "stratum": "uncertain",
                "audit_sample": true,
                "cohort_inclusion_probability": 0.3333333333333333,
                "branches_supported": ["stop", "continue_same"],
                "fallback_action_id": "continue_with:p/esc",
                "session_provider": "deepseek",
                "pins": {
                    "roles": {"worker_escalation": {"provider": "p", "model": "esc"}},
                    "first_attempt_worker": {"provider": "p", "model": "first"}
                }
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            dir.join("allowances.json"),
            json!({"prefix_ledger": {"cost_usd": 0.42}}).to_string(),
        )
        .unwrap();
        let cp = load_checkpoint(&dir, &["django-1".to_string()]).unwrap();
        assert_eq!(cp.task_id, "django-1");
        assert_eq!(cp.tier, "deepseek");
        assert_eq!(cp.stratum, "uncertain");
        assert!(cp.audit_sample);
        assert_eq!(cp.prefix_cost_usd, Some(0.42));
        assert_eq!(cp.recorded_escalation.as_deref(), Some("p/esc"));
        assert_eq!(cp.first_worker.as_deref(), Some("p/first"));
        // A directory not named after its id is refused.
        let wrong = dir.parent().unwrap().join("ckpt-other");
        std::fs::rename(&dir, &wrong).unwrap();
        assert!(load_checkpoint(&wrong, &["django-1".to_string()]).is_err());
    }

    #[test]
    fn the_glob_expands_directories_deterministically() {
        let root = tempfile::tempdir().unwrap();
        for run in ["t-a-1-0", "t-b-1-1"] {
            for id in ["ckpt-2", "ckpt-1"] {
                std::fs::create_dir_all(root.path().join(run).join("checkpoints").join(id))
                    .unwrap();
            }
        }
        std::fs::write(
            root.path().join("t-a-1-0").join("checkpoints").join("x"),
            b"f",
        )
        .unwrap();
        let pattern = format!("{}/*/checkpoints/ckpt-*", root.path().display());
        let found = expand_glob(&pattern);
        assert_eq!(found.len(), 4);
        let mut sorted = found.clone();
        sorted.sort();
        assert_eq!(found, sorted);
        assert!(found.iter().all(|p| p.is_dir()));
        assert!(expand_glob(&format!("{}/nope/*", root.path().display())).is_empty());
        assert!(wildcard_match(b"ckpt-?", b"ckpt-1"));
        assert!(!wildcard_match(b"ckpt-?", b"ckpt-12"));
    }
}
