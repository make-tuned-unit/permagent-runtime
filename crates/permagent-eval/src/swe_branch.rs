//! `permagent-eval swe-branch` (G5b-3): run each legal branch from sealed
//! decision-boundary checkpoints, serially, in a seeded order, and judge the
//! result with the rejudge machinery. The pure core (schedule, rerun rule, rows)
//! is `permagent_eval::checkpoint_branches`; this file is the live process.
//!
//! Without `--execute` the command only prints the schedule and spends
//! nothing. A live run needs the operator's explicit `--execute` (and, for paid
//! providers, their own approval): this tool never starts one on its own.

use anyhow::{bail, Context, Result};
use clap::{Args, Parser};
use permagent_eval::checkpoint_branches::{
    expand_glob, load_checkpoint, parse_branches, plan_schedule, render_report, run_schedule,
    unsupported_rows, BranchExecutor, BranchJob, BranchRun, CheckpointRef,
};
use permagent_eval::cost::LedgerCostReader;
use permagent_eval::invocation::{build_invocation, recipe_with_prompt};
use permagent_eval::oracle::OracleOutcome;
use permagent_eval::rejudge::{rejudge_runs, RunDirRef};
use permagent_eval::runner::{
    cargo_target_dir, headless_drain_secs, operator_custom_providers_dir, seed_custom_providers,
    unique_stamp, HarnessRunner, RecipeSource, SubprocessHarnessRunner, SubprocessRecipeSource,
};
use permagent_eval::swebench::JudgeVerdict;
use permagent_eval::task::{load_task_set, Task};
use permagent_eval::tier::Tier;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::{record_swe_verdict, Cli, Command};

#[derive(Args, Debug)]
pub struct SweBranchArgs {
    /// Glob of sealed checkpoint directories, e.g.
    /// `'<runs>/*/checkpoints/ckpt-*'` (quote it: no shell expansion is needed).
    #[arg(long, value_name = "GLOB")]
    pub checkpoints: String,

    /// Comma-separated branches to run at every checkpoint where legal:
    /// `stop`, `continue_same`, `continue_with:<provider>/<model>` (one
    /// alternative per block), `fallback`.
    #[arg(long, value_name = "LIST")]
    pub branches: String,

    /// Matched repetitions per checkpoint (exploratory reporting uses 3).
    #[arg(long, default_value_t = 3)]
    pub reps: u32,

    /// Seed of the branch order (recorded in the report).
    #[arg(long, value_name = "N")]
    pub order_seed: u64,

    /// Output prefix: the report is written to `<OUT>-branches.json`.
    #[arg(long, value_name = "PATH")]
    pub out: PathBuf,

    /// The materialized tasks directory the checkpointed runs used.
    #[arg(long, value_name = "DIR")]
    pub tasks_dir: PathBuf,

    /// Where each branch's run directory (workspace, data, logs) is created
    /// (default: `<OUT>.runs`). Kept, so a branch can be re-judged.
    #[arg(long, value_name = "DIR")]
    pub runs_dir: Option<PathBuf>,

    /// The `permagent` binary the branches run.
    #[arg(long, default_value = "permagent")]
    pub permagent_bin: String,

    /// Tier to run the branches under (default: each checkpoint's own tier).
    #[arg(long, value_name = "NAME")]
    pub tier: Option<String>,

    /// Environment SET on every branch run, `KEY=VALUE` (repeatable): the
    /// source arm's own knobs, e.g. the single-owner pipeline switch.
    #[arg(long = "arm-env", value_name = "KEY=VALUE")]
    pub arm_env: Vec<String>,

    /// Environment variable NAMES removed from every branch run (repeatable).
    #[arg(long = "arm-unset", value_name = "NAME")]
    pub arm_unset: Vec<String>,

    /// Let the branch child read the OS keychain for provider secrets.
    #[arg(long)]
    pub use_keyring: bool,

    /// Pin the harness wall-clock ceiling of every branch run.
    #[arg(long, value_name = "N")]
    pub harness_timeout_secs: Option<u64>,

    /// Actually run the schedule. Without it the command prints the schedule
    /// and exits, spending nothing.
    #[arg(long)]
    pub execute: bool,
}

fn report_path(out: &Path) -> PathBuf {
    let mut name = out.as_os_str().to_owned();
    name.push("-branches.json");
    PathBuf::from(name)
}

pub fn run(args: SweBranchArgs) -> Result<()> {
    if args.reps == 0 {
        bail!("--reps must be at least 1");
    }
    let requested = parse_branches(&args.branches)?;
    let tasks = load_task_set(&args.tasks_dir)?;
    let task_ids: Vec<String> = tasks.iter().map(|t| t.spec.id.clone()).collect();
    let dirs = expand_glob(&args.checkpoints);
    if dirs.is_empty() {
        bail!("no checkpoint directory matches '{}'", args.checkpoints);
    }
    let mut checkpoints: Vec<CheckpointRef> = Vec::new();
    for dir in &dirs {
        checkpoints.push(load_checkpoint(dir, &task_ids)?);
    }
    let plan_input: Vec<(String, Vec<String>)> = checkpoints
        .iter()
        .map(|c| (c.checkpoint_id.clone(), c.legal_branches(&requested)))
        .collect();
    let jobs = plan_schedule(&plan_input, args.reps, args.order_seed);
    println!(
        "swe-branch: {} checkpoint(s), {} scheduled run(s) over {} repetition(s), order seed {}",
        checkpoints.len(),
        jobs.len(),
        args.reps,
        args.order_seed
    );
    for job in &jobs {
        println!(
            "  #{:<4} rep {} {} {}",
            job.order_index, job.rep, job.checkpoint_id, job.branch
        );
    }
    let mut unsupported = unsupported_rows(&checkpoints, &requested);
    for row in &unsupported {
        println!(
            "  skip {} {}: {}",
            row.checkpoint_id,
            row.branch,
            row.infra_reason.as_deref().unwrap_or("")
        );
    }
    if !args.execute {
        println!("swe-branch: dry run (no --execute); nothing was run and nothing was spent");
        return Ok(());
    }

    let runs_root = args.runs_dir.clone().unwrap_or_else(|| {
        let mut name = args.out.as_os_str().to_owned();
        name.push(".runs");
        PathBuf::from(name)
    });
    std::fs::create_dir_all(&runs_root)
        .with_context(|| format!("creating {}", runs_root.display()))?;
    let mut arm_env: Vec<(String, String)> = Vec::new();
    for pair in &args.arm_env {
        let (k, v) = pair
            .split_once('=')
            .with_context(|| format!("--arm-env '{pair}' is not KEY=VALUE"))?;
        arm_env.push((k.to_string(), v.to_string()));
    }
    let mut executor = LiveBranchExecutor {
        args: &args,
        tasks,
        runs_root,
        arm_env,
        verdict_dir: {
            let mut name = args.out.as_os_str().to_owned();
            name.push(".verdicts");
            PathBuf::from(name)
        },
    };
    let mut rows = run_schedule(&jobs, &checkpoints, &mut executor);
    rows.append(&mut unsupported);
    let report = render_report(&checkpoints, &requested, args.reps, args.order_seed, &rows);
    let path = report_path(&args.out);
    std::fs::write(&path, serde_json::to_string_pretty(&report)?)
        .with_context(|| format!("writing {}", path.display()))?;
    println!(
        "swe-branch: wrote {} ({} rows, {} infra)",
        path.display(),
        report["summary"]["rows"],
        report["summary"]["infra_rows"]
    );
    Ok(())
}

struct LiveBranchExecutor<'a> {
    args: &'a SweBranchArgs,
    tasks: Vec<Task>,
    runs_root: PathBuf,
    arm_env: Vec<(String, String)>,
    verdict_dir: PathBuf,
}

impl BranchExecutor for LiveBranchExecutor<'_> {
    fn execute(&mut self, checkpoint: &CheckpointRef, job: &BranchJob) -> BranchRun {
        match self.try_execute(checkpoint, job) {
            Ok(run) => run,
            Err(error) => BranchRun {
                infra_reason: Some(format!("scheduler: {error:#}")),
                ..Default::default()
            },
        }
    }
}

impl LiveBranchExecutor<'_> {
    fn try_execute(&self, checkpoint: &CheckpointRef, job: &BranchJob) -> Result<BranchRun> {
        let task = self
            .tasks
            .iter()
            .find(|t| t.spec.id == checkpoint.task_id)
            .with_context(|| format!("task '{}' is not in the tasks dir", checkpoint.task_id))?;
        let tier_name = self
            .args
            .tier
            .clone()
            .unwrap_or_else(|| checkpoint.tier.clone());
        let tier = Tier::builtin(&tier_name)
            .with_context(|| format!("unknown tier '{tier_name}' (pass --tier)"))?;

        let stamp = unique_stamp();
        let run_dir = self
            .runs_root
            .join(format!("{}-{}-{}", tier.name, task.spec.id, stamp));
        let workspace = run_dir.join("workspace");
        let data_root = run_dir.join("data");
        let logs = run_dir.join("logs");
        for dir in [&workspace, &data_root, &logs] {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        seed_custom_providers(&data_root, operator_custom_providers_dir().as_deref())?;

        let bin = &self.args.permagent_bin;
        let base_recipe = SubprocessRecipeSource
            .base_recipe_yaml(&task.spec.recipe, bin)
            .with_context(|| format!("resolving base recipe '{}'", task.spec.recipe))?;
        let recipe_path = run_dir.join("recipe.yaml");
        std::fs::write(
            &recipe_path,
            recipe_with_prompt(&base_recipe, "Resume from a sealed checkpoint."),
        )?;
        let mut inv = build_invocation(
            &task.spec,
            &tier,
            &workspace,
            &data_root,
            &recipe_path,
            bin,
            self.args.use_keyring,
        );
        inv.args.push("--resume-checkpoint".to_string());
        inv.args.push(checkpoint.dir.to_string_lossy().into_owned());
        inv.args.push("--branch".to_string());
        inv.args.push(job.branch.clone());

        let timeout_secs = task
            .spec
            .resolved_harness_timeout_secs(&tier, self.args.harness_timeout_secs);
        let env = |k: &str, v: String| (k.to_string(), v);
        inv.envs.extend([
            env("PERMAGENT_HEADLESS_AUTOLAND", "1".to_string()),
            env(
                permagent_eval::landing::UNATTENDED_BEST_EFFORT_ENV,
                "1".to_string(),
            ),
            env("PERMAGENT_WORKER_READ_FENCE", "1".to_string()),
            env(
                "PERMAGENT_HEADLESS_DRAIN_SECS",
                headless_drain_secs(timeout_secs).to_string(),
            ),
            env(
                "PERMAGENT_RECEIPTS_SIDECAR",
                run_dir
                    .join("harness-receipts.txt")
                    .to_string_lossy()
                    .into_owned(),
            ),
            env(
                "CARGO_TARGET_DIR",
                cargo_target_dir(&run_dir).to_string_lossy().into_owned(),
            ),
            env(
                "PERMAGENT_BRANCH_OUT",
                run_dir.to_string_lossy().into_owned(),
            ),
            // A branch never captures further checkpoints.
            env("PERMAGENT_CHECKPOINT_CAPTURE", "off".to_string()),
            env("PERMAGENT_EXPERIMENT_LABEL", "swe-branch".to_string()),
            env("PERMAGENT_EXPERIMENT_ARM", job.branch.clone()),
            env("PERMAGENT_EXPERIMENT_BLOCK", checkpoint.stratum.clone()),
            env("PERMAGENT_EXPERIMENT_REPETITION", job.rep.to_string()),
            env(
                "PERMAGENT_EXPERIMENT_TASK_ORDER_SEED",
                self.args.order_seed.to_string(),
            ),
        ]);
        inv.unset_envs.extend(self.args.arm_unset.iter().cloned());
        inv.envs.extend(self.arm_env.iter().cloned());

        let harness = SubprocessHarnessRunner.run(
            &inv,
            Duration::from_secs(timeout_secs),
            &logs.join("harness.log"),
        )?;

        // The branch process writes the manifest once it has validated the
        // checkpoint and applied the pins; without it nothing ran.
        let manifest: Option<serde_json::Value> =
            std::fs::read_to_string(run_dir.join("branch-manifest.json"))
                .ok()
                .and_then(|text| serde_json::from_str(&text).ok());
        let effective_pins = manifest
            .as_ref()
            .and_then(|m| m.get("effective_pins").cloned())
            .unwrap_or(serde_json::Value::Null);

        // Judge the final state with the rejudge machinery (landed and
        // candidate verdicts stay separate in the result row).
        let run_ref = RunDirRef {
            tier: tier.name.clone(),
            task_id: task.spec.id.clone(),
            dir: run_dir.clone(),
            nanos: stamp
                .split('-')
                .next()
                .and_then(|n| n.parse().ok())
                .unwrap_or(0),
        };
        let mut judge = |task: &Task, run: &RunDirRef| -> JudgeVerdict {
            judge_workspace_of(task, run, &self.verdict_dir)
        };
        let reports = rejudge_runs(
            std::slice::from_ref(task),
            std::slice::from_ref(&run_ref),
            None,
            &LedgerCostReader,
            &mut judge,
        );
        let result = reports
            .into_iter()
            .next()
            .and_then(|r| r.results.into_iter().next())
            .context("the rejudge produced no result row")?;

        let landed_resolved = match result.oracle {
            OracleOutcome::Pass => Some(true),
            OracleOutcome::Fail => Some(false),
            _ => None,
        };
        let mut notes = Vec::new();
        let mut infra_reason = None;
        if manifest.is_none() {
            infra_reason = Some(
                "branch_did_not_start: no branch manifest (the checkpoint or branch failed \
                 validation, or the restore failed closed; see logs/harness.log)"
                    .to_string(),
            );
        } else if landed_resolved.is_none() {
            infra_reason = Some(match &result.provider_error {
                Some(marker) => format!("provider_unavailable: {marker}"),
                None => format!(
                    "judge_unavailable: {}",
                    result.note.clone().unwrap_or_default()
                ),
            });
        }
        if harness.timed_out {
            notes.push("harness_timed_out".to_string());
        }
        if crate::swe_branch::branch_is_stop(&job.branch) && result.cost.ledger_rows > 0 {
            notes.push(format!(
                "stop_branch_recorded_{}_ledger_rows",
                result.cost.ledger_rows
            ));
        }
        Ok(BranchRun {
            landed_resolved,
            candidate_resolved: result.candidate_resolved,
            candidate_source: result.candidate_source.clone(),
            cost_usd: result.cost.usd,
            cost_estimated: result.cost.estimated,
            ledger_rows: result.cost.ledger_rows,
            wall_secs: Some(harness.duration.as_secs_f64()),
            infra_reason,
            effective_pins,
            run_dir: Some(run_dir.to_string_lossy().into_owned()),
            harness_exit: harness.exit,
            timed_out: harness.timed_out,
            notes,
        })
    }
}

pub fn branch_is_stop(branch: &str) -> bool {
    branch == "stop"
}

/// Judge one kept branch workspace with the flags from its task's own
/// `task.yaml` (the same call `swe-rejudge` makes), never the harness.
fn judge_workspace_of(task: &Task, run: &RunDirRef, verdict_dir: &Path) -> JudgeVerdict {
    let mut argv = vec!["permagent-eval".to_string()];
    argv.extend(task.spec.test.iter().skip(1).cloned());
    let parsed = match Cli::try_parse_from(&argv) {
        Ok(Cli {
            command: Command::SweJudge(a),
        }) => a,
        Ok(_) | Err(_) => {
            return JudgeVerdict::infra_error_for_workspace(
                &task.spec.id,
                format!(
                    "task.yaml's test argv is not a swe-judge call: {}",
                    task.spec.test.join(" ")
                ),
                &run.workspace(),
            )
        }
    };
    let mut judge_args = parsed;
    judge_args.workspace = run.workspace();
    judge_args.patch_file = None;
    judge_args.empty = false;
    judge_args.host.verdict_dir = Some(verdict_dir.to_path_buf());
    let cfg = judge_args.host.to_config();
    let exec = permagent_eval::swebench::SshExec {
        target: cfg.ssh_target.clone(),
    };
    let (verdict, landed, candidate) = match std::fs::canonicalize(&judge_args.workspace) {
        Ok(ws) => {
            let loaded =
                permagent_eval::swebench::LoadedSlice::load(&judge_args.slice).and_then(|s| {
                    Ok((
                        s.entry(&judge_args.instance)?.clone(),
                        s.instance(&judge_args.instance)?.clone(),
                    ))
                });
            match loaded {
                Ok((entry, inst)) => {
                    let j = permagent_eval::swebench::judge_workspace(
                        &inst, &entry, &ws, &cfg, &exec, None,
                    );
                    (j.verdict, j.landed_patch, j.candidate_patch)
                }
                Err(e) => (
                    JudgeVerdict::infra_error_for_workspace(
                        &task.spec.id,
                        format!("judge error: {e:#}"),
                        &ws,
                    ),
                    None,
                    None,
                ),
            }
        }
        Err(e) => (
            JudgeVerdict::infra_error(&task.spec.id, format!("judge error: {e:#}")),
            None,
            None,
        ),
    };
    if let Err(e) = record_swe_verdict(
        verdict_dir,
        &verdict,
        landed.as_deref(),
        candidate.as_deref(),
    ) {
        eprintln!("swe-branch: could not write verdict: {e:#}");
    }
    verdict
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_report_path_appends_the_branches_suffix() {
        assert_eq!(
            report_path(Path::new("/tmp/out/g5b")),
            PathBuf::from("/tmp/out/g5b-branches.json")
        );
    }

    #[test]
    fn only_the_stop_branch_is_held_to_zero_ledger_rows() {
        assert!(branch_is_stop("stop"));
        assert!(!branch_is_stop("continue_same"));
        assert!(!branch_is_stop("continue_with:o/luna"));
    }
}
