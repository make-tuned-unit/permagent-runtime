//! `permagent-eval` — run the curated coding task set against the Permagent
//! coding harness under one or more model tiers, then report pass-rate, $/solved
//! and median $/task.
//!
//! Subcommands:
//! - `run`      — execute tasks under the given tier(s) and print/write a report.
//! - `ab`       — run the suite twice under two configurations at ONE tier and
//!   report the paired delta, with the 30-run honesty guard enforced.
//! - `report`   — re-render a saved `ab` result file (no models are called).
//! - `knobs`    — list the harness knobs that are A/B-able from the environment.
//! - `tier0`    — the $0 offline harness-loop metrics against a scripted mock
//!   model on loopback (no provider is contacted, nothing is spent).
//! - `plan`     — print the exact `permagent run` invocations without executing
//!   (safe anywhere; no models are called).
//! - `list`     — list the bundled tasks.
//! - `validate` — load and validate every task spec.
//! - `qualify`  — validate retained held-out evidence and emit a scorecard.
//! - `regrade`  — re-grade a report file's pre-K15 `errored: provider
//!   unavailable` verdicts from its already-paid-for run directories (no
//!   models are called, nothing is spent).
//! - `swe-materialize` — turn a pinned SWE-bench slice into a `--tasks-dir`
//!   of ordinary tasks (repo at `base_commit`, issue as the prompt).
//! - `swe-live-materialize` — the same for a SWE-bench-Live slice + local
//!   dataset export (`swe_live` module, X9a).
//! - `swe-judge` — the oracle those tasks call: apply the workspace's diff in
//!   the instance's arm64 image on a remote Docker host and grade the tests.
//! - `swe-summary` — per-task cost / model calls / wall time and $/solved for
//!   the SWE-bench tasks in a `run --format json` report.
//! - `swe-rejudge` — re-judge kept SWE-bench run directories (landed diff
//!   plus the unlanded goal-branch candidate) and rewrite their report rows
//!   from the kept ledgers/receipts. No harness, no model calls.
//! - `swe-replay` — re-apply acceptance policies (`recorded`, `filters_only`,
//!   `filters_plus_review_score`, `reviewer_veto`, `confident`) over the candidates kept
//!   runs logged and report the funnel (solved / landed-correct / lost /
//!   landed-wrong) with a paired sign test between policies (X0). No harness,
//!   no model calls.
//! - `swe-critic-replay` — run the issue-reconstruction critic (lane C) over
//!   every judged tip's stored patch with the configured review model and count
//!   the wrong tips it flags against the correct ones (two model calls per tip).
//! - `swe-selector-bench` — score deterministic selectors on saved verdict
//!   pools (no models); Astra review 2026-10-07 zero-cost gate.
//! - `graduate` — fold retained run reports into the capability directory's
//!   durable per-role evidence (D1, `docs/orchestrator/
//!   CODING_HARNESS_ROLE_GRADUATION_DAG.md` G2).

// Astra review 2026-10-07: the executable bridge avoids a crate dependency cycle.
mod env_audit;

use anyhow::{bail, Context, Result};
use clap::{Args, Parser, Subcommand};
use permagent_eval::{
    ExitGateReceipt, ProgramDag, ProgramFrontier, ProgramReopen, ProgramTransition,
};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
// NOTE: deliberately NOT `use std::process::Command;` — this file already
// declares its own CLI `enum Command` (the clap subcommand enum below), and
// importing the std type shadows/conflicts with every `Command::Variant`
// reference. New code that needs to spawn a process must fully-qualify
// `std::process::Command`.

use permagent_eval::ab::{self, AbReport, ArmConfig, Knob};
use permagent_eval::cost::LedgerCostReader;
use permagent_eval::graduate::{
    default_directory_path, describe_change, graduate_runs_into_directory_with_smoke,
    GraduateRequest, WorkflowRole,
};
use permagent_eval::invocation::build_invocation;
use permagent_eval::metrics::TaskResult;
use permagent_eval::provider_unavailable;
use permagent_eval::qualification::{
    build_run_qualification_record, build_token_verdict,
    qualification_input_with_token_comparisons, BinaryProvenance, CapabilityVerdict,
    QualificationInput, RunQualificationRecord, TokenComparisons,
};
use permagent_eval::report::{
    overall_dag_selection_pct, render_json, render_markdown, render_text, TierReport,
};
use permagent_eval::runner::{
    run_tier, BudgetTracker, Deps, RunConfig, SubprocessHarnessRunner, SubprocessOracleRunner,
    SubprocessRecipeSource,
};
use permagent_eval::task::{load_task_set, select_tasks_in_dir, Task};
use permagent_eval::tier::Tier;
use permagent_eval::tier0;

// Lane D2 (benchmark runs b28 2026-10-04, b33 2026-10-06): std's `println!`/
// `eprintln!` PANIC when the write fails, and on a full disk (output
// redirected to a log file) `run` died in `std::io::stdio` after 46/59 and
// 56/59 tasks without writing a report. Shadow both for this whole binary
// with versions that ignore the error.
macro_rules! println {
    () => {
        permagent_eval::runner::safe_println("")
    };
    ($($arg:tt)*) => {
        permagent_eval::runner::safe_println(&format!($($arg)*))
    };
}
macro_rules! eprintln {
    () => {
        permagent_eval::runner::safe_eprintln("")
    };
    ($($arg:tt)*) => {
        permagent_eval::runner::safe_eprintln(&format!($($arg)*))
    };
}

// G5b-3: the checkpoint branch scheduler (declared after the print macros so it
// shares them).
mod swe_branch;

/// The task set bundled with this crate (used when `--tasks-dir` is omitted).
const DEFAULT_TASKS_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tasks");

#[derive(Parser, Debug)]
#[command(
    name = "permagent-eval",
    about = "Objectively measure the Permagent coding harness: pass-rate + $/solved, cheap vs frontier",
    version
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Audit task environments through the real harness, with no model calls.
    EnvAudit(env_audit::Args),
    /// Run the task set under one or more tiers and report results.
    Run(RunArgs),
    /// Paired A/B: run the task set under two configurations at ONE tier,
    /// N repeats each, and report the delta with the honesty guard enforced.
    Ab(AbArgs),
    /// Re-render a saved `ab` result file. Calls no models.
    Report(ReportArgs),
    /// List the harness knobs that can be A/B'd from the environment.
    Knobs,
    /// Tier 0: the $0 offline harness-loop metrics against a scripted mock
    /// model on loopback. No provider is contacted and nothing is spent.
    Tier0(Tier0Args),
    /// Read a provider's account balance (DeepSeek today) for billing
    /// reconciliation. Exit 2 when the provider has no known balance endpoint.
    Balance(BalanceArgs),
    /// Print the constructed harness invocations without running them.
    Plan(PlanArgs),
    /// List the bundled tasks.
    List(TasksDirArg),
    /// Validate every task spec (parse + invariants + id/dir coupling).
    Validate(TasksDirArg),
    /// Validate retained held-out evidence and emit its derived scorecard.
    Qualify(QualifyArgs),
    /// K16: re-grade pre-K15 `errored: provider unavailable` tasks against
    /// K15's own-provider rule, from an existing `--record`'s run
    /// directories — no models are called, nothing is spent.
    Regrade(RegradeArgs),
    /// D1: fold retained run reports into the capability directory's
    /// durable per-role evidence (`docs/orchestrator/
    /// CODING_HARNESS_ROLE_GRADUATION_DAG.md` G2).
    Graduate(GraduateArgs),
    /// Inventory production provider/process dispatch seams without running a model.
    DispatchInventory(DispatchInventoryArgs),
    /// Print the models each provider's API reported on its last successful
    /// refresh (the daemon's stored inventory), for picking current names.
    Models(ModelsArgs),
    /// Materialize a pinned SWE-bench slice into a tasks directory for `run`.
    SweMaterialize(SweMaterializeArgs),
    /// Materialize a SWE-bench-Live slice (rows from a local export) into a
    /// tasks directory for `run`; same layout as `swe-materialize`. `--slice`
    /// is the Live slice YAML; `--instance` narrows it (original or lowercase
    /// ids); `--spares` is ignored. For an x86 Linux judge host also pass
    /// `--docker-host unix:///var/run/docker.sock --remote-path-prefix
    /// /usr/bin:/usr/local/bin --no-trim-colima --container-memory 16g`.
    SweLiveMaterialize(SweLiveMaterializeArgs),
    /// Judge one SWE-bench instance (the oracle a materialized task runs).
    SweJudge(SweJudgeArgs),
    /// Summarize the SWE-bench tasks of a `run --format json` report.
    SweSummary(SweSummaryArgs),
    /// Re-judge kept SWE-bench run directories offline (no harness, no model
    /// calls) and write a fresh `run --format json`-shaped report.
    SweRejudge(SweRejudgeArgs),
    /// Replay acceptance policies over the candidates kept runs logged (no
    /// harness, no model calls) and report the funnel per policy.
    SweReplay(SweReplayArgs),
    /// Build the authoritative per-task manifest for a run report.
    SweManifest(SweManifestArgs),
    /// Run the issue-reconstruction critic over every judged tip (two model
    /// calls per tip, the configured review model) and report how many wrong
    /// and how many correct tips it flags.
    SweCriticReplay(SweCriticReplayArgs),
    /// Score deterministic selectors on saved candidate pools (no model calls).
    SweSelectorBench(permagent_eval::selector_bench::Args),
    /// G5b-3: run each legal branch (`stop`, `continue_same`, one alternative,
    /// `fallback`) from sealed decision-boundary checkpoints, serially in a
    /// seeded order, and judge each (landed and candidate verdicts kept
    /// separate). Without `--execute` it only prints the schedule.
    SweBranch(swe_branch::SweBranchArgs),
    /// Inspect or advance the master program manifest. The existing Permagent
    /// roadmap remains the execution authority; this command only validates
    /// and records explicit child-DAG exit receipts.
    Program {
        #[command(subcommand)]
        command: ProgramCommand,
    },
}

#[derive(Subcommand, Debug)]
enum ProgramCommand {
    /// Read-only manifest validation and frontier summary.
    Validate(ProgramInspectArgs),
    /// Read-only projection of active, ready, approval-required and blocked nodes.
    Frontier(ProgramInspectArgs),
    /// Apply explicit exit-gate receipts and optionally hand them to the
    /// authenticated daemon for roadmap continuation.
    Transition(ProgramTransitionArgs),
    /// Reopen a passed node after a retained regression and reset its descendants.
    Reopen(ProgramReopenArgs),
}

#[derive(Args, Debug)]
struct ProgramInspectArgs {
    /// Master program YAML manifest to inspect.
    #[arg(long, value_name = "FILE")]
    manifest: PathBuf,

    /// Summary format.
    #[arg(
        long,
        value_parser = clap::builder::PossibleValuesParser::new(["text", "json"]),
        default_value = "text"
    )]
    format: String,
}

#[derive(Args, Debug)]
struct ProgramTransitionArgs {
    /// Master program YAML manifest to transition.
    #[arg(long, value_name = "FILE")]
    manifest: PathBuf,

    /// Active child-DAG node whose exit gates were completed.
    #[arg(long, value_name = "NODE")]
    node: String,

    /// Explicit receipt in the form `gate=passed` or `gate=failed`; repeat for
    /// every declared exit gate. Failed receipts are reported by the pure
    /// controller and never write a manifest.
    #[arg(long = "receipt", value_name = "GATE=STATUS", required = true)]
    receipts: Vec<String>,

    /// Existing mapped goal that completed this program node. Required with
    /// --daemon; no goals are created from a manifest path.
    #[arg(long, value_name = "GOAL-ID", requires = "daemon")]
    goal: Option<String>,

    /// Send the validated transition to the authenticated loopback daemon.
    /// Without this flag the command remains manifest-only.
    #[arg(long)]
    daemon: bool,

    /// Write the transitioned manifest to this new path atomically.
    #[arg(long, value_name = "FILE", conflicts_with = "in_place")]
    out: Option<PathBuf>,

    /// Atomically replace the input manifest after a successful transition.
    #[arg(long, conflicts_with = "out")]
    in_place: bool,

    /// Summary format printed after a successful in-memory transition.
    #[arg(
        long,
        value_parser = clap::builder::PossibleValuesParser::new(["text", "json"]),
        default_value = "text"
    )]
    format: String,
}

#[derive(Args, Debug)]
struct ProgramReopenArgs {
    /// Master program YAML manifest to reopen.
    #[arg(long, value_name = "FILE")]
    manifest: PathBuf,

    /// Earliest passed child-DAG node that owns the retained regression.
    #[arg(long, value_name = "NODE")]
    node: String,

    /// Evidence-backed reason for reopening the node.
    #[arg(long, value_name = "REASON", required = true)]
    reason: String,

    /// Write the reopened manifest to this new path atomically.
    #[arg(long, value_name = "FILE", conflicts_with = "in_place")]
    out: Option<PathBuf>,

    /// Atomically replace the input manifest after a successful reopen.
    #[arg(long, conflicts_with = "out")]
    in_place: bool,

    /// Summary format printed after a successful in-memory reopen.
    #[arg(
        long,
        value_parser = clap::builder::PossibleValuesParser::new(["text", "json"]),
        default_value = "text"
    )]
    format: String,
}

#[derive(Args, Debug)]
struct QualifyArgs {
    /// JSON evidence file produced by the outer evaluation DAG: the abstract
    /// `QualificationInput` shape (already classified per area). Use `-` for
    /// stdin. Mutually exclusive with `--record`.
    #[arg(long, value_name = "FILE", conflicts_with = "records")]
    input: Option<PathBuf>,

    /// One or more per-invocation qualification records — the `<out>.qual.json`
    /// sidecar `run`/`ab` write alongside their own `--out` — to fold into the
    /// nine tracked areas before validating. Repeatable; each file may hold
    /// one record or a JSON array of them (`run` writes one per tier, `ab`
    /// one per arm). Requires `--heldout-task` (at least one): which tasks are
    /// held-out is a policy decision the raw records do not carry.
    #[arg(long = "record", value_name = "FILE")]
    records: Vec<PathBuf>,

    /// Locked token baseline; must contain exactly one qualification record.
    #[arg(
        long,
        value_name = "FILE",
        requires = "records",
        conflicts_with = "input"
    )]
    token_baseline: Option<PathBuf>,

    /// Passing token reference records; repeatable, accepts objects or arrays.
    #[arg(
        long = "reference-record",
        value_name = "FILE",
        requires = "records",
        conflicts_with = "input"
    )]
    reference_records: Vec<PathBuf>,

    /// Task id(s) used while optimizing a candidate (pairs with `--record`).
    #[arg(long = "optimizer-task", value_name = "ID")]
    optimizer_tasks: Vec<String>,

    /// Held-out task id(s) (pairs with `--record`); at least one is required
    /// when `--record` is used.
    #[arg(long = "heldout-task", value_name = "ID", requires = "records")]
    heldout_tasks: Vec<String>,

    /// Benchmark version label recorded on the derived `QualificationInput`
    /// when building it from `--record` files (ignored with `--input`, which
    /// already carries its own).
    #[arg(long, value_name = "LABEL", default_value = "eval-records-v1")]
    benchmark_version: String,

    /// Also write the derived scorecard to this file.
    #[arg(long, value_name = "FILE")]
    out: Option<PathBuf>,
}

/// K16: re-grade a report file's pre-K15 `errored: provider unavailable`
/// verdicts, from the run directories the original invocation already paid
/// for. See `cmd_regrade`'s doc for the full rule.
#[derive(Args, Debug)]
struct RegradeArgs {
    /// A report JSON file written by `run --format json --out FILE` (the
    /// `tiers[].tasks[]` shape `report::render_json` produces). Never
    /// modified.
    #[arg(long, value_name = "FILE")]
    record: PathBuf,

    /// The `--runs-dir` scratch directory the original `run` invocation used
    /// (must have been run with `--keep`, or otherwise still hold its
    /// `<tier>-<task_id>-<nanos>-<n>` run directories).
    #[arg(long, value_name = "DIR")]
    runs_dir: PathBuf,

    /// The `tiers[].tier` name (in --record) to re-grade.
    #[arg(long, value_name = "NAME")]
    tier: String,

    /// Where to write the regraded record. A sibling `<out>.qual.json` is
    /// also written when `<record>.qual.json` exists (see `cmd_regrade`'s
    /// doc). Never the same path as --record.
    #[arg(long, value_name = "FILE")]
    out: PathBuf,
}

#[derive(Args, Debug)]
struct GraduateArgs {
    /// One or more retained run report JSON files, as written by
    /// `permagent-eval run --format json --out FILE` (repeatable; passed in
    /// the order the streak should be evaluated, oldest first, when the
    /// files don't carry their own `generated_at`). When `FILE.qual.json`
    /// (the sidecar every `run`/`ab` invocation also writes) exists next to
    /// `FILE`, it is read INSTEAD of `FILE` for that run — see
    /// `permagent_eval::graduate`'s module doc's "What counts as the
    /// record" section; a qual.json-sourced run requires `--snapshot-date`
    /// since the sidecar carries no `generated_at`.
    #[arg(long = "run", value_name = "FILE", required = true)]
    runs: Vec<PathBuf>,

    /// Provider id, required only when a run record doesn't carry one.
    #[arg(long)]
    provider: Option<String>,

    /// Model string, required only when a run record doesn't carry one.
    #[arg(long)]
    model: Option<String>,

    /// Workflow role this evidence applies to: orchestrate (alias: hard),
    /// edit, mechanical, review, or local. Defaults to `orchestrate` (a
    /// `permagent-eval run --tier` invocation drives the harness's full
    /// main loop end-to-end on each task) unless --worker is given.
    #[arg(long)]
    role: Option<String>,

    /// This run represents worker-role (not coordinator) fixtures; role
    /// defaults to `edit` when --role is omitted (routing_matrix::
    /// capability_for_category's own doc: "EDIT ... is the evidence every
    /// fixture capability here ultimately measures").
    #[arg(long)]
    worker: bool,

    /// Required smoke fixture for a role without a built-in one. Every
    /// --run must have a qualification sidecar. Existing role defaults stand.
    #[arg(long, value_name = "TASK_ID")]
    smoke_task_id: Option<String>,

    /// Fallback date (YYYY-MM-DD) for a run record with no `generated_at`.
    #[arg(long, value_name = "YYYY-MM-DD")]
    snapshot_date: Option<String>,

    /// Capability directory JSON file to read and update. Defaults to the
    /// same path the running harness uses
    /// (`permagent_eval::graduate::default_directory_path`, which mirrors
    /// `crates/goose/src/cost_router/capability_directory.rs`'s
    /// `CapabilityDirectory::default_path` by hand — see `graduate.rs`'s
    /// module doc for why this crate cannot call that function directly).
    #[arg(long, value_name = "FILE")]
    directory: Option<PathBuf>,

    /// Print the resulting card diff without writing anything.
    #[arg(long)]
    dry_run: bool,
}

#[derive(Args, Debug)]
struct ModelsArgs {
    /// Inventory database (default: `<PERMAGENT_PATH_ROOT or ~/.permagent>/spectral/permagent.db`).
    #[arg(long, value_name = "FILE")]
    db: Option<PathBuf>,

    /// Show only this provider.
    #[arg(long)]
    provider: Option<String>,

    /// Render JSON rather than text.
    #[arg(long)]
    json: bool,
}

#[derive(Args, Debug)]
struct DispatchInventoryArgs {
    /// Production Rust source root to scan (for example crates/goose/src).
    #[arg(long, value_name = "DIR")]
    root: PathBuf,

    /// Require every paid-capable seam to have a valid wrapper/exclusion marker.
    #[arg(long)]
    strict: bool,

    /// Render JSON rather than the compact text inventory.
    #[arg(long)]
    json: bool,
}

#[derive(Args, Debug)]
struct TasksDirArg {
    /// Directory holding the task set (defaults to the bundled `tasks/`).
    #[arg(long, value_name = "DIR")]
    tasks_dir: Option<PathBuf>,
}

#[derive(Args, Debug)]
struct TierSelection {
    /// A built-in tier to run (repeatable). See `Tier::builtin_names()` for the
    /// full, current list (includes `local`, `kimi`, `minimax`, `sonnet`,
    /// `frontier` and the model-defaults-bench candidates: `haiku`, `sonnet5`,
    /// `glm53`, `glm47`, `minimax27`, `dschat`, `dsreason`, `kimi25`,
    /// `gpt54mini`).
    #[arg(long = "tier", value_name = "NAME")]
    tiers: Vec<String>,

    /// Ad-hoc tier: provider id (pair with --model).
    #[arg(long)]
    provider: Option<String>,

    /// Ad-hoc tier: model string (pair with --provider).
    #[arg(long)]
    model: Option<String>,

    /// Don't pin the cost-router packs to the tier (measure native routing).
    #[arg(long)]
    native_routing: bool,

    /// Escalation worker provider (pair with --escalation-worker-model): the
    /// stronger worker a goal's final attempt goes to after the cheaper worker
    /// failed it. Falls back to the `PERMAGENT_EVAL_ESCALATION_WORKER_PROVIDER`
    /// environment variable. Omit both for no escalation (today's behavior).
    #[arg(long)]
    escalation_worker_provider: Option<String>,

    /// Escalation worker model (pair with --escalation-worker-provider); falls
    /// back to `PERMAGENT_EVAL_ESCALATION_WORKER_MODEL`.
    #[arg(long)]
    escalation_worker_model: Option<String>,
}

/// AR1: environment fallback for `--escalation-worker-provider`.
const ESCALATION_WORKER_PROVIDER_EVAL_ENV: &str = "PERMAGENT_EVAL_ESCALATION_WORKER_PROVIDER";

/// AR1: environment fallback for `--escalation-worker-model`.
const ESCALATION_WORKER_MODEL_EVAL_ENV: &str = "PERMAGENT_EVAL_ESCALATION_WORKER_MODEL";

/// Pure (AR1): the escalation worker pair from the two flags, each falling
/// back to its environment value. `Ok(None)` when neither is set; an error
/// when only one is (a half pair would silently be off).
fn resolve_escalation_worker(
    provider_flag: Option<&str>,
    model_flag: Option<&str>,
    provider_env: Option<String>,
    model_env: Option<String>,
) -> Result<Option<(String, String)>> {
    let pick = |flag: Option<&str>, env: Option<String>| {
        flag.map(str::to_string)
            .or(env)
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    };
    match (
        pick(provider_flag, provider_env),
        pick(model_flag, model_env),
    ) {
        (Some(p), Some(m)) => Ok(Some((p, m))),
        (None, None) => Ok(None),
        _ => bail!(
            "--escalation-worker-provider and --escalation-worker-model must be given together"
        ),
    }
}

impl TierSelection {
    /// Resolve the requested tiers, applying the pack-pinning choice. Repeated
    /// `--tier NAME` values are de-duplicated (first occurrence wins, preserving
    /// order) with a warning, so a tier is never accidentally run twice.
    fn resolve(&self) -> Result<Vec<Tier>> {
        let mut tiers: Vec<Tier> = Vec::new();
        let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
        for name in &self.tiers {
            if !seen.insert(name.as_str()) {
                eprintln!("warning: tier {name:?} requested more than once; running it once");
                continue;
            }
            let tier = Tier::builtin(name).with_context(|| {
                format!(
                    "unknown tier {name:?}; built-in tiers are: {}",
                    Tier::builtin_names().join(", ")
                )
            })?;
            tiers.push(tier);
        }
        match (&self.provider, &self.model) {
            (Some(p), Some(m)) => tiers.push(Tier::custom("custom", p.clone(), m.clone())),
            (None, None) => {}
            _ => bail!("--provider and --model must be given together"),
        }
        if tiers.is_empty() {
            bail!(
                "no tier selected; pass --tier <name> (one of: {}) and/or --provider/--model",
                Tier::builtin_names().join(", ")
            );
        }
        if self.native_routing {
            tiers = tiers.into_iter().map(|t| t.with_pin_packs(false)).collect();
        }
        if let Some((provider, model)) = resolve_escalation_worker(
            self.escalation_worker_provider.as_deref(),
            self.escalation_worker_model.as_deref(),
            std::env::var(ESCALATION_WORKER_PROVIDER_EVAL_ENV).ok(),
            std::env::var(ESCALATION_WORKER_MODEL_EVAL_ENV).ok(),
        )? {
            tiers = tiers
                .into_iter()
                .map(|t| t.with_escalation_worker(provider.clone(), model.clone()))
                .collect();
        }
        Ok(tiers)
    }
}

#[derive(Args, Debug)]
struct RunArgs {
    #[command(flatten)]
    tiers: TierSelection,

    #[command(flatten)]
    tasks_dir: TasksDirArg,

    /// Only run these task ids (repeatable). Omit to run all.
    #[arg(long = "task", value_name = "ID")]
    tasks: Vec<String>,

    /// The `permagent` binary to invoke (name on PATH or an absolute path).
    #[arg(long, default_value = "permagent")]
    permagent_bin: String,

    /// Where per-run scratch directories are created.
    #[arg(long, value_name = "DIR")]
    runs_dir: Option<PathBuf>,

    /// Report format.
    #[arg(
        long,
        value_parser = clap::builder::PossibleValuesParser::new(["text", "md", "json"]),
        default_value = "text"
    )]
    format: String,

    /// Also write the report to this file. Also writes a sibling
    /// `<FILE>.qual.json` qualification record (task ids, fixture revision,
    /// binary provenance, provider/model/pins, and per-task evidence) that
    /// `permagent-eval qualify --record` folds into the nine tracked areas.
    #[arg(long, value_name = "FILE")]
    out: Option<PathBuf>,

    /// Keep scratch directories after each run (for debugging).
    #[arg(long)]
    keep: bool,

    /// Proceed even if a tier's API-key environment variable is absent.
    #[arg(long)]
    allow_missing_keys: bool,

    /// Exit non-zero unless at least one tier reaches this pass-rate percentage
    /// (0-100). Omit to always exit 0 regardless of outcome (the default, so
    /// existing behavior is unchanged). E.g. `--fail-under 80` fails CI when even
    /// the best tier solves under 80% of tasks.
    #[arg(long, value_name = "PERCENT")]
    fail_under: Option<f64>,

    /// Let the child `permagent` process read the OS keychain for provider
    /// secrets, instead of forcing it to read them from file/env only. Required
    /// when secrets are not present as environment variables — e.g. on a
    /// machine where they live only in the macOS keychain (service
    /// `permagent`, account `secrets`) and are read by the signed bundled CLI.
    /// Without this flag, `PERMAGENT_DISABLE_KEYRING=1` is set on every child
    /// AND any copy of it exported in your own shell is left alone (today's
    /// behavior, unchanged).
    #[arg(long)]
    use_keyring: bool,

    /// Shared pre-dispatch run ceiling in dollars. The harness reserves each
    /// priced provider call before dispatch, including retry headroom; the
    /// evaluator also reconciles measured ledger spend and stops the remaining
    /// tasks as not-run. Omit for no run ceiling (default: unlimited).
    #[arg(long, value_name = "USD")]
    budget_usd: Option<f64>,

    /// Lane R1 (harness improvement loop): run against a provider-traffic
    /// cassette instead of a live model. Sets `PERMAGENT_PROVIDER_CASSETTE`
    /// on the child `permagent` process (same mechanism as an A/B arm env
    /// var, `RunConfig::arm_env`, applied last so it always wins) to
    /// `<cassette-mode>:<DIR>`. In `replay` mode (the default) the harness
    /// binary never constructs a real provider or spends anything for calls
    /// this cassette covers -- see `crates/goose/src/providers/cassette.rs`.
    /// Record one first with `--cassette-mode record`.
    #[arg(long, value_name = "DIR")]
    cassette: Option<PathBuf>,

    /// Whether `--cassette` records real provider traffic or replays a
    /// previously recorded one. Ignored without `--cassette`.
    #[arg(
        long,
        value_parser = clap::builder::PossibleValuesParser::new(["record", "replay"]),
        default_value = "replay"
    )]
    cassette_mode: String,

    /// Lane K6 / K6-b: override the harness wall-clock ceiling (seconds) for
    /// EVERY task in this invocation, beating both a task's own
    /// `harness_timeout_secs:` in `task.yaml` AND the tier's own floor (see
    /// `Tier::harness_timeout_secs`) — the tier floor already raises the
    /// ceiling automatically for a slow provider (zai's glm47/glm53 default
    /// to a 900s floor), so this flag is for pinning an EXACT ceiling on
    /// one invocation, not the routine way to give a slow tier more room.
    /// The resolved value is retained on every task's
    /// `harness_timeout_secs` in the report/`.qual.json` record, so latency
    /// evidence stays honest about which ceiling this run actually used.
    #[arg(long, value_name = "N")]
    harness_timeout_secs: Option<u64>,

    /// Withhold an `Unverified` candidate that scores below the landing bar
    /// instead of landing it best-effort (the harness then spends its one
    /// escalated retry on it under the headless policy). Pair with
    /// `PERMAGENT_ACCEPTANCE_UNVERIFIED_LAND_SCORE` in the arm environment to
    /// raise the bar itself. Off by default: the 2026-10-22 benchmark landing
    /// behaviour is unchanged unless asked for.
    #[arg(long, default_value_t = false)]
    withhold_unverified: bool,

    /// Stop launching tasks for a tier after N CONSECUTIVE tasks whose
    /// provider refused every call for billing or authentication (default
    /// `provider_unavailable::CONSECUTIVE_STOP_THRESHOLD`). The remaining
    /// tasks are recorded `not_run` with that reason instead of being
    /// launched into a provider that cannot answer.
    #[arg(long, value_name = "N")]
    provider_refusal_stop_after: Option<usize>,

    /// Lane D1 (b28 2026-10-04, b33 2026-10-06: the disk hit 0 GiB mid-run):
    /// the free space, in GiB, the runs-dir volume must have before each task
    /// starts. Below it the runner waits (`--disk-wait-secs`), then records
    /// the task `infra_error` and moves on — it never aborts the run. 0
    /// disables the guard.
    #[arg(long, value_name = "N", default_value_t = 12.0)]
    min_free_local_gib: f64,

    /// Lane D1: how long to wait, polling every 60 s, for
    /// `--min-free-local-gib` to be met before a task is recorded
    /// `infra_error`.
    #[arg(long, value_name = "SECS", default_value_t = 1800)]
    disk_wait_secs: u64,

    /// Lane N (DAG X ruling 16): dispatch N independent attempts of each goal
    /// (1 = today's single attempt, 2 = best-of-2) and let the selector break
    /// ties between their candidates. Sets `PERMAGENT_BEST_OF` on the child
    /// `permagent` process through `RunConfig::arm_env`, like `--cassette`.
    /// A best-of run is labelled pass@N by `swe-summary` and costs every
    /// attempt's spend in $/solved. Omit for the default of 1.
    #[arg(
        long,
        value_name = "N",
        value_parser = clap::value_parser!(u32).range(1..=2)
    )]
    best_of: Option<u32>,

    /// Astra review 2026-10-07 / measurement protocol §8: shuffle the
    /// selected tasks in a deterministic order keyed by this seed (recorded
    /// in the JSON report). Omit to keep discovery order.
    #[arg(long, value_name = "SEED")]
    shuffle_seed: Option<u64>,
}

/// `ab` — the paired comparison.
///
/// Exactly ONE tier is allowed: a delta measured across two models measures the
/// models, not the harness (see `docs/design/HARNESS_BENCH_RESEARCH.md` §1.5 on
/// holding a weak model constant).
#[derive(Args, Debug)]
struct AbArgs {
    #[command(flatten)]
    tiers: TierSelection,

    #[command(flatten)]
    tasks_dir: TasksDirArg,

    /// Only run these task ids (repeatable). Omit to run all.
    #[arg(long = "task", value_name = "ID")]
    tasks: Vec<String>,

    /// The `permagent` binary to invoke (name on PATH or an absolute path).
    #[arg(long, default_value = "permagent")]
    permagent_bin: String,

    /// Where per-run scratch directories are created.
    #[arg(long, value_name = "DIR")]
    runs_dir: Option<PathBuf>,

    /// Keep scratch directories after each run (for debugging).
    #[arg(long)]
    keep: bool,

    /// Proceed even if a tier's API-key environment variable is absent.
    #[arg(long)]
    allow_missing_keys: bool,

    /// Let the child `permagent` process read the OS keychain for provider
    /// secrets, instead of forcing it to read them from file/env only. See
    /// `run --help` for the full explanation.
    #[arg(long)]
    use_keyring: bool,

    /// Shared pre-dispatch run ceiling in dollars across both arms. Each
    /// priced provider call is reserved before dispatch, including retry
    /// headroom; measured ledger spend is reconciled and later tasks stop as
    /// not-run. Omit for no run ceiling (default: unlimited).
    #[arg(long, value_name = "USD")]
    budget_usd: Option<f64>,

    /// A registry knob to compare off-vs-on (`permagent-eval knobs` lists them).
    /// Mutually exclusive with --a-env/--b-env.
    #[arg(long, value_name = "NAME", conflicts_with_all = ["a_env", "b_env"])]
    knob: Option<String>,

    /// Ad-hoc control-arm environment, `KEY=VALUE` (repeatable).
    #[arg(long = "a-env", value_name = "KEY=VALUE")]
    a_env: Vec<String>,

    /// Ad-hoc treatment-arm environment, `KEY=VALUE` (repeatable).
    #[arg(long = "b-env", value_name = "KEY=VALUE")]
    b_env: Vec<String>,

    /// Label for the control arm (A).
    #[arg(long, value_name = "LABEL", default_value = "baseline")]
    baseline: String,

    /// Label for the treatment arm (B).
    #[arg(long = "candidate", value_name = "LABEL", default_value = "candidate")]
    candidate: String,

    /// How many times to run the whole suite per arm. The honesty guard needs
    /// 30 runs in the smaller arm, so on the bundled fixture suite that is
    /// `--repeats 2`; anything less reports INCONCLUSIVE by construction.
    #[arg(long, default_value_t = 1, value_name = "N")]
    repeats: usize,

    /// Where to write the machine-readable result (JSON). Defaults to a
    /// timestamped file under the runs directory; the path is always
    /// printed. Also writes a sibling `<FILE>.qual.json` qualification
    /// record per arm (task ids, fixture revision, binary provenance,
    /// provider/model/pins, and per-task evidence) that `permagent-eval
    /// qualify --record` folds into the nine tracked areas.
    #[arg(long, value_name = "FILE")]
    out: Option<PathBuf>,

    /// Print the two arms and the planned invocation count, then exit WITHOUT
    /// running anything or spending anything.
    #[arg(long)]
    dry_run: bool,

    /// Exit non-zero when the run does not earn a directional verdict (i.e. the
    /// sample is under the honesty threshold). For CI, where an inconclusive
    /// A/B is a failed measurement rather than a result.
    #[arg(long)]
    require_conclusive: bool,

    /// Lane K6 / K6-b: override the harness wall-clock ceiling (seconds) for
    /// EVERY task in both arms of this comparison. See `run --help`'s
    /// `--harness-timeout-secs` for the full resolution and why it exists.
    #[arg(long, value_name = "N")]
    harness_timeout_secs: Option<u64>,
}

/// `tier0` — the $0 loop metrics.
#[derive(Args, Debug)]
struct Tier0Args {
    /// The `permagent` binary to drive (name on PATH or an absolute path).
    #[arg(long, default_value = "permagent")]
    permagent_bin: String,

    /// Only run these scenario ids (repeatable). Omit to run all.
    #[arg(long = "scenario", value_name = "ID")]
    scenarios: Vec<String>,

    /// Where per-scenario scratch directories are created (kept, so a failed
    /// scenario's harness log survives for inspection).
    #[arg(long, value_name = "DIR")]
    work_dir: Option<PathBuf>,

    /// Also write the machine-readable result here.
    #[arg(long, value_name = "FILE")]
    out: Option<PathBuf>,

    /// List the scenarios and what each measures, then exit without running.
    #[arg(long)]
    list: bool,

    /// Exit non-zero if any scenario fails (the CI posture).
    #[arg(long)]
    fail_on_regression: bool,
}

#[derive(Args, Debug)]
struct ReportArgs {
    /// A result file written by `ab`.
    #[arg(value_name = "FILE")]
    file: PathBuf,

    /// Output format: `md` re-renders the table, `json` re-emits the parsed
    /// file (a round-trip check that the file is well-formed).
    #[arg(
        long,
        value_parser = clap::builder::PossibleValuesParser::new(["md", "json"]),
        default_value = "md"
    )]
    format: String,
}

#[derive(Args, Debug)]
struct PlanArgs {
    #[command(flatten)]
    tiers: TierSelection,

    #[command(flatten)]
    tasks_dir: TasksDirArg,

    /// Only plan these task ids (repeatable). Omit for all.
    #[arg(long = "task", value_name = "ID")]
    tasks: Vec<String>,

    /// The `permagent` binary name to show in the planned command.
    #[arg(long, default_value = "permagent")]
    permagent_bin: String,

    /// Plan as if `--use-keyring` were passed to `run` — shows
    /// `PERMAGENT_DISABLE_KEYRING` as removed (`env -u`) rather than set, so
    /// the planned invocation matches what `run --use-keyring` will actually
    /// do. See `run --help` for what the flag is for.
    #[arg(long)]
    use_keyring: bool,
}

/// Where and how `swe-judge` runs containers (shared by `swe-materialize`,
/// which bakes these flags into every task's oracle argv).
#[derive(Args, Debug, Clone)]
struct SweHostArgs {
    /// SSH target of the Docker host (`m1`, `user@host`).
    #[arg(long = "ssh", default_value = "m1")]
    ssh_target: String,

    /// DOCKER_HOST on the remote side (expanded by the remote shell).
    #[arg(long, default_value = permagent_eval::swebench::DEFAULT_DOCKER_HOST)]
    docker_host: String,

    /// Prepended to PATH on the remote side.
    #[arg(long, default_value = permagent_eval::swebench::DEFAULT_REMOTE_PATH_PREFIX)]
    remote_path_prefix: String,

    /// Refuse to pull an image when the remote disk would drop below this.
    #[arg(long, default_value_t = 15.0)]
    min_free_gib: f64,

    /// Wall-clock cap on one container run.
    #[arg(long, default_value_t = 1800)]
    run_timeout_secs: u64,

    /// `docker run --memory` for the test container (`none` for no limit).
    #[arg(long, default_value = "2g")]
    container_memory: String,

    /// Keep pulled images instead of removing them after each run.
    #[arg(long)]
    keep_image: bool,

    /// Skip the `colima ssh -- sudo fstrim` that returns freed blocks to the host.
    #[arg(long)]
    no_trim_colima: bool,

    /// Write each verdict (and the judged patch) here.
    #[arg(long, value_name = "DIR")]
    verdict_dir: Option<PathBuf>,

    /// Do not judge the harness's best unlanded goal-branch candidate when
    /// the landed diff is unresolved (default: judge it, and report both).
    #[arg(long)]
    no_candidate_judge: bool,

    /// The runner's oracle ceiling for this judge (swe-materialize bakes it
    /// in). The candidate judge only starts when its worst case still fits.
    #[arg(long, value_name = "SECS")]
    time_budget_secs: Option<u64>,
}

impl SweHostArgs {
    fn to_config(&self) -> permagent_eval::swebench::JudgeConfig {
        permagent_eval::swebench::JudgeConfig {
            ssh_target: self.ssh_target.clone(),
            docker_host: self.docker_host.clone(),
            remote_path_prefix: self.remote_path_prefix.clone(),
            min_free_gib: self.min_free_gib,
            run_timeout_secs: self.run_timeout_secs,
            keep_image: self.keep_image,
            trim_colima: !self.no_trim_colima,
            container_memory: match self.container_memory.as_str() {
                "none" | "" => None,
                m => Some(m.to_string()),
            },
            verdict_dir: self.verdict_dir.clone(),
            ledger: permagent_eval::swebench::LedgerTiming::default(),
            candidate_judge: !self.no_candidate_judge,
            time_budget_secs: self.time_budget_secs,
        }
    }
}

#[derive(Args, Debug)]
struct SweMaterializeArgs {
    /// The pinned slice YAML (e.g. crates/permagent-eval/benchmarks/swe-arm-30.yaml).
    #[arg(long, value_name = "FILE")]
    slice: PathBuf,

    /// Output tasks directory (pass it to `run --tasks-dir`).
    #[arg(long, value_name = "DIR")]
    out: PathBuf,

    /// Bare repository mirrors (default: <cache dir>/permagent-eval/swe-repos).
    #[arg(long, value_name = "DIR")]
    repo_cache: Option<PathBuf>,

    /// Also materialize the slice's spare instances.
    #[arg(long)]
    spares: bool,

    /// Only these instance ids (repeatable; any role).
    #[arg(long = "instance", value_name = "ID")]
    instances: Vec<String>,

    /// The binary the oracle calls (default: this executable).
    #[arg(long, value_name = "FILE")]
    judge_bin: Option<PathBuf>,

    /// Harness wall-clock ceiling written into each task.yaml.
    #[arg(long, default_value_t = 1800)]
    harness_timeout_secs: u64,

    /// Oracle (judge) ceiling; default: just past the judge's own worst case
    /// (pull cap + --run-timeout-secs + its two host-ledger steps). A smaller
    /// value is refused: the runner would kill the judge before its cleanup.
    #[arg(long)]
    oracle_timeout_secs: Option<u64>,

    /// Optional `max_turns` for each task.
    #[arg(long)]
    max_turns: Option<u32>,

    /// Rebuild tasks that are already complete (default: skip them, only
    /// refreshing their task.yaml).
    #[arg(long)]
    force: bool,

    /// Repositories materialized at once (tasks sharing a mirror always go
    /// one after another).
    #[arg(long, default_value_t = permagent_eval::swebench::DEFAULT_MATERIALIZE_JOBS)]
    jobs: usize,

    #[command(flatten)]
    host: SweHostArgs,
}

#[derive(Args, Debug)]
struct SweLiveMaterializeArgs {
    /// Local `.jsonl` / `.json` export of the SWE-bench-Live rows (overrides
    /// the slice's `dataset_file`; parquet is not read).
    #[arg(long, value_name = "FILE")]
    dataset: Option<PathBuf>,

    #[command(flatten)]
    base: SweMaterializeArgs,
}

#[derive(Args, Debug)]
struct SweJudgeArgs {
    /// The pinned slice YAML.
    #[arg(long, value_name = "FILE")]
    slice: PathBuf,

    /// The instance to judge.
    #[arg(long, value_name = "ID")]
    instance: String,

    /// The finished workspace (its diff against the seed commit is judged).
    #[arg(long, value_name = "DIR", default_value = ".")]
    workspace: PathBuf,

    /// Judge this patch file instead of a workspace diff (gold validation).
    #[arg(long, value_name = "FILE", conflicts_with = "empty")]
    patch_file: Option<PathBuf>,

    /// Judge an empty patch (validation: it must NOT resolve).
    #[arg(long)]
    empty: bool,

    #[command(flatten)]
    host: SweHostArgs,
}

#[derive(Args, Debug)]
struct SweSummaryArgs {
    /// A report written by `run --format json --out <FILE>`.
    #[arg(long, value_name = "FILE")]
    report: PathBuf,

    /// The slice, for each task's repo and difficulty.
    #[arg(long, value_name = "FILE")]
    slice: Option<PathBuf>,

    /// The judges' verdict directory, to separate judge errors from failures.
    #[arg(long, value_name = "DIR")]
    verdict_dir: Option<PathBuf>,

    /// Also write the markdown here.
    #[arg(long, value_name = "FILE")]
    out: Option<PathBuf>,
}

/// The judge config, output dir and options shared by `swe-materialize` and
/// `swe-live-materialize`; creates `args.out`.
fn swe_materialize_options(
    args: &SweMaterializeArgs,
) -> Result<(permagent_eval::swebench::MaterializeOptions, PathBuf)> {
    use permagent_eval::swebench::{MaterializeOptions, TaskLimits};
    let mut judge = args.host.to_config();
    // The runner can only SIGTERM/SIGKILL swe-judge, so its ceiling must
    // outlast every cap the judge gives itself, cleanup included.
    let oracle_timeout_secs = match args.oracle_timeout_secs {
        Some(secs) => {
            judge.check_oracle_timeout(secs)?;
            secs
        }
        None => judge.default_oracle_timeout_secs(),
    };
    // The judge learns its own ceiling, so it starts the candidate judge only
    // when that still fits (it can never be killed mid-candidate).
    judge.time_budget_secs = Some(oracle_timeout_secs);
    fs::create_dir_all(&args.out).with_context(|| format!("creating {}", args.out.display()))?;
    let out_dir = fs::canonicalize(&args.out)?;
    // Each judge runs inside its run's scratch workspace (deleted after the
    // task), so a relative --verdict-dir is anchored here, not there.
    judge.anchor_verdict_dir(&std::env::current_dir().context("resolving the current directory")?);
    if judge.verdict_dir.is_none() {
        judge.verdict_dir = Some(out_dir.join("verdicts"));
    }
    let repo_cache = match &args.repo_cache {
        Some(p) => p.clone(),
        None => dirs::cache_dir()
            .context("no cache directory; pass --repo-cache")?
            .join("permagent-eval")
            .join("swe-repos"),
    };
    let judge_bin = match &args.judge_bin {
        Some(p) => fs::canonicalize(p).with_context(|| format!("resolving {}", p.display()))?,
        None => std::env::current_exe().context("resolving this executable")?,
    };
    let opts = MaterializeOptions {
        out_dir: out_dir.clone(),
        repo_cache,
        judge_bin,
        judge,
        limits: TaskLimits {
            harness_timeout_secs: args.harness_timeout_secs,
            oracle_timeout_secs,
            max_turns: args.max_turns,
        },
        force: args.force,
        jobs: args.jobs,
    };
    Ok((opts, out_dir))
}

fn cmd_swe_materialize(args: SweMaterializeArgs) -> Result<()> {
    use permagent_eval::swebench::{materialize, LoadedSlice};
    let slice = LoadedSlice::load(&args.slice)?;
    // Timeouts are checked before the instance list, so a bad ceiling is
    // reported whatever the slice holds.
    let (opts, out_dir) = swe_materialize_options(&args)?;
    let entries = slice.manifest.select(args.spares, &args.instances)?;
    let written = materialize(&slice, &entries, &opts)?;
    println!(
        "materialized {} task(s) from {} (dataset {}@{}) into {}",
        written.len(),
        slice.manifest.id,
        slice.manifest.dataset.repo,
        slice.manifest.dataset.revision,
        out_dir.display()
    );
    println!(
        "next: permagent-eval run --tasks-dir {} --tier <tier> --format json --out <report.json>",
        out_dir.display()
    );
    Ok(())
}

/// `swe-live-materialize`: the Live adapter in front of the same materializer
/// (X9a). The derived slice lands in `<out>/.swe-live/`; each task.yaml gets
/// the protocol facts appended.
fn cmd_swe_live_materialize(args: SweLiveMaterializeArgs) -> Result<()> {
    use permagent_eval::{swe_live, swebench::materialize};
    let (opts, out_dir) = swe_materialize_options(&args.base)?;
    let prepared = swe_live::prepare(
        &args.base.slice,
        args.dataset.as_deref(),
        &out_dir,
        &args.base.instances,
    )?;
    let slice = &prepared.slice;
    let entries = slice.manifest.select(true, &[])?;
    let written = materialize(slice, &entries, &opts)?;
    swe_live::annotate_tasks(&out_dir, &written, &prepared.facts)?;
    println!(
        "materialized {} SWE-bench-Live task(s) from {} (dataset {}@{}) into {}",
        written.len(),
        slice.manifest.id,
        slice.manifest.dataset.repo,
        slice.manifest.dataset.revision,
        out_dir.display()
    );
    println!(
        "next: permagent-eval run --tasks-dir {} --tier <tier> --format json --out <report.json>",
        out_dir.display()
    );
    Ok(())
}

fn cmd_swe_judge(args: SweJudgeArgs) -> Result<()> {
    let cfg = args.host.to_config();
    let exec = permagent_eval::swebench::SshExec {
        target: cfg.ssh_target.clone(),
    };
    let (verdict, patch, candidate_patch) = swe_judge_verdict(&args, &cfg, &exec);
    println!(
        "swe-judge: {} {:?}{} (F2P {}/{}, P2P {}/{}, patch {} bytes, test {}s)",
        verdict.instance_id,
        verdict.outcome,
        verdict
            .reason
            .as_ref()
            .map(|r| format!(": {r}"))
            .unwrap_or_default(),
        verdict.f2p_passed,
        verdict.f2p_total,
        verdict.p2p_passed,
        verdict.p2p_total,
        verdict.patch_bytes,
        verdict
            .test_secs
            .map_or("-".to_string(), |s| format!("{s:.0}")),
    );
    // No `?` from here on: an error return exits 1, which the runner would
    // read as a graded "not resolved".
    match serde_json::to_string(&verdict) {
        Ok(json) => println!("{json}"),
        Err(e) => eprintln!("swe-judge: could not serialize the verdict: {e}"),
    }
    if let Some(dir) = &cfg.verdict_dir {
        if let Err(e) =
            record_swe_verdict(dir, &verdict, patch.as_deref(), candidate_patch.as_deref())
        {
            eprintln!("swe-judge: could not write verdict: {e:#}");
        }
    }
    std::process::exit(verdict.outcome.exit_code());
}

/// Judge `args` on `exec`: the verdict, the landed patch it judged (None
/// when the judge failed before it had one), and the unlanded candidate
/// patch it also judged, if any.
fn swe_judge_verdict(
    args: &SweJudgeArgs,
    cfg: &permagent_eval::swebench::JudgeConfig,
    exec: &dyn permagent_eval::swebench::RemoteExec,
) -> (
    permagent_eval::swebench::JudgeVerdict,
    Option<Vec<u8>>,
    Option<Vec<u8>>,
) {
    use permagent_eval::swebench::{
        judge_instance, judge_workspace, JudgeRunOptions, JudgeVerdict, LoadedSlice,
    };
    // Every failure before a verdict exists is the judge's, not the agent's:
    // it still gets an InfraError verdict (exit 2, written like any other and
    // keyed to the run when judging a workspace), so neither the runner nor
    // swe-summary mistakes it for a graded "not resolved" (exit 1).
    let infra = |e: anyhow::Error| {
        let why = format!("judge error: {e:#}");
        if args.empty || args.patch_file.is_some() {
            JudgeVerdict::infra_error(&args.instance, why)
        } else {
            JudgeVerdict::infra_error_for_workspace(&args.instance, why, &args.workspace)
        }
    };
    let loaded = LoadedSlice::load(&args.slice).and_then(|slice| {
        Ok((
            slice.entry(&args.instance)?.clone(),
            slice.instance(&args.instance)?.clone(),
        ))
    });
    let (entry, inst) = match loaded {
        Ok(x) => x,
        Err(e) => return (infra(e), None, None),
    };
    if args.empty || args.patch_file.is_some() {
        let patch = match &args.patch_file {
            Some(file) => {
                match fs::read(file).with_context(|| format!("reading {}", file.display())) {
                    Ok(p) => p,
                    Err(e) => return (infra(e), None, None),
                }
            }
            None => Vec::new(),
        };
        let verdict = judge_instance(
            &inst,
            &entry,
            &patch,
            cfg,
            JudgeRunOptions {
                run_empty_patch: args.empty,
            },
            exec,
            entry.image_compressed_bytes,
        );
        return (verdict, Some(patch), None);
    }
    let ws = match fs::canonicalize(&args.workspace)
        .with_context(|| format!("resolving {}", args.workspace.display()))
    {
        Ok(ws) => ws,
        Err(e) => return (infra(e), None, None),
    };
    let judged = judge_workspace(
        &inst,
        &entry,
        &ws,
        cfg,
        exec,
        Some(std::time::Duration::from_secs(
            cfg.effective_time_budget_secs(),
        )),
    );
    (judged.verdict, judged.landed_patch, judged.candidate_patch)
}

/// Write `verdict` into the verdict dir, with the judged patch (and the
/// unlanded candidate's, as `<verdict>.candidate.patch`) beside it.
fn record_swe_verdict(
    dir: &Path,
    verdict: &permagent_eval::swebench::JudgeVerdict,
    patch: Option<&[u8]>,
    candidate_patch: Option<&[u8]>,
) -> Result<PathBuf> {
    let path = permagent_eval::swebench::write_verdict(dir, verdict)?;
    if let Some(patch) = patch {
        let _ = fs::write(path.with_extension("patch"), patch);
    }
    if let Some(patch) = candidate_patch {
        let _ = fs::write(path.with_extension("candidate.patch"), patch);
    }
    Ok(path)
}

#[derive(Args, Debug)]
struct SweRejudgeArgs {
    /// The `--runs-dir` of a `run --keep` (holds `<tier>-<task>-<stamp>/`).
    #[arg(long, value_name = "DIR")]
    runs_dir: PathBuf,

    /// The materialized tasks directory those runs used (each task.yaml's
    /// `swe-judge` argv says how to judge it).
    #[arg(long, value_name = "DIR")]
    tasks_dir: PathBuf,

    /// Only these task ids (repeatable). Omit for every SWE-bench task.
    #[arg(long = "task", value_name = "ID")]
    tasks: Vec<String>,

    /// Only these tiers (repeatable). Omit for every tier found.
    #[arg(long = "tier", value_name = "NAME")]
    tiers: Vec<String>,

    /// The runs' original `run --format json` report: supplies each tier's
    /// provider/model and each row's wall-clock fields.
    #[arg(long, value_name = "FILE")]
    report: Option<PathBuf>,

    /// Where the new verdicts go (default: `<out>.verdicts/`), kept apart
    /// from the originals so a stale verdict never labels a re-judged row.
    #[arg(long, value_name = "DIR")]
    verdict_dir: Option<PathBuf>,

    /// Judge only the landed diff.
    #[arg(long)]
    no_candidate_judge: bool,

    /// The rewritten report (`run --format json` shape; feed it to
    /// `swe-summary --report`).
    #[arg(long, value_name = "FILE")]
    out: PathBuf,
}

/// `swe-rejudge`: for each kept run directory, re-run `swe-judge`'s landed
/// and candidate judging in-process, with the judge flags from that task's
/// own task.yaml, and rebuild the report rows from the kept files.
fn cmd_swe_rejudge(args: SweRejudgeArgs) -> Result<()> {
    use permagent_eval::rejudge::{discover_run_dirs, rejudge_runs, RunDirRef};
    use permagent_eval::swebench::{JudgeVerdict, SWE_CATEGORY};
    let tasks: Vec<Task> = select_tasks_in_dir(
        load_task_set(&args.tasks_dir)?,
        &args.tasks,
        &args.tasks_dir,
    )?
    .into_iter()
    .filter(|t| t.spec.category == SWE_CATEGORY)
    .collect();
    if tasks.is_empty() {
        bail!("no swe-bench tasks in {}", args.tasks_dir.display());
    }
    let ids: Vec<String> = tasks.iter().map(|t| t.spec.id.clone()).collect();
    let runs = discover_run_dirs(&args.runs_dir, &ids, &args.tiers)?;
    if runs.is_empty() {
        bail!(
            "no kept run directory (<tier>-<task>-<stamp>/workspace) for these tasks under {}; \
             runs must have been made with `run --keep`",
            args.runs_dir.display()
        );
    }
    let prior: Option<serde_json::Value> = match &args.report {
        Some(p) => Some(
            serde_json::from_str(
                &fs::read_to_string(p).with_context(|| format!("reading {}", p.display()))?,
            )
            .with_context(|| format!("{} is not JSON", p.display()))?,
        ),
        None => None,
    };
    let verdict_dir = args.verdict_dir.clone().unwrap_or_else(|| {
        let mut name = args.out.as_os_str().to_owned();
        name.push(".verdicts");
        PathBuf::from(name)
    });
    let mut judged_labels: Vec<(RunDirRef, Option<bool>)> = Vec::new();
    let mut judge = |task: &Task, run: &RunDirRef| -> JudgeVerdict {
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
        judge_args.host.verdict_dir = Some(verdict_dir.clone());
        if args.no_candidate_judge {
            judge_args.host.no_candidate_judge = true;
        }
        let cfg = judge_args.host.to_config();
        let exec = permagent_eval::swebench::SshExec {
            target: cfg.ssh_target.clone(),
        };
        // Offline: no runner ceiling, so the candidate is never skipped for time.
        let (verdict, landed, candidate) = match fs::canonicalize(&judge_args.workspace) {
            Ok(ws) => {
                let loaded = permagent_eval::swebench::LoadedSlice::load(&judge_args.slice)
                    .and_then(|s| {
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
            &verdict_dir,
            &verdict,
            landed.as_deref(),
            candidate.as_deref(),
        ) {
            eprintln!("swe-rejudge: could not write verdict: {e:#}");
        }
        judged_labels.push((run.clone(), permagent_eval::rejudge::shadow_label(&verdict)));
        verdict
    };
    let reports = rejudge_runs(&tasks, &runs, prior.as_ref(), &LedgerCostReader, &mut judge);
    // X7b: join each run's shadow router log with its hidden-test label.
    let shadow_out = PathBuf::from(format!("{}.shadow.jsonl", args.out.display()));
    match permagent_eval::rejudge::write_shadow_report(&judged_labels, &shadow_out) {
        Ok((goals, labelled)) => {
            println!("shadow router log: {goals} goals, {labelled} labelled")
        }
        Err(e) => eprintln!("swe-rejudge: could not write the shadow router log: {e:#}"),
    }
    // G1: and each run's per-step journal, for training a per-step router.
    let steps_out = PathBuf::from(format!("{}.steps.jsonl", args.out.display()));
    match permagent_eval::rejudge::write_step_report(&judged_labels, &steps_out) {
        Ok(report) => {
            println!(
                "step journal: {} steps, {} labelled, parse_errors={} unjoined_steps={} \
                 (never_completed={}) calls_without_step={}",
                report.steps,
                report.labelled,
                report.parse_errors,
                report.unjoined_steps,
                report.never_completed_steps,
                report.calls_without_step,
            )
        }
        Err(e) => eprintln!("swe-rejudge: could not write the step journal: {e:#}"),
    }
    let mut value = render_json(&reports);
    if let Some(obj) = value.as_object_mut() {
        obj.insert(
            "rejudged_from".to_string(),
            serde_json::json!(args.runs_dir.to_string_lossy()),
        );
    }
    let text = serde_json::to_string_pretty(&value)?;
    fs::write(&args.out, text).with_context(|| format!("writing {}", args.out.display()))?;
    print!("{}", render_text(&reports));
    println!(
        "wrote {} (verdicts in {}); summarize with: permagent-eval swe-summary --report {} \
         --verdict-dir {}",
        args.out.display(),
        verdict_dir.display(),
        args.out.display(),
        verdict_dir.display()
    );
    Ok(())
}

#[derive(Args, Debug)]
struct SweCriticReplayArgs {
    /// The `--runs-dir` of the kept run (kept for parity with `swe-replay`;
    /// the tips come from the stored patches under the verdict directory).
    #[arg(long, value_name = "DIR")]
    runs_dir: PathBuf,

    /// The runs' (re-judged) `run --format json` report; its
    /// `<report>.verdicts/` holds the stored patches and hidden-test labels.
    #[arg(long, value_name = "FILE")]
    report: PathBuf,

    /// The materialized tasks directory (each task's prompt is its issue).
    #[arg(long, value_name = "DIR")]
    tasks_dir: PathBuf,

    /// The verdicts directory (default: `<report>.verdicts/`).
    #[arg(long, value_name = "DIR")]
    verdict_dir: Option<PathBuf>,

    /// Only these task ids (repeatable).
    #[arg(long = "task", value_name = "ID")]
    tasks: Vec<String>,

    /// The critic's provider (default: `PERMAGENT_ROLE_REVIEW_PROVIDER`).
    #[arg(long)]
    provider: Option<String>,

    /// The critic's model (default: `PERMAGENT_ROLE_REVIEW_MODEL`).
    #[arg(long)]
    model: Option<String>,

    /// The `permagent` binary the model calls go through.
    #[arg(long, default_value = "permagent")]
    permagent_bin: String,

    /// Read provider secrets from the OS keychain (as `run --use-keyring`).
    #[arg(long)]
    use_keyring: bool,

    /// Seconds one model call may take.
    #[arg(long, default_value_t = 180)]
    call_timeout_secs: u64,

    /// The replay report (counts, the bar, every tip's lists).
    #[arg(long, value_name = "FILE")]
    out: PathBuf,
}

/// The Keychain posture of a critic child. `--use-keyring` spends the live
/// keys read-only: `PERMAGENT_KEYRING_SERVICE=permagent` opts the child into
/// the live blob without ever rewriting it (the same opt-in `build_invocation`
/// sets). Without that the child would use the default root's writable service
/// and could rewrite the live Keychain blob.
fn apply_critic_keyring_env(cmd: &mut std::process::Command, use_keyring: bool) {
    if use_keyring {
        cmd.env_remove("PERMAGENT_DISABLE_KEYRING");
        cmd.env(
            permagent_eval::invocation::LIVE_KEYRING_SERVICE_ENV,
            permagent_eval::invocation::LIVE_KEYRING_SERVICE,
        );
    } else {
        cmd.env("PERMAGENT_DISABLE_KEYRING", "1");
    }
}

/// One model call through `permagent run --no-session --max-turns 1`.
fn critic_model_call(
    args: &SweCriticReplayArgs,
    provider: &str,
    model: &str,
    system: &str,
    prompt: &str,
) -> std::result::Result<String, String> {
    let mut cmd = std::process::Command::new(&args.permagent_bin);
    cmd.args([
        "run",
        "--no-session",
        "--max-turns",
        "1",
        "--output-format",
        "text",
        "--provider",
        provider,
        "--model",
        model,
        "--system",
        system,
        "-t",
        prompt,
    ])
    .stdin(std::process::Stdio::null())
    .stdout(std::process::Stdio::piped())
    // A full pipe would stall the child; its diagnostics are not needed.
    .stderr(std::process::Stdio::null());
    apply_critic_keyring_env(&mut cmd, args.use_keyring);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("spawning permagent: {e}"))?;
    let deadline =
        std::time::Instant::now() + std::time::Duration::from_secs(args.call_timeout_secs);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if std::time::Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("no answer in {}s", args.call_timeout_secs));
            }
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(200)),
            Err(e) => return Err(e.to_string()),
        }
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(format!("permagent exited {}", out.status));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// `swe-critic-replay`: the lane C acceptance measurement, before any live run.
fn cmd_swe_critic_replay(args: SweCriticReplayArgs) -> Result<()> {
    use permagent_eval::critic_replay::{aggregate, load_tip_inputs, replay_tips, report_json};
    use permagent_eval::swebench::SWE_CATEGORY;
    eprintln!("swe-critic-replay: runs in {}", args.runs_dir.display());
    let provider = args
        .provider
        .clone()
        .or_else(|| std::env::var("PERMAGENT_ROLE_REVIEW_PROVIDER").ok())
        .filter(|s| !s.trim().is_empty())
        .context("no critic provider: pass --provider or set PERMAGENT_ROLE_REVIEW_PROVIDER")?;
    let model = args
        .model
        .clone()
        .or_else(|| std::env::var("PERMAGENT_ROLE_REVIEW_MODEL").ok())
        .filter(|s| !s.trim().is_empty())
        .context("no critic model: pass --model or set PERMAGENT_ROLE_REVIEW_MODEL")?;
    let tasks: Vec<Task> = select_tasks_in_dir(
        load_task_set(&args.tasks_dir)?,
        &args.tasks,
        &args.tasks_dir,
    )?
    .into_iter()
    .filter(|t| t.spec.category == SWE_CATEGORY)
    .collect();
    if tasks.is_empty() {
        bail!("no swe-bench tasks in {}", args.tasks_dir.display());
    }
    let verdict_dir = args.verdict_dir.clone().unwrap_or_else(|| {
        let mut name = args.report.as_os_str().to_owned();
        name.push(".verdicts");
        PathBuf::from(name)
    });
    let issue_for = |id: &str| {
        tasks
            .iter()
            .find(|t| t.spec.id == id)
            .map(|t| t.spec.prompt.clone())
    };
    let tips = load_tip_inputs(&verdict_dir, &issue_for);
    if tips.is_empty() {
        bail!(
            "no judged tip patches for these tasks under {} (run swe-rejudge first)",
            verdict_dir.display()
        );
    }
    let name = format!("{provider}/{model}");
    eprintln!(
        "swe-critic-replay: {} tips, {} calls with {name}",
        tips.len(),
        tips.len() * 2
    );
    let mut call =
        |system: &str, prompt: &str| critic_model_call(&args, &provider, &model, system, prompt);
    let results = replay_tips(&tips, &name, &mut call);
    let a = aggregate(&results);
    println!(
        "critic flagged {}/{} wrong tips and {}/{} correct tips ({} unlabelled, {} errors); bar \
         (>= {} wrong, <= {} correct): {}",
        a.flagged_wrong,
        a.wrong,
        a.flagged_correct,
        a.correct,
        a.unlabelled,
        a.errors,
        permagent_eval::critic_replay::GATE_MIN_FLAGGED_WRONG,
        permagent_eval::critic_replay::GATE_MAX_FLAGGED_CORRECT,
        if a.meets_bar() { "met" } else { "not met" }
    );
    fs::write(
        &args.out,
        serde_json::to_string_pretty(&report_json(&results, &name))?,
    )
    .with_context(|| format!("writing {}", args.out.display()))?;
    println!("wrote {}", args.out.display());
    Ok(())
}

#[derive(Args, Debug)]
struct SweReplayArgs {
    /// The `--runs-dir` of a `run --keep` (holds `<tier>-<task>-<stamp>/`).
    #[arg(long, value_name = "DIR")]
    runs_dir: PathBuf,

    /// The materialized tasks directory those runs used.
    #[arg(long, value_name = "DIR")]
    tasks_dir: PathBuf,

    /// The runs' (re-judged) `run --format json` report; the replay section is
    /// added to a copy of it.
    #[arg(long, value_name = "FILE")]
    report: PathBuf,

    /// The hidden-test verdicts (default: `<report>.verdicts/`).
    #[arg(long, value_name = "DIR")]
    verdict_dir: Option<PathBuf>,

    /// A policy to replay (repeatable): recorded, filters_only,
    /// filters_plus_review_score, reviewer_veto, confident (the product's
    /// confident landing policy; with `filters_plus_review_score
    /// --unattended-best-effort` beside it, the step 3 dual score).
    #[arg(long = "policy", value_name = "NAME", required = true)]
    policies: Vec<String>,

    /// Only these task ids (repeatable).
    #[arg(long = "task", value_name = "ID")]
    tasks: Vec<String>,

    /// Only these tiers (repeatable).
    #[arg(long = "tier", value_name = "NAME")]
    tiers: Vec<String>,

    /// Whether an `Unverified` candidate is still eligible to land.
    #[arg(long, default_value_t = true, action = clap::ArgAction::Set, value_name = "BOOL")]
    unverified_lands: bool,

    /// Use the harness's unattended best-effort fallback for
    /// `filters_plus_review_score`; off by default.
    #[arg(long, default_value_t = false)]
    unattended_best_effort: bool,

    /// `filters_plus_review_score`: a known reviewer score below this rejects
    /// (0 = the score only ranks).
    #[arg(long, default_value_t = 0.0, value_name = "SCORE")]
    score_threshold: f64,

    /// Judge, with each task's own `swe-judge` flags, the tips that have no
    /// verdict yet (a container run each). Off: such tips stay unjudged.
    #[arg(long)]
    judge_missing: bool,

    /// Compute the facts the logs do not hold on each kept run's workspace:
    /// the related tests' baseline on the seed tree and on every tip (newly
    /// failing tests), and the issue's reproducer on both. Cached beside the
    /// run (`<run>/replay-facts.json`); a later replay runs nothing.
    #[arg(long)]
    offline_facts: bool,

    /// With `--offline-facts`: ignore the cache and recompute.
    #[arg(long, requires = "offline_facts")]
    refresh_facts: bool,

    /// What a history read (`git log --all`, `git reflog`, ...) in the
    /// worker's transcript does to a candidate: `fail` rejects it, `advisory`
    /// only makes it unverified.
    #[arg(
        long,
        default_value = "fail",
        value_parser = clap::builder::PossibleValuesParser::new(["fail", "advisory"]),
        value_name = "MODE"
    )]
    history_reads: String,

    /// What a baseline test that newly fails after the change does to a
    /// candidate (X2c): `penalty` keeps it eligible but scores it 0 and ranks
    /// it below every un-penalised candidate (django-11815's correct tip
    /// always broke an old test); `fatal` rejects it (the X2 rule).
    #[arg(
        long,
        default_value = "penalty",
        value_parser = clap::builder::PossibleValuesParser::new(["penalty", "fatal"]),
        value_name = "MODE"
    )]
    newly_failing: String,

    /// Lane N: replay the best-of selector over the candidates tied at the
    /// top of `filters_plus_review_score` (diff agreement from the workspace's
    /// own diffs; cross-reproducer runs and pairwise verdicts as the candidate
    /// log recorded them). Off: the plain landing rule, as before.
    #[arg(long)]
    selector: bool,

    /// The output report (the input report plus a `replay` section).
    #[arg(long, value_name = "FILE")]
    out: PathBuf,
}

/// Authoritative per-task manifest (Astra review 2026-10-07 lever 1).
#[derive(Args, Debug)]
struct SweManifestArgs {
    #[command(flatten)]
    tasks_dir: TasksDirArg,

    #[arg(long, value_name = "DIR")]
    runs_dir: PathBuf,

    #[arg(long, value_name = "FILE")]
    report: PathBuf,

    /// Later files override earlier ones per task id.
    #[arg(long = "rejudged", value_name = "FILE")]
    rejudged: Vec<PathBuf>,

    /// Expected task ids: a tasks directory or a newline-separated id file.
    #[arg(long, value_name = "PATH")]
    expect: PathBuf,

    #[arg(long, value_name = "FILE")]
    out: PathBuf,

    /// The model-inventory snapshot id the run was dispatched under (G3b).
    #[arg(long, value_name = "ID")]
    inventory_snapshot_id: Option<String>,

    /// The price snapshot id the run was priced under (G3b).
    #[arg(long, value_name = "ID")]
    price_snapshot_id: Option<String>,

    /// JSON file: the expanded candidate per role (provider instance/endpoint,
    /// requested model, billing class, price snapshot), as the harness's
    /// inventory emits it (G3b).
    #[arg(long, value_name = "FILE")]
    role_candidates: Option<PathBuf>,
}

/// `swe-replay`: load every kept run's candidates, apply each policy, print the
/// funnel and the paired comparisons, and write the report.
fn cmd_swe_replay(args: SweReplayArgs) -> Result<()> {
    use permagent_eval::rejudge::{discover_run_dirs, RunDirRef};
    use permagent_eval::replay::{
        load_task_evidence, paired_comparisons, render_deciders, render_text, replay_all,
        replay_json, Policy, PolicyOpts, TipJudge,
    };
    use permagent_eval::replay_facts::{apply_offline_facts, ShellRunner};
    use permagent_eval::swebench::{
        commit_patch, judge_one_tip, load_verdicts, FoundCandidate, GoalTip, LoadedSlice, SshExec,
        SWE_CATEGORY,
    };
    let mut policies: Vec<Policy> = Vec::new();
    for name in &args.policies {
        let Some(policy) = Policy::parse(name) else {
            bail!("unknown policy {name:?}; one of: {}", Policy::names());
        };
        if !policies.contains(&policy) {
            policies.push(policy);
        }
    }
    let tasks: Vec<Task> = select_tasks_in_dir(
        load_task_set(&args.tasks_dir)?,
        &args.tasks,
        &args.tasks_dir,
    )?
    .into_iter()
    .filter(|t| t.spec.category == SWE_CATEGORY)
    .collect();
    if tasks.is_empty() {
        bail!("no swe-bench tasks in {}", args.tasks_dir.display());
    }
    let ids: Vec<String> = tasks.iter().map(|t| t.spec.id.clone()).collect();
    let runs = discover_run_dirs(&args.runs_dir, &ids, &args.tiers)?;
    if runs.is_empty() {
        bail!(
            "no kept run directory (<tier>-<task>-<stamp>/workspace) under {}",
            args.runs_dir.display()
        );
    }
    let report_text = fs::read_to_string(&args.report)
        .with_context(|| format!("reading {}", args.report.display()))?;
    let mut report: serde_json::Value = serde_json::from_str(&report_text)
        .with_context(|| format!("{} is not JSON", args.report.display()))?;
    let verdict_dir = args.verdict_dir.clone().unwrap_or_else(|| {
        let mut name = args.report.as_os_str().to_owned();
        name.push(".verdicts");
        PathBuf::from(name)
    });
    let verdicts = load_verdicts(&verdict_dir);
    if verdicts.is_empty() {
        eprintln!(
            "swe-replay: no verdicts in {}; hidden-test labels will be unknown",
            verdict_dir.display()
        );
    }
    // Judge a tip with the run's own task.yaml judge flags (one container run).
    let judge_tasks = &tasks;
    let mut judge_one = |run: &RunDirRef, seed: &str, sha: &str| -> Option<bool> {
        let task = judge_tasks.iter().find(|t| t.spec.id == run.task_id)?;
        let mut argv = vec!["permagent-eval".to_string()];
        argv.extend(task.spec.test.iter().skip(1).cloned());
        let Ok(Cli {
            command: Command::SweJudge(judge_args),
        }) = Cli::try_parse_from(&argv)
        else {
            return None;
        };
        let cfg = judge_args.host.to_config();
        let exec = SshExec {
            target: cfg.ssh_target.clone(),
        };
        let slice = LoadedSlice::load(&judge_args.slice).ok()?;
        let entry = slice.entry(&judge_args.instance).ok()?.clone();
        let inst = slice.instance(&judge_args.instance).ok()?.clone();
        let patch = commit_patch(&run.workspace(), seed, sha).ok()?;
        let found = FoundCandidate {
            tip: GoalTip {
                branch: "replay".to_string(),
                sha: sha.to_string(),
                committer_time: 0,
            },
            patch,
            considered: 1,
        };
        eprintln!(
            "swe-replay: judging {} tip {}",
            run.task_id,
            sha.get(..sha.len().min(12)).unwrap_or(sha)
        );
        judge_one_tip(
            &found,
            &[],
            &inst,
            &entry,
            &cfg,
            &exec,
            std::time::Instant::now(),
            None,
        )
        .resolved
    };
    // Exported trees of `--offline-facts` live here and are removed per run.
    let facts_scratch =
        std::env::temp_dir().join(format!("permagent-replay-facts-{}", std::process::id()));
    let mut evidence = Vec::new();
    for run in &runs {
        let run_name = run
            .dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let seed = permagent_eval::swebench::workspace_seed_commit(&run.workspace()).ok();
        let verdict = permagent_eval::swebench::verdict_for_kept_run(
            &verdicts,
            &run.tier,
            &run.task_id,
            &run_name,
            seed.as_deref(),
        );
        let judge: Option<TipJudge<'_>> = if args.judge_missing {
            Some(&mut judge_one)
        } else {
            None
        };
        let mut task = load_task_evidence(run, verdict, judge);
        if args.offline_facts {
            eprintln!("swe-replay: offline facts for {}", run.task_id);
            if let Err(e) = apply_offline_facts(
                &mut task,
                run,
                &ShellRunner,
                &facts_scratch,
                args.refresh_facts,
            ) {
                eprintln!("swe-replay: offline facts for {}: {e:#}", run.task_id);
            }
        }
        evidence.push(task);
    }
    let opts = PolicyOpts {
        unverified_lands: args.unverified_lands,
        unattended_best_effort: args.unattended_best_effort,
        score_threshold: args.score_threshold,
        history_reads: if args.history_reads == "advisory" {
            permagent_eval::acceptance::HistoryReadMode::Advisory
        } else {
            permagent_eval::acceptance::HistoryReadMode::Fail
        },
        newly_failing_is_fatal: args.newly_failing == "fatal",
        selector: args.selector,
    };
    let results = replay_all(&evidence, &policies, &opts);
    let paired = paired_comparisons(&results);
    print!("{}", render_text(&results, &paired));
    print!("{}", render_deciders(&evidence, &results));
    if let Some(obj) = report.as_object_mut() {
        obj.insert(
            "replay".to_string(),
            replay_json(&evidence, &results, &paired, &opts),
        );
    }
    fs::write(&args.out, serde_json::to_string_pretty(&report)?)
        .with_context(|| format!("writing {}", args.out.display()))?;
    println!("wrote {}", args.out.display());
    Ok(())
}

fn cmd_swe_summary(args: SweSummaryArgs) -> Result<()> {
    use permagent_eval::swebench::{
        load_verdicts, render_summary_markdown, summarize_report, LoadedSlice,
    };
    let text = fs::read_to_string(&args.report)
        .with_context(|| format!("reading {}", args.report.display()))?;
    let report: serde_json::Value =
        serde_json::from_str(&text).context("the report is not JSON (use `run --format json`)")?;
    let slice = args.slice.as_deref().map(LoadedSlice::load).transpose()?;
    let verdicts = args
        .verdict_dir
        .as_deref()
        .map(load_verdicts)
        .unwrap_or_default();
    let summaries = summarize_report(&report, slice.as_ref(), &verdicts);
    if summaries.is_empty() {
        bail!("no swe-bench tasks in {}", args.report.display());
    }
    let md = render_summary_markdown(&summaries);
    print!("{md}");
    if let Some(out) = &args.out {
        fs::write(out, &md).with_context(|| format!("writing {}", out.display()))?;
    }
    Ok(())
}

fn resolve_tasks_dir(arg: &TasksDirArg) -> PathBuf {
    arg.tasks_dir
        .clone()
        .unwrap_or_else(|| PathBuf::from(DEFAULT_TASKS_DIR))
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Command::EnvAudit(args) => env_audit::run(args),
        Command::Run(args) => cmd_run(args),
        Command::Ab(args) => cmd_ab(args),
        Command::Report(args) => cmd_report(args),
        Command::Knobs => cmd_knobs(),
        Command::Tier0(args) => cmd_tier0(args),
        Command::Balance(args) => cmd_balance(args),
        Command::Plan(args) => cmd_plan(args),
        Command::List(arg) => cmd_list(&resolve_tasks_dir(&arg)),
        Command::Validate(arg) => cmd_validate(&resolve_tasks_dir(&arg)),
        Command::Qualify(args) => cmd_qualify(args),
        Command::Regrade(args) => cmd_regrade(args),
        Command::Graduate(args) => cmd_graduate(args),
        Command::DispatchInventory(args) => cmd_dispatch_inventory(args),
        Command::Models(args) => cmd_models(args),
        Command::SweMaterialize(args) => cmd_swe_materialize(args),
        Command::SweLiveMaterialize(args) => cmd_swe_live_materialize(args),
        Command::SweJudge(args) => cmd_swe_judge(args),
        Command::SweSummary(args) => cmd_swe_summary(args),
        Command::SweRejudge(args) => cmd_swe_rejudge(args),
        Command::SweReplay(args) => cmd_swe_replay(args),
        Command::SweManifest(args) => cmd_swe_manifest(args),
        Command::SweCriticReplay(args) => cmd_swe_critic_replay(args),
        Command::SweSelectorBench(args) => permagent_eval::selector_bench::run(args),
        Command::SweBranch(args) => swe_branch::run(args),
        Command::Program { command } => cmd_program(command),
    }
}

#[derive(Args, Debug)]
struct BalanceArgs {
    /// Provider id (e.g. `deepseek`, `custom_deepseek`).
    #[arg(long)]
    provider: String,
    /// Read the API key from the OS keychain (as `run --use-keyring`)
    /// instead of the provider's environment variable.
    #[arg(long)]
    use_keyring: bool,
    /// Print one JSON object instead of a line of text.
    #[arg(long)]
    json: bool,
}

fn cmd_balance(args: BalanceArgs) -> Result<()> {
    if !permagent_eval::balance::is_supported(&args.provider) {
        eprintln!(
            "{}",
            permagent_eval::balance::unknown_provider_message(&args.provider)
        );
        std::process::exit(2);
    }
    let probe = permagent_eval::balance::probe(&args.provider, args.use_keyring)?;
    if args.json {
        println!("{}", serde_json::to_string(&probe)?);
    } else {
        println!(
            "{} balance {:.2} {} (granted {:.2}, topped up {:.2}) at {}",
            probe.provider,
            probe.total,
            probe.currency,
            probe.granted,
            probe.topped_up,
            probe.fetched_at
        );
    }
    Ok(())
}

fn cmd_models(args: ModelsArgs) -> Result<()> {
    let db = match args.db {
        Some(db) => db,
        None => permagent_eval::models::default_db_path()
            .context("no home directory to locate the inventory database; pass --db")?,
    };
    if !db.exists() {
        bail!(
            "inventory database not found at {} (pass --db)",
            db.display()
        );
    }
    let mut rows = permagent_eval::models::read_discovered_from_path(&db)?;
    if let Some(provider) = &args.provider {
        rows.retain(|r| &r.provider == provider);
    }
    if args.json {
        println!("{}", serde_json::to_string_pretty(&rows)?);
    } else {
        print!("{}", permagent_eval::models::render_text(&rows));
    }
    Ok(())
}

fn cmd_dispatch_inventory(args: DispatchInventoryArgs) -> Result<()> {
    let inventory =
        permagent_eval::scan_production_rust(&args.root).map_err(|error| anyhow::anyhow!(error))?;
    if args.json {
        println!("{}", serde_json::to_string_pretty(&inventory)?);
    } else {
        println!("dispatch inventory {}", inventory.ruleset);
        for seam in &inventory.seams {
            println!(
                "{}:{} {:?} {} {:?}",
                seam.path, seam.line, seam.kind, seam.symbol, seam.classification
            );
        }
        println!(
            "{} seam(s), {} strict failure(s)",
            inventory.seams.len(),
            inventory.strict_failures().len()
        );
    }
    if args.strict {
        inventory
            .validate_promotion()
            .map_err(|error| anyhow::anyhow!(error))?;
    }
    Ok(())
}

fn cmd_program(command: ProgramCommand) -> Result<()> {
    match command {
        ProgramCommand::Validate(args) => {
            let (program, frontier) = load_program_manifest(&args.manifest)?;
            render_program_validation(&program, &frontier, &args.format)
        }
        ProgramCommand::Frontier(args) => {
            let (_, frontier) = load_program_manifest(&args.manifest)?;
            render_program_frontier(&frontier, &args.format)
        }
        ProgramCommand::Transition(args) => cmd_program_transition(args),
        ProgramCommand::Reopen(args) => cmd_program_reopen(args),
    }
}

fn load_program_manifest(path: &Path) -> Result<(ProgramDag, ProgramFrontier)> {
    let raw = fs::read_to_string(path)
        .with_context(|| format!("reading program manifest from {}", path.display()))?;
    let program = ProgramDag::from_yaml(&raw)
        .with_context(|| format!("parsing program manifest from {}", path.display()))?;
    let frontier = program
        .validate()
        .with_context(|| format!("validating program manifest {}", path.display()))?;
    Ok((program, frontier))
}

fn render_program_validation(
    program: &ProgramDag,
    frontier: &ProgramFrontier,
    format: &str,
) -> Result<()> {
    if format == "json" {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "valid": true,
                "program_id": program.program_id,
                "objective": program.objective,
                "terminal_node": program.terminal_node,
                "frontier": frontier,
            }))?
        );
    } else {
        println!("OK: program {:?} is valid", program.program_id);
        println!("objective: {}", program.objective);
        println!("terminal_node: {}", program.terminal_node);
        print_frontier_text(frontier);
    }
    Ok(())
}

fn render_program_frontier(frontier: &ProgramFrontier, format: &str) -> Result<()> {
    if format == "json" {
        println!("{}", serde_json::to_string_pretty(frontier)?);
    } else {
        print_frontier_text(frontier);
    }
    Ok(())
}

fn print_frontier_text(frontier: &ProgramFrontier) {
    println!("active: {}", display_nodes(&frontier.active));
    println!("ready: {}", display_nodes(&frontier.ready));
    println!(
        "approval_required: {}",
        display_nodes(&frontier.approval_required)
    );
    println!("blocked: {}", display_nodes(&frontier.blocked));
    println!("complete: {}", frontier.complete);
}

fn display_nodes(nodes: &[String]) -> String {
    if nodes.is_empty() {
        "(none)".to_owned()
    } else {
        nodes.join(", ")
    }
}

fn cmd_program_transition(args: ProgramTransitionArgs) -> Result<()> {
    let source_manifest = std::fs::read_to_string(&args.manifest)
        .with_context(|| format!("reading program manifest {}", args.manifest.display()))?;
    let (mut program, _) = load_program_manifest(&args.manifest)?;
    let receipts = args
        .receipts
        .iter()
        .map(|raw| parse_exit_gate_receipt(raw))
        .collect::<Result<Vec<_>>>()?;

    let daemon_response = if args.daemon {
        // The daemon is authoritative for a handoff. In particular, an
        // in-place retry starts from the daemon's already-transitioned
        // manifest (the source node is Passed), so applying the pure local
        // Active -> Passed transition first would incorrectly reject a safe
        // durable retry. Shape validation still happens before the request;
        // lifecycle/completion validation remains in the authenticated daemon.
        program.validate().context("validating program manifest")?;
        let goal = args
            .goal
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("--goal is required with --daemon"))?;
        Some(post_program_handoff(
            goal,
            &args.node,
            &source_manifest,
            &receipts,
        )?)
    } else {
        None
    };
    let transition = if let Some(response) = daemon_response.as_ref() {
        daemon_response_transition(response)?
    } else {
        program
            .transition_node(&args.node, &receipts)
            .map_err(|error| anyhow::anyhow!(error))?
    };

    let destination = match (args.out, args.in_place) {
        (Some(_), true) => unreachable!("clap rejects --out with --in-place"),
        (Some(path), false) => Some(path),
        (None, true) => Some(args.manifest.clone()),
        (None, false) => None,
    };
    let rendered_manifest = daemon_response
        .as_ref()
        .map(|response| response.manifest.clone())
        .unwrap_or_else(|| serde_yaml::to_string(&program).expect("validated program serializes"));
    if let Some(path) = &destination {
        atomic_write(path, rendered_manifest.as_bytes()).with_context(|| {
            format!("atomically writing program manifest to {}", path.display())
        })?;
    }
    render_program_transition(
        &transition,
        destination.as_deref(),
        &args.format,
        daemon_response
            .as_ref()
            .map(|response| response.status.as_str()),
    )
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct DaemonHandoffResponse {
    status: String,
    program_id: String,
    node_id: String,
    activated: Vec<String>,
    approval_required: Vec<String>,
    manifest: String,
}

fn daemon_response_transition(response: &DaemonHandoffResponse) -> Result<ProgramTransition> {
    let program = ProgramDag::from_yaml(&response.manifest)
        .context("decoding transitioned daemon manifest")?;
    if response.program_id != program.program_id {
        bail!("daemon response program_id does not match its manifest");
    }
    if response.node_id.trim().is_empty() {
        bail!("daemon response node_id is empty");
    }
    if !program.nodes.iter().any(|node| node.id == response.node_id) {
        bail!("daemon response node_id is absent from its manifest");
    }
    let frontier = program
        .validate()
        .context("validating transitioned daemon manifest")?;
    Ok(ProgramTransition {
        node_id: response.node_id.clone(),
        activated: response.activated.clone(),
        approval_required: response.approval_required.clone(),
        frontier,
    })
}

fn daemon_port() -> u16 {
    let Some(home) = dirs::home_dir() else {
        return 3001;
    };
    let path = home.join(".permagent/config.yaml");
    std::fs::read_to_string(path)
        .ok()
        .and_then(|contents| serde_yaml::from_str::<serde_yaml::Value>(&contents).ok())
        .and_then(|yaml| {
            yaml.get("daemon")
                .and_then(|d| d.get("port"))
                .and_then(|p| p.as_u64())
        })
        .and_then(|port| u16::try_from(port).ok())
        .unwrap_or(3001)
}

fn daemon_token() -> Result<String> {
    let home = dirs::home_dir().context("could not determine home directory")?;
    let path = home.join(".permagent/secrets/daemon_token.json");
    let contents = std::fs::read_to_string(&path)
        .with_context(|| format!("reading daemon token from {}", path.display()))?;
    serde_json::from_str::<serde_json::Value>(&contents)
        .context("parsing daemon token")?
        .get("token")
        .and_then(|value| value.as_str())
        .map(str::to_owned)
        .context("daemon token is missing")
}

fn post_program_handoff(
    source_goal_id: &str,
    node_id: &str,
    manifest: &str,
    receipts: &[ExitGateReceipt],
) -> Result<DaemonHandoffResponse> {
    let token = daemon_token()?;
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .context("building daemon handoff client")?;
    let response = client
        .post(format!(
            "http://127.0.0.1:{}/api/program/handoff",
            daemon_port()
        ))
        .bearer_auth(token)
        .json(&serde_json::json!({
            "sourceGoalId": source_goal_id,
            "nodeId": node_id,
            "manifest": manifest,
            "receipts": receipts,
        }))
        .send()
        .context("posting program handoff to daemon")?;
    let status = response.status();
    let body = response.text().context("reading daemon handoff response")?;
    if !status.is_success() {
        let bounded: String = body.chars().take(500).collect();
        bail!("daemon program handoff failed ({status}): {bounded}");
    }
    serde_json::from_str(&body).context("decoding daemon program handoff response")
}

fn cmd_program_reopen(args: ProgramReopenArgs) -> Result<()> {
    let (mut program, _) = load_program_manifest(&args.manifest)?;
    let reopened = program
        .reopen_for_regression(&args.node, &args.reason)
        .map_err(|error| anyhow::anyhow!(error))?;

    let destination = match (args.out, args.in_place) {
        (Some(_), true) => unreachable!("clap rejects --out with --in-place"),
        (Some(path), false) => Some(path),
        (None, true) => Some(args.manifest.clone()),
        (None, false) => None,
    };
    let rendered_manifest =
        serde_yaml::to_string(&program).context("serializing program manifest")?;
    if let Some(path) = &destination {
        atomic_write(path, rendered_manifest.as_bytes()).with_context(|| {
            format!("atomically writing program manifest to {}", path.display())
        })?;
    }
    render_program_reopen(&reopened, destination.as_deref(), &args.format)
}

fn parse_exit_gate_receipt(raw: &str) -> Result<ExitGateReceipt> {
    let (gate, status) = raw
        .rsplit_once('=')
        .ok_or_else(|| anyhow::anyhow!("invalid receipt {raw:?}; expected GATE=passed|failed"))?;
    let gate = gate.trim();
    if gate.is_empty() {
        bail!("invalid receipt {raw:?}; gate name cannot be empty");
    }
    match status.trim() {
        "passed" => Ok(ExitGateReceipt::passed(gate)),
        "failed" => Ok(ExitGateReceipt::failed(gate)),
        other => bail!("invalid receipt status {other:?} in {raw:?}; expected passed or failed"),
    }
}

fn render_program_transition(
    transition: &ProgramTransition,
    destination: Option<&Path>,
    format: &str,
    daemon_status: Option<&str>,
) -> Result<()> {
    if format == "json" {
        let mut value = serde_json::to_value(transition)?;
        if let Some(path) = destination {
            value["manifest_written"] = serde_json::json!(path);
        }
        if let Some(status) = daemon_status {
            value["daemon_handoff"] = serde_json::json!(status);
        }
        println!("{}", serde_json::to_string_pretty(&value)?);
    } else {
        println!("passed node: {}", transition.node_id);
        println!("activated: {}", display_nodes(&transition.activated));
        println!(
            "approval_required: {}",
            display_nodes(&transition.approval_required)
        );
        if let Some(path) = destination {
            println!("manifest written: {}", path.display());
        } else {
            println!("manifest not written (read-only; pass --out or --in-place)");
        }
        if let Some(status) = daemon_status {
            println!("daemon handoff: {status}");
        }
        print_frontier_text(&transition.frontier);
    }
    Ok(())
}

fn render_program_reopen(
    reopened: &ProgramReopen,
    destination: Option<&Path>,
    format: &str,
) -> Result<()> {
    if format == "json" {
        let mut value = serde_json::to_value(reopened)?;
        if let Some(path) = destination {
            value["manifest_written"] = serde_json::json!(path);
        }
        println!("{}", serde_json::to_string_pretty(&value)?);
    } else {
        println!("reopened node: {}", reopened.node_id);
        println!("reason: {}", reopened.reason);
        println!(
            "reset descendants: {}",
            display_nodes(&reopened.reset_descendants)
        );
        println!("approval_required: {}", reopened.approval_required);
        if let Some(path) = destination {
            println!("manifest written: {}", path.display());
        } else {
            println!("manifest not written (read-only; pass --out or --in-place)");
        }
        print_frontier_text(&reopened.frontier);
    }
    Ok(())
}

/// Write bytes using a same-directory temporary file followed by rename. No
/// caller invokes this until parsing, validation, receipts, and the pure
/// transition have all succeeded, so failed/replayed transitions leave the
/// original manifest untouched.
fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    if !parent.is_dir() {
        bail!("output parent {} is not a directory", parent.display());
    }
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| anyhow::anyhow!("output path must have a valid file name"))?;
    let pid = std::process::id();
    let mut temp_path = None;
    let mut temp_file = None;
    for attempt in 0..100u32 {
        let candidate = parent.join(format!(".{file_name}.permagent-eval-{pid}-{attempt}.tmp"));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => {
                temp_path = Some(candidate);
                temp_file = Some(file);
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    }
    let temp_path =
        temp_path.ok_or_else(|| anyhow::anyhow!("could not allocate temporary output file"))?;
    let mut temp_file = temp_file.expect("temporary path and file are paired");
    let result = (|| -> Result<()> {
        temp_file.write_all(bytes)?;
        temp_file.sync_all()?;
        fs::rename(&temp_path, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp_path);
    }
    result
}

/// Read one `--record` file's qualification record(s). Each file may hold a
/// single [`RunQualificationRecord`] object (what `run`/`ab` write for one
/// tier/arm) or a JSON array of them (what `run` writes when it ran more
/// than one tier in a single invocation) — tried in that order so either
/// shape round-trips.
fn read_qualification_records(path: &Path) -> Result<Vec<RunQualificationRecord>> {
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("reading qualification record {}", path.display()))?;
    if let Ok(many) = serde_json::from_str::<Vec<RunQualificationRecord>>(&raw) {
        return Ok(many);
    }
    let one: RunQualificationRecord = serde_json::from_str(&raw).with_context(|| {
        format!(
            "{} is neither a qualification record nor an array of them",
            path.display()
        )
    })?;
    Ok(vec![one])
}

fn cmd_qualify(args: QualifyArgs) -> Result<()> {
    let input: QualificationInput = if !args.records.is_empty() {
        if args.heldout_tasks.is_empty() {
            bail!(
                "--record requires at least one --heldout-task: the held-out/optimizer split \
                 is a policy decision, not something a raw run record carries"
            );
        }
        let mut records = Vec::new();
        for path in &args.records {
            records.extend(read_qualification_records(path)?);
        }
        let baseline = args
            .token_baseline
            .as_deref()
            .map(read_qualification_records)
            .transpose()?;
        if baseline.as_ref().is_some_and(|records| records.len() != 1) {
            bail!("--token-baseline requires exactly one locked qualification record");
        }
        let mut references = Vec::new();
        for path in &args.reference_records {
            references.extend(read_qualification_records(path)?);
        }
        qualification_input_with_token_comparisons(
            &records,
            args.benchmark_version.clone(),
            args.optimizer_tasks.clone(),
            args.heldout_tasks.clone(),
            &TokenComparisons {
                baseline: baseline.as_ref().and_then(|records| records.first()),
                references: &references,
            },
        )
    } else {
        let path = args
            .input
            .as_deref()
            .context("either --input or --record is required")?;
        let raw = if path == Path::new("-") {
            let mut raw = String::new();
            std::io::Read::read_to_string(&mut std::io::stdin(), &mut raw)
                .context("reading qualification evidence from stdin")?;
            raw
        } else {
            std::fs::read_to_string(path).with_context(|| {
                format!("reading qualification evidence from {}", path.display())
            })?
        };
        serde_json::from_str(&raw).with_context(|| {
            format!(
                "parsing qualification evidence JSON from {}",
                path.display()
            )
        })?
    };
    let report = permagent_eval::qualify(&input).context("validating qualification evidence")?;
    let rendered = serde_json::to_string_pretty(&report)?;
    println!("{rendered}");
    if let Some(path) = &args.out {
        std::fs::write(path, format!("{rendered}\n"))
            .with_context(|| format!("writing scorecard to {}", path.display()))?;
        eprintln!("scorecard written to {}", path.display());
    }
    Ok(())
}

/// Resolve the target role from `--role`/`--worker` (see [`GraduateArgs`]'s
/// doc for the precedence). Never guesses beyond that documented default.
fn resolve_graduate_role(args: &GraduateArgs) -> Result<WorkflowRole> {
    if let Some(tag) = &args.role {
        return WorkflowRole::from_tag(tag).ok_or_else(|| {
            anyhow::anyhow!(
                "unknown role '{}' — expected one of: orchestrate (alias: hard), edit, \
                 mechanical, review, local",
                tag
            )
        });
    }
    if args.worker {
        return Ok(WorkflowRole::Edit);
    }
    Ok(WorkflowRole::Orchestrate)
}

/// Thin CLI wrapper over the library entry point
/// [`permagent_eval::graduate::graduate_runs_into_directory`]: resolve the
/// `--role`/`--worker` flags and the default directory path (both
/// CLI-specific), delegate the real read/compute/write work, then print the
/// before/after summary. Kept thin deliberately — the read/compute/write
/// core lives in the library so it is reachable from OUTSIDE this crate too
/// (see that function's doc for why: `crates/goose`'s cross-crate
/// schema-drift test).
fn cmd_graduate(args: GraduateArgs) -> Result<()> {
    let role = resolve_graduate_role(&args)?;
    let directory_path = match &args.directory {
        Some(p) => p.clone(),
        None => default_directory_path()?,
    };
    let outcome = graduate_runs_into_directory_with_smoke(
        &GraduateRequest {
            runs: &args.runs,
            provider: args.provider.as_deref(),
            model: args.model.as_deref(),
            role,
            snapshot_date: args.snapshot_date.as_deref(),
            directory_path: &directory_path,
            dry_run: args.dry_run,
        },
        args.smoke_task_id.as_deref(),
    )?;

    let summary = describe_change(
        &outcome.provider,
        &outcome.model,
        outcome.role,
        outcome.before.as_ref(),
        &outcome.after,
    );
    println!("{summary}");
    for (run_id, source) in &outcome.run_sources {
        println!("  evidence: {run_id} <- {}", source.as_str());
    }
    if outcome.written {
        println!("\nWrote {}", directory_path.display());
    } else {
        println!("\n(dry run — nothing written)");
    }
    Ok(())
}

fn cmd_list(tasks_dir: &Path) -> Result<()> {
    let tasks = load_task_set(tasks_dir)?;
    println!("{} tasks in {}", tasks.len(), tasks_dir.display());
    for t in &tasks {
        println!("  {:<20} [{}] {}", t.spec.id, t.spec.category, t.spec.title);
    }
    Ok(())
}

fn cmd_validate(tasks_dir: &Path) -> Result<()> {
    let tasks = load_task_set(tasks_dir)?;
    for t in &tasks {
        // Extra on-disk coupling checks beyond spec.validate().
        if !t.has_oracle() && !t.has_workspace() {
            eprintln!(
                "warning: task {:?} has neither a workspace/ nor an oracle/ directory",
                t.spec.id
            );
        }
    }
    println!(
        "OK: {} task(s) valid in {}",
        tasks.len(),
        tasks_dir.display()
    );
    Ok(())
}

fn cmd_plan(args: PlanArgs) -> Result<()> {
    let tiers = args.tiers.resolve()?;
    let tasks_dir = resolve_tasks_dir(&args.tasks_dir);
    let tasks = select_tasks_in_dir(load_task_set(&tasks_dir)?, &args.tasks, &tasks_dir)?;
    let workdir = Path::new("<workspace>");
    let data_root = Path::new("<data-root>");
    for tier in &tiers {
        println!("# tier: {} ({} {})", tier.name, tier.provider, tier.model);
        for task in &tasks {
            // `plan` never touches disk or shells out (it's "safe anywhere; no
            // models are called"), so the recipe path shown here is the SHAPE
            // `run` would actually write, not a real file. The task's prompt
            // is never a separate `-t`/`--text` flag — it is embedded inside
            // that recipe file (`--recipe` and `-t` are mutually exclusive on
            // the CLI: crates/goose-cli/src/cli.rs:188-220).
            let recipe_path = data_root.join(format!("{}-recipe.yaml", task.spec.id));
            let inv = build_invocation(
                &task.spec,
                tier,
                workdir,
                data_root,
                &recipe_path,
                &args.permagent_bin,
                args.use_keyring,
            );
            println!("## {}", task.spec.id);
            println!("{}", inv.display_line());
            println!(
                "  (prompt for {:?} is embedded in {} — see `recipe_with_prompt`; \
                 --recipe and -t/--text cannot both be passed)\n",
                task.spec.id,
                recipe_path.display()
            );
        }
    }
    Ok(())
}

/// Add `run_id`/`generated_at` to a `render_json` report's top-level object
/// — pure so it is unit-tested without shelling out to the harness (see
/// `cmd_run`'s call site for why this is additive envelope metadata rather
/// than a `report.rs` change).
fn stamp_json_envelope(
    mut value: serde_json::Value,
    run_id: &str,
    generated_at: chrono::DateTime<chrono::Utc>,
) -> serde_json::Value {
    if let Some(obj) = value.as_object_mut() {
        obj.insert("run_id".to_string(), serde_json::json!(run_id));
        obj.insert(
            "generated_at".to_string(),
            serde_json::json!(generated_at.to_rfc3339()),
        );
    }
    value
}

/// G3 (`docs/orchestrator/CODING_HARNESS_ROLE_GRADUATION_DAG.md`): add the
/// run-wide `dag_selection_pct` to a `render_json` report's top-level object
/// — the exact field `permagent-eval graduate`'s `RunFile::dag_selection_pct`
/// already reads (`graduate.rs`), populated for real once this run attempted
/// at least one `category: "selection"` fixture. Kept as its own small
/// function (rather than folded into `stamp_json_envelope`) so that
/// function's own D2 contract/tests are untouched — see its call site in
/// `cmd_run`.
fn stamp_dag_selection_pct(mut value: serde_json::Value, pct: Option<f64>) -> serde_json::Value {
    if let (Some(obj), Some(p)) = (value.as_object_mut(), pct) {
        obj.insert("dag_selection_pct".to_string(), serde_json::json!(p));
    }
    value
}

fn stamp_task_order(
    mut value: serde_json::Value,
    seed: Option<u64>,
    order: &[String],
) -> serde_json::Value {
    if let Some(obj) = value.as_object_mut() {
        if let Some(seed) = seed {
            obj.insert("task_order_seed".to_string(), serde_json::json!(seed));
            obj.insert("task_order".to_string(), serde_json::json!(order));
        }
    }
    value
}

fn stamp_session_provenance(
    mut value: serde_json::Value,
    permagent_bin: &str,
    bin_sha: Option<&str>,
    reports: &[TierReport],
) -> serde_json::Value {
    use permagent_eval::provenance::{session_provenance, RunModelProvenance};
    let tier_rows: Vec<(String, String, String, RunModelProvenance)> = reports
        .iter()
        .map(|tr| {
            let mut scan = RunModelProvenance::default();
            scan.requested_models.insert(tr.model.clone());
            for r in &tr.results {
                if let Some(task) = &r.provenance {
                    if let Some(mode) = &task.pipeline_mode {
                        scan.pipeline_mode = Some(match scan.pipeline_mode.as_deref() {
                            None => mode.clone(),
                            Some(prior) if prior == mode.as_str() => mode.clone(),
                            Some(_) => "mixed".into(),
                        });
                    }
                    if scan.requests.is_empty() {
                        scan.sampling = task.sampling.clone();
                    }
                    scan.requested_models
                        .extend(task.requested_models.iter().cloned());
                    scan.returned_models
                        .extend(task.returned_models.iter().cloned());
                    scan.endpoint_hosts
                        .extend(task.endpoint_hosts.iter().cloned());
                    scan.requests.extend(task.requests.iter().cloned());
                }
            }
            (tr.tier.clone(), tr.provider.clone(), tr.model.clone(), scan)
        })
        .collect();
    let prov = session_provenance(permagent_bin, bin_sha, &tier_rows);
    if let Some(obj) = value.as_object_mut() {
        obj.insert("provenance".to_string(), prov);
    }
    value
}

fn cmd_swe_manifest(args: SweManifestArgs) -> Result<()> {
    use permagent_eval::run_manifest::{build_manifest, load_expected_task_ids, manifest_to_json};
    let text = fs::read_to_string(&args.report)
        .with_context(|| format!("reading {}", args.report.display()))?;
    let report: serde_json::Value = serde_json::from_str(&text)
        .with_context(|| format!("{} is not JSON", args.report.display()))?;
    let expect = args.expect.clone();
    let expected = load_expected_task_ids(&expect)?;
    if expected.is_empty() {
        bail!("no expected task ids in {}", args.expect.display());
    }
    let _ = args.runs_dir.as_path();
    let _ = resolve_tasks_dir(&args.tasks_dir);
    let mut manifest = build_manifest(&report, &args.rejudged, &expected)?;
    let role_candidates = match &args.role_candidates {
        Some(path) => {
            let text =
                fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
            Some(
                serde_json::from_str::<serde_json::Value>(&text)
                    .with_context(|| format!("{} is not JSON", path.display()))?,
            )
        }
        None => None,
    };
    permagent_eval::run_manifest::apply_inventory(
        &mut manifest,
        args.inventory_snapshot_id.as_deref(),
        args.price_snapshot_id.as_deref(),
        role_candidates,
    );
    let json = manifest_to_json(&manifest);
    fs::write(&args.out, serde_json::to_string_pretty(&json)?)
        .with_context(|| format!("writing {}", args.out.display()))?;
    println!("wrote {}", args.out.display());
    Ok(())
}

/// The env var name the harness under test reads to install a provider
/// cassette. Mirrors `crate::providers::cassette::
/// PERMAGENT_PROVIDER_CASSETTE_ENV` in the `permagent` crate — this binary
/// deliberately does not depend on that crate, so the name is duplicated
/// here and pinned by `cassette_arg_becomes_the_provider_cassette_env_var`.
const PERMAGENT_PROVIDER_CASSETTE_ENV: &str = "PERMAGENT_PROVIDER_CASSETTE";

/// Lane R1: `--cassette <dir>` rides the SAME "arm env wins last" seam
/// `runner::run_task` already gives an A/B arm ([`RunConfig::arm_env`],
/// applied after the invocation's own defaults — runner.rs's
/// `inv.envs.extend(cfg.arm_env...)`), so a plain `run` needs no new
/// plumbing in `runner.rs`/`invocation.rs` to reach the child `permagent`
/// process. Empty without `--cassette`, so a normal run is byte-for-byte
/// unchanged.
fn cassette_arm_env(cassette: Option<&Path>, mode: &str) -> Vec<(String, String)> {
    match cassette {
        Some(dir) => vec![(
            PERMAGENT_PROVIDER_CASSETTE_ENV.to_string(),
            format!("{}:{}", mode, dir.display()),
        )],
        None => Vec::new(),
    }
}

/// Build the immutable shared-governor environment once per eval command.
/// `--budget-usd` becomes a pre-dispatch run ceiling; an operator may also set
/// persistent aggregate and provider ceilings through the PERMAGENT_SPEND_*
/// variables. The same values are applied after A/B arm overrides.
fn spend_governor_env(budget_usd: Option<f64>, runs_root: &Path) -> Vec<(String, String)> {
    const DB: &str = "PERMAGENT_SPEND_GOVERNOR_DB";
    const SCOPE: &str = "PERMAGENT_SPEND_SCOPE";
    const RUN: &str = "PERMAGENT_SPEND_RUN_ID";
    const RUN_LIMIT: &str = "PERMAGENT_SPEND_RUN_CEILING_USD";
    const AGGREGATE: &str = "PERMAGENT_SPEND_AGGREGATE_CEILING_USD";
    const PROVIDERS: &str = "PERMAGENT_SPEND_PROVIDER_CEILINGS_JSON";
    let enabled = budget_usd.is_some()
        || [DB, SCOPE, RUN, RUN_LIMIT, AGGREGATE, PROVIDERS]
            .iter()
            .any(|key| std::env::var_os(key).is_some());
    if !enabled {
        return Vec::new();
    }
    let configured_db = std::env::var(DB)
        .ok()
        .map(PathBuf::from)
        .unwrap_or_else(|| runs_root.join("spend-governor.sqlite3"));
    let stable_db = if configured_db.is_absolute() {
        configured_db
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("/"))
            .join(configured_db)
    };
    let mut env = vec![
        (DB.to_string(), stable_db.to_string_lossy().into_owned()),
        (
            SCOPE.to_string(),
            std::env::var(SCOPE).unwrap_or_else(|_| "permagent-eval".to_string()),
        ),
        (
            RUN.to_string(),
            std::env::var(RUN).unwrap_or_else(|_| {
                format!(
                    "eval-{}-{}",
                    chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default(),
                    std::process::id()
                )
            }),
        ),
    ];
    if let Some(limit) = budget_usd {
        env.push((RUN_LIMIT.to_string(), limit.to_string()));
    } else if let Ok(limit) = std::env::var(RUN_LIMIT) {
        env.push((RUN_LIMIT.to_string(), limit));
    }
    for key in [AGGREGATE, PROVIDERS] {
        if let Ok(value) = std::env::var(key) {
            env.push((key.to_string(), value));
        }
    }
    env
}

/// Lane N: `--best-of N` rides the same "arm env wins last" seam as
/// `--cassette`. Empty without the flag, so an ordinary run is unchanged.
fn best_of_arm_env(best_of: Option<u32>) -> Vec<(String, String)> {
    match best_of {
        Some(n) => vec![(
            permagent_eval::selector::BEST_OF_ENV.to_string(),
            n.to_string(),
        )],
        None => Vec::new(),
    }
}

/// Whether this run will be served entirely from a cassette — i.e. no real
/// provider is constructed, nothing is spent, and no credential is needed.
fn cassette_is_replaying(cassette: Option<&Path>, mode: &str) -> bool {
    cassette.is_some() && mode == "replay"
}

fn cmd_run(args: RunArgs) -> Result<()> {
    let tiers = args.tiers.resolve()?;
    let tasks_dir = resolve_tasks_dir(&args.tasks_dir);
    let mut tasks: Vec<Task> =
        select_tasks_in_dir(load_task_set(&tasks_dir)?, &args.tasks, &tasks_dir)?;
    if tasks.is_empty() {
        bail!("no tasks to run in {}", tasks_dir.display());
    }
    let task_order_seed = args.shuffle_seed;
    if let Some(seed) = task_order_seed {
        permagent_eval::shuffle_tasks(&mut tasks, seed);
    }
    let task_order: Vec<String> = tasks.iter().map(|t| t.spec.id.clone()).collect();

    // Lane R1: a `replay` run never constructs a real provider at all (see
    // `crates/goose/src/providers/cassette.rs`), so a tier's API key is not
    // required for it. Demanding one would make the free replay slice
    // impossible on a machine with no credentials — which is exactly the
    // machine M0.5 ("replay slice green before any paid slice") exists to
    // serve. A `record` run DOES call the real provider and still needs its
    // key, so the bypass is deliberately narrow.
    let replaying = cassette_is_replaying(args.cassette.as_deref(), &args.cassette_mode);
    preflight_keys(
        &tiers,
        args.allow_missing_keys || replaying,
        args.use_keyring,
    )?;
    if !binary_resolves(&args.permagent_bin) {
        eprintln!(
            "warning: harness binary {:?} not found on PATH — runs will error. \
             Pass --permagent-bin <path> or build/install it first.",
            args.permagent_bin
        );
    }
    // Every task changes the child process cwd to its isolated workspace. A
    // caller-supplied relative path such as `./target/debug/permagent` would
    // therefore resolve inside that scratch directory and fail before the
    // first model/tool call. Resolve path-like binaries once from the
    // operator's cwd; bare command names intentionally continue to use PATH.
    let permagent_bin = resolved_binary(&args.permagent_bin);

    let runs_root = args
        .runs_dir
        .clone()
        .unwrap_or_else(|| std::env::temp_dir().join("permagent-eval-runs"));
    let spend_governor_env = spend_governor_env(args.budget_usd, &runs_root);
    let mut arm_env = cassette_arm_env(args.cassette.as_deref(), &args.cassette_mode);
    arm_env.extend(best_of_arm_env(args.best_of));
    let cfg = RunConfig {
        permagent_bin,
        runs_root,
        keep: args.keep,
        use_keyring: args.use_keyring,
        arm_env,
        spend_governor_env,
        harness_timeout_secs: args.harness_timeout_secs,
        withhold_unverified: args.withhold_unverified,
        provider_refusal_stop_after: args.provider_refusal_stop_after,
        min_free_local_gib: args.min_free_local_gib,
        disk_wait_secs: args.disk_wait_secs,
        disk_poll_secs: 60,
        custom_providers_dir: permagent_eval::runner::operator_custom_providers_dir(),
        ..Default::default()
    };
    let harness = SubprocessHarnessRunner;
    let oracle = SubprocessOracleRunner;
    let cost = LedgerCostReader;
    let recipe = SubprocessRecipeSource;
    let deps = Deps {
        harness: &harness,
        oracle: &oracle,
        cost: &cost,
        recipe: &recipe,
    };

    // Shared across every tier: measured spend accumulates for the WHOLE
    // session, not per tier, so `--budget-usd` caps the sweep as a whole.
    let mut budget = match args.budget_usd {
        Some(cap) => BudgetTracker::with_cap(cap),
        None => BudgetTracker::unlimited(),
    };

    let mut reports: Vec<TierReport> = Vec::new();
    for tier in &tiers {
        eprintln!(
            "==> tier {} ({} {}) — {} task(s)",
            tier.name,
            tier.provider,
            tier.model,
            tasks.len()
        );
        let results = run_tier(&tasks, tier, &cfg, &deps, &mut budget);
        for r in &results {
            eprintln!(
                "    {:<6} {:<22} {}",
                match r.oracle {
                    permagent_eval::oracle::OracleOutcome::InfraError => "INFRA",
                    permagent_eval::oracle::OracleOutcome::NotRun => "SKIP",
                    permagent_eval::oracle::OracleOutcome::ProviderRefused => "REFUSED",
                    _ if r.solved => "PASS",
                    _ => "FAIL",
                },
                r.task_id,
                permagent_eval::report::fmt_usd(r.cost.usd)
            );
        }
        reports.push(TierReport {
            tier: tier.name.clone(),
            provider: tier.provider.clone(),
            model: tier.model.clone(),
            pinned_packs: tier.pin_packs,
            results,
        });
        // Print the stop line exactly once, right after the tier in which the
        // cap tripped finishes (it, and every later tier, will have its
        // remaining tasks recorded as not-run above).
        if let Some(msg) = budget.take_stop_message() {
            eprintln!("{msg}");
        }
    }

    // D2 (`docs/orchestrator/CODING_HARNESS_ROLE_GRADUATION_DAG.md` G2): stamp
    // a run identity + timestamp onto the JSON report ONLY — `render_json`
    // itself (report.rs, shared by every format and by its own tests) stays
    // untouched; this is additive envelope metadata `permagent-eval
    // graduate` (D1) reads to avoid needing --provider/--model/
    // --snapshot-date flags on a fresh run.
    let generated_at = chrono::Utc::now();
    let run_id = format!("run-{}", generated_at.format("%Y%m%dT%H%M%SZ"));
    let bin_sha = if args.format == "json" || args.out.is_some() {
        harness_executable_sha256(&cfg.permagent_bin)
    } else {
        None
    };
    let rendered = match args.format.as_str() {
        "json" => {
            let value = stamp_json_envelope(render_json(&reports), &run_id, generated_at);
            let value = stamp_dag_selection_pct(value, overall_dag_selection_pct(&reports));
            let value = stamp_task_order(value, task_order_seed, &task_order);
            let value =
                stamp_session_provenance(value, &cfg.permagent_bin, bin_sha.as_deref(), &reports);
            serde_json::to_string_pretty(&value)?
        }
        "md" => render_markdown(&reports),
        _ => render_text(&reports),
    };
    println!("{rendered}");
    // Lane D2: the report and its qualification record are the run's whole
    // product, so a failed write is retried in the runs dir, then the temp
    // dir, and the exit code stays non-zero only if NO location took it. The
    // gate below still runs first so `--fail-under` is not masked.
    let mut write_failure: Option<anyhow::Error> = None;
    if let Some(path) = &args.out {
        match write_with_fallbacks(
            &report_write_candidates(path, &cfg.runs_root),
            rendered.as_bytes(),
        ) {
            Ok(landed) => eprintln!("report written to {}", landed.display()),
            Err(e) => {
                eprintln!("report NOT written anywhere: {e:#}");
                write_failure = Some(e);
            }
        }

        // X-obs-1: every run that writes a report also writes the sibling
        // qualification record `permagent-eval qualify --record` reads.
        let records = build_qualification_records(
            &tasks_dir,
            &cfg.permagent_bin,
            bin_sha,
            replaying,
            &reports,
        );
        match serde_json::to_vec_pretty(&records)
            .map_err(anyhow::Error::from)
            .and_then(|json| {
                let candidates: Vec<PathBuf> = report_write_candidates(path, &cfg.runs_root)
                    .iter()
                    .map(|c| qualification_sibling_path(c))
                    .collect();
                write_with_fallbacks(&candidates, &json)
            }) {
            Ok(landed) => eprintln!("qualification record written to {}", landed.display()),
            Err(e) => {
                eprintln!("qualification record NOT written anywhere: {e:#}");
                write_failure.get_or_insert(e);
            }
        }
    }

    // Gate the exit code on the pass-rate threshold, if one was given. The report
    // is already printed/written above, so a failure here still leaves the full
    // results for inspection.
    if let Some(threshold) = args.fail_under {
        if let Some((best_pct, want_pct)) = fail_under_violation(&reports, threshold)? {
            bail!("best tier pass-rate {best_pct:.1}% is below --fail-under {want_pct:.1}%");
        }
    }
    if let Some(e) = write_failure {
        return Err(e.context("the run's report could not be written anywhere"));
    }
    Ok(())
}

/// Lane D2: where to try writing a report — the requested `--out`, then the
/// same file name in the runs dir, then in the temp dir (a different volume
/// is the whole point of the last resort).
fn report_write_candidates(out: &Path, runs_root: &Path) -> Vec<PathBuf> {
    let name = out
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_else(|| "permagent-eval-report".into());
    vec![
        out.to_path_buf(),
        runs_root.join(&name),
        std::env::temp_dir().join(&name),
    ]
}

/// Lane D2: write `bytes` to the first of `candidates` that takes them
/// (creating parent directories), logging each failure and where it landed.
/// Errors only when every candidate failed.
fn write_with_fallbacks(candidates: &[PathBuf], bytes: &[u8]) -> Result<PathBuf> {
    let mut last: Option<anyhow::Error> = None;
    for (i, path) in candidates.iter().enumerate() {
        let attempt = (|| -> Result<()> {
            if let Some(parent) = path.parent() {
                if !parent.as_os_str().is_empty() {
                    std::fs::create_dir_all(parent)?;
                }
            }
            std::fs::write(path, bytes)?;
            Ok(())
        })();
        match attempt {
            Ok(()) => {
                if i > 0 {
                    eprintln!(
                        "warning: could not write {}; wrote {} instead",
                        candidates[0].display(),
                        path.display()
                    );
                }
                return Ok(path.clone());
            }
            Err(e) => {
                eprintln!("warning: could not write {}: {e:#}", path.display());
                last = Some(e.context(format!("writing {}", path.display())));
            }
        }
    }
    Err(last.unwrap_or_else(|| anyhow::anyhow!("no location to write to")))
}

fn cmd_knobs() -> Result<()> {
    println!("Harness knobs that can be A/B'd from the environment:\n");
    for k in ab::KNOBS {
        println!("  {}", k.name);
        println!("    {}", k.summary);
        println!("    shipped default: {}", k.shipped_default);
        println!(
            "    A: {}   B: {}",
            render_env_pairs(k.off),
            render_env_pairs(k.on)
        );
        println!();
    }
    println!(
        "Anything not listed can still be compared with `ab --a-env KEY=VALUE --b-env KEY=VALUE`.\n\
         Note: keys read through the config layer parse their value as JSON, so a boolean must be\n\
         spelled `true`/`false` — `1` silently falls back to the default and both arms become the\n\
         same configuration."
    );
    Ok(())
}

fn render_env_pairs(kv: &[(&str, &str)]) -> String {
    kv.iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Resolve the two arms from either a registry knob or the ad-hoc
/// `--a-env`/`--b-env` pairs. Pure over the parsed args so it is unit-tested.
fn resolve_arms(args: &AbArgs) -> Result<(ArmConfig, ArmConfig, Option<&'static Knob>)> {
    if let Some(name) = &args.knob {
        let k = ab::knob(name).with_context(|| {
            format!(
                "unknown knob {name:?}; known knobs are: {}",
                ab::knob_names().join(", ")
            )
        })?;
        let mut a = k.control_arm();
        let mut b = k.treatment_arm();
        a.label = format!("{} ({})", args.baseline, a.label);
        b.label = format!("{} ({})", args.candidate, b.label);
        return Ok((a, b, Some(k)));
    }
    if args.a_env.is_empty() && args.b_env.is_empty() {
        bail!(
            "nothing to compare: pass --knob <name> (see `permagent-eval knobs`) or \
             --a-env/--b-env KEY=VALUE"
        );
    }
    let mut a = ArmConfig::new(args.baseline.clone());
    for kv in &args.a_env {
        a = a.with_env_kv(kv)?;
    }
    let mut b = ArmConfig::new(args.candidate.clone());
    for kv in &args.b_env {
        b = b.with_env_kv(kv)?;
    }
    if a.env == b.env {
        bail!(
            "arm A and arm B have identical environments — this would compare a configuration \
             against itself and report a delta that is pure noise"
        );
    }
    // A variable set on only ONE side is a trap: the other arm silently
    // inherits whatever the operator's shell (or the harness default) happens
    // to be, so the comparison is not controlled.
    let a_keys: Vec<&str> = a.env.iter().map(|(k, _)| k.as_str()).collect();
    let b_keys: Vec<&str> = b.env.iter().map(|(k, _)| k.as_str()).collect();
    for k in a_keys.iter().chain(b_keys.iter()) {
        if !a_keys.contains(k) || !b_keys.contains(k) {
            eprintln!(
                "warning: {k} is set on only one arm; the other arm inherits the ambient \
                 default, so the comparison is not fully controlled. Pin it on both sides."
            );
        }
    }
    Ok((a, b, None))
}

// --- X-obs-1: the qualification record every `run`/`ab` invocation writes
// alongside its own `--out` -------------------------------------------------

/// The sibling qualification-record path for a report/result file: `<out>` +
/// `.qual.json` appended (never a replaced extension), so `report.json`
/// becomes `report.json.qual.json` and `report.md` becomes
/// `report.md.qual.json`.
fn qualification_sibling_path(out: &Path) -> PathBuf {
    let mut name = out.as_os_str().to_os_string();
    name.push(".qual.json");
    PathBuf::from(name)
}

/// The git hash of the most recent commit that touched `tasks_dir` — the
/// "fixture revision" a qualification record pins task evidence to. `None`
/// when `tasks_dir` is not inside a git repository, `git` is not on `PATH`,
/// or the command otherwise fails (a fresh checkout with no commits yet,
/// for instance). Never a fabricated placeholder: an absent revision must
/// read as missing evidence, not as "revision zero".
fn fixture_revision(tasks_dir: &Path) -> Option<String> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(tasks_dir)
        .args(["log", "-1", "--format=%H", "--", "."])
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let sha = String::from_utf8(output.stdout).ok()?.trim().to_string();
    if sha.is_empty() {
        None
    } else {
        Some(sha)
    }
}

/// The harness binary's own `--version` output, trimmed. `None` when the
/// binary cannot be run or prints nothing — never an empty-string default
/// that could be misread as "no version" rather than "unknown".
fn detect_binary_version(bin_path: &str) -> Option<String> {
    let output = std::process::Command::new(bin_path)
        .arg("--version")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Accept only an explicitly labeled source revision from the executable's
/// version response. Arbitrary hashes in binary strings can belong to a
/// dependency or test fixture and are not evidence of this binary's source.
/// Older executables that report only a package version remain unknown.
fn detect_binary_git_sha(bin_path: &str) -> Option<String> {
    source_revision_from_version(&detect_binary_version(bin_path)?)
}

fn source_revision_from_version(version: &str) -> Option<String> {
    static SHA_RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"\bgit[-_]sha[=:]\s*([0-9a-f]{40})\b").expect("valid regex")
    });
    let mut revisions = SHA_RE.captures_iter(version);
    let revision = revisions.next()?.get(1)?.as_str();
    // Conflicting metadata must not silently select whichever label came first.
    if revisions.any(|capture| &capture[1] != revision) {
        return None;
    }
    Some(revision.to_string())
}

/// A short, unique id for one `run`/`ab` invocation's retained qualification
/// record(s), so re-running the same tier/arm never collides in a directory
/// that accumulates records over time.
fn qualification_run_stamp() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

/// Build one [`RunQualificationRecord`] per tier report from a `run`
/// invocation, sharing the one `fixture_revision`/binary provenance lookup
/// across every tier (they all ran the same fixtures against the same
/// binary).
fn build_qualification_records(
    tasks_dir: &Path,
    bin_path: &str,
    executable_sha256: Option<String>,
    cassette_replay: bool,
    reports: &[TierReport],
) -> Vec<RunQualificationRecord> {
    let fixture_revision = fixture_revision(tasks_dir);
    let binary = BinaryProvenance {
        path: bin_path.to_string(),
        version: detect_binary_version(bin_path),
        git_sha: detect_binary_git_sha(bin_path),
        executable_sha256,
    };
    let stamp = qualification_run_stamp();
    reports
        .iter()
        .map(|tr| {
            let mut record = build_run_qualification_record(
                format!("run-{stamp}-{}", tr.tier),
                fixture_revision.clone(),
                binary.clone(),
                tr.provider.clone(),
                tr.model.clone(),
                tr.pinned_packs,
                &tr.results,
            );
            record.cassette_replay = cassette_replay;
            record.capability_verdict = capability_verdict(
                &record,
                &tr.tier,
                &tr.results,
                chrono::Utc::now().date_naive(),
            );
            record
        })
        .collect()
}

/// Reuse graduation's per-run rule; the scorecard owns the trailing streak.
/// Missing smoke/selection measurements stay absent, not failed or graduated.
fn capability_verdict(
    record: &RunQualificationRecord,
    tier: &str,
    results: &[TaskResult],
    today: chrono::NaiveDate,
) -> Option<CapabilityVerdict> {
    use permagent_eval::graduate::{
        build_run_evidence_from_qual_json, compute_role_evidence, run_qualifies,
        DEFAULT_ORCHESTRATE_SMOKE_TASK_ID,
    };

    let mut run = build_run_evidence_from_qual_json(
        record,
        Path::new("retained qualification record"),
        Some(&today.to_string()),
        Some(DEFAULT_ORCHESTRATE_SMOKE_TASK_ID),
    )
    .ok()?;
    // A/B repeats must all pass the smoke, not just its first occurrence.
    let smoke: Vec<_> = results
        .iter()
        .filter(|r| r.task_id == DEFAULT_ORCHESTRATE_SMOKE_TASK_ID)
        .collect();
    run.smoke_passed_this_run = (!smoke.is_empty()).then(|| smoke.iter().all(|r| r.solved));
    run.smoke_passed_this_run?;
    run.dag_selection_pct = permagent_eval::metrics::dag_selection_pct(results);
    run.dag_selection_pct?;
    let role = compute_role_evidence(None, std::slice::from_ref(&run), today).ok()?;
    Some(CapabilityVerdict {
        tier: tier.to_string(),
        graduated: run_qualifies(&run),
        smoke_passed: role.smoke_passed,
        micro_suite_pass_pct: role.micro_suite_pass_pct,
        dag_selection_pct: role.dag_selection_pct,
    })
}

/// Write one or more qualification records as a JSON array to `path`,
/// creating its parent directory if needed (mirrors [`write_ab_result`]).
fn write_qualification_records(path: &Path, records: &[RunQualificationRecord]) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
    }
    let json = serde_json::to_string_pretty(records)?;
    std::fs::write(path, json)
        .with_context(|| format!("writing qualification record to {}", path.display()))
}

/// Default result-file path: stable prefix, unique suffix, under the runs dir.
fn default_ab_out(runs_root: &Path, tier: &str, knob: Option<&Knob>) -> PathBuf {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let knob = knob.map(|k| k.name).unwrap_or("adhoc");
    runs_root.join(format!("ab-{tier}-{knob}-{stamp}.json"))
}

/// `ab` holds the model constant by construction. Two tiers would make the
/// delta a model comparison wearing a harness comparison's clothes.
fn single_tier(tiers: &[Tier]) -> Result<&Tier> {
    match tiers {
        [one] => Ok(one),
        many => bail!(
            "`ab` compares two CONFIGURATIONS at one model tier, but {} tiers were selected \
             ({}). A delta measured across two models measures the models, not the harness — \
             pass exactly one --tier (or one --provider/--model pair).",
            many.len(),
            many.iter()
                .map(|t| t.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// `ab`'s runs directory, defaulting the same way `run`'s does.
fn ab_runs_root(args: &AbArgs) -> PathBuf {
    args.runs_dir
        .clone()
        .unwrap_or_else(|| std::env::temp_dir().join("permagent-eval-runs"))
}

/// The base [`RunConfig`] for an `ab` arm — no arm applied yet. Mirrors
/// `cmd_run`'s own construction, including the relative-`--permagent-bin`
/// resolution fix (a caller-supplied relative path must be resolved against
/// the operator's cwd, since every task changes the child's cwd to its
/// isolated workspace).
fn ab_run_config(args: &AbArgs, spend_governor_env: &[(String, String)]) -> RunConfig {
    RunConfig {
        permagent_bin: resolved_binary(&args.permagent_bin),
        runs_root: ab_runs_root(args),
        keep: args.keep,
        use_keyring: args.use_keyring,
        harness_timeout_secs: args.harness_timeout_secs,
        // Lane D1: `ab` has no flags for it; the same defaults as `run`.
        min_free_local_gib: 12.0,
        disk_wait_secs: 1800,
        disk_poll_secs: 60,
        spend_governor_env: spend_governor_env.to_vec(),
        custom_providers_dir: permagent_eval::runner::operator_custom_providers_dir(),
        ..Default::default()
    }
}

fn cmd_ab(args: AbArgs) -> Result<()> {
    let tiers = args.tiers.resolve()?;
    let tier = single_tier(&tiers)?;
    if args.repeats == 0 {
        bail!("--repeats must be at least 1");
    }

    let tasks_dir = resolve_tasks_dir(&args.tasks_dir);
    let tasks: Vec<Task> =
        select_tasks_in_dir(load_task_set(&tasks_dir)?, &args.tasks, &tasks_dir)?;
    if tasks.is_empty() {
        bail!("no tasks to run in {}", tasks_dir.display());
    }
    let (arm_a, arm_b, knob) = resolve_arms(&args)?;

    let runs_root = ab_runs_root(&args);
    let spend_governor_env = spend_governor_env(args.budget_usd, &runs_root);
    let out_path = args
        .out
        .clone()
        .unwrap_or_else(|| default_ab_out(&runs_root, &tier.name, knob));

    // Say what this will cost in invocations BEFORE anything is launched — an
    // A/B is 2×N×fixtures runs, which is easy to under-estimate by a factor of
    // ten when reaching for `--repeats`.
    let invocations = 2 * args.repeats * tasks.len();
    eprintln!(
        "==> ab @ tier {} ({} {}) — {} fixture(s) × {} repeat(s) × 2 arms = {} harness invocation(s)",
        tier.name,
        tier.provider,
        tier.model,
        tasks.len(),
        args.repeats,
        invocations
    );
    eprintln!("    A: {}  [{}]", arm_a.label, render_arm_env(&arm_a));
    eprintln!("    B: {}  [{}]", arm_b.label, render_arm_env(&arm_b));
    let requirement = permagent_eval::ab::SampleRequirement::compute(
        tasks.len(),
        args.repeats,
        args.repeats * tasks.len(),
    );
    if !requirement.is_met() {
        eprintln!(
            "    NOTE: this sample cannot produce a verdict — {}",
            requirement.what_it_would_take()
        );
    }
    if args.dry_run {
        eprintln!("--dry-run: nothing was executed and nothing was spent.");
        eprintln!("result file would be: {}", out_path.display());
        return Ok(());
    }

    preflight_keys(&tiers, args.allow_missing_keys, args.use_keyring)?;
    if !binary_resolves(&args.permagent_bin) {
        eprintln!(
            "warning: harness binary {:?} not found on PATH — runs will error. \
             Pass --permagent-bin <path> or build/install it first.",
            args.permagent_bin
        );
    }

    let harness = SubprocessHarnessRunner;
    let oracle = SubprocessOracleRunner;
    let cost = LedgerCostReader;
    let recipe = SubprocessRecipeSource;
    let deps = Deps {
        harness: &harness,
        oracle: &oracle,
        cost: &cost,
        recipe: &recipe,
    };
    // One tracker across BOTH arms: `--budget-usd` caps the comparison, not
    // each side of it. A cap that stopped arm B alone would silently produce a
    // lopsided sample, which the honesty guard would then have to catch.
    let mut budget = match args.budget_usd {
        Some(cap) => BudgetTracker::with_cap(cap),
        None => BudgetTracker::unlimited(),
    };

    let mut a_results: Vec<TaskResult> = Vec::new();
    let mut b_results: Vec<TaskResult> = Vec::new();
    // Interleave the arms by repeat rather than running A to completion first:
    // provider latency, rate limits and model-side drift are time-varying, and
    // an A-then-B ordering would charge all of that to arm B.
    for rep in 1..=args.repeats {
        for (label, arm, sink) in [
            (&arm_a.label, &arm_a, &mut a_results),
            (&arm_b.label, &arm_b, &mut b_results),
        ] {
            eprintln!("--> repeat {}/{} · arm {}", rep, args.repeats, label);
            let mut cfg = ab_run_config(&args, &spend_governor_env);
            cfg.arm_env = arm.env.clone();
            cfg.arm_unset = arm.unset.clone();
            let results = run_tier(&tasks, tier, &cfg, &deps, &mut budget);
            for r in &results {
                eprintln!(
                    "    {:<6} {:<22} {}",
                    match r.oracle {
                        permagent_eval::oracle::OracleOutcome::InfraError => "INFRA",
                        permagent_eval::oracle::OracleOutcome::NotRun => "SKIP",
                        permagent_eval::oracle::OracleOutcome::ProviderRefused => "REFUSED",
                        _ if r.solved => "PASS",
                        _ => "FAIL",
                    },
                    r.task_id,
                    permagent_eval::report::fmt_usd(r.cost.usd)
                );
            }
            sink.extend(results);
        }
        if let Some(msg) = budget.take_stop_message() {
            eprintln!("{msg}");
        }
    }

    let report = AbReport::build(
        tier,
        knob,
        args.repeats,
        tasks.len(),
        &arm_a,
        &a_results,
        &arm_b,
        &b_results,
    );
    write_ab_result(&out_path, &report)?;
    println!("{}", ab::render_markdown(&report));
    println!("result file: {}", out_path.display());

    // X-obs-1: one qualification record per arm, sibling to the result file.
    let qual_path = qualification_sibling_path(&out_path);
    let bin_path = resolved_binary(&args.permagent_bin);
    let fixture_revision = fixture_revision(&tasks_dir);
    let binary = BinaryProvenance {
        path: bin_path.clone(),
        version: detect_binary_version(&bin_path),
        git_sha: detect_binary_git_sha(&bin_path),
        executable_sha256: harness_executable_sha256(&bin_path),
    };
    let stamp = qualification_run_stamp();
    let mut records = vec![
        build_run_qualification_record(
            format!("ab-{stamp}-{}", arm_a.label),
            fixture_revision.clone(),
            binary.clone(),
            tier.provider.clone(),
            tier.model.clone(),
            tier.pin_packs,
            &a_results,
        ),
        build_run_qualification_record(
            format!("ab-{stamp}-{}", arm_b.label),
            fixture_revision,
            binary,
            tier.provider.clone(),
            tier.model.clone(),
            tier.pin_packs,
            &b_results,
        ),
    ];
    for (record, results) in records.iter_mut().zip([&a_results, &b_results]) {
        record.capability_verdict =
            capability_verdict(record, &tier.name, results, chrono::Utc::now().date_naive());
    }
    records[1].token_verdict = build_token_verdict(&report, &records[0], &records[1]);
    write_qualification_records(&qual_path, &records)?;
    println!("qualification record: {}", qual_path.display());

    if args.require_conclusive && !report.verdict.is_conclusive() {
        bail!(
            "--require-conclusive: the run earned no verdict. {}",
            report.requirement.what_it_would_take()
        );
    }
    Ok(())
}

fn render_arm_env(arm: &ArmConfig) -> String {
    if arm.is_empty() {
        return "no overrides".to_string();
    }
    let mut parts: Vec<String> = arm.unset.iter().map(|n| format!("-{n}")).collect();
    parts.extend(arm.env.iter().map(|(k, v)| format!("{k}={v}")));
    parts.join(" ")
}

fn write_ab_result(path: &Path, report: &AbReport) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
    }
    let json = serde_json::to_string_pretty(report)?;
    std::fs::write(path, json).with_context(|| format!("writing result to {}", path.display()))
}

/// Pick the requested scenarios, erroring on an id that does not exist rather
/// than silently running a smaller suite than the operator asked for.
fn select_scenarios(wanted: &[String]) -> Result<Vec<tier0::Tier0Scenario>> {
    let all = tier0::scenarios();
    if wanted.is_empty() {
        return Ok(all);
    }
    let known: Vec<&str> = all.iter().map(|s| s.id).collect();
    let mut out = Vec::new();
    for id in wanted {
        let s = all.iter().find(|s| s.id == id).with_context(|| {
            format!(
                "unknown tier-0 scenario {id:?}; known scenarios are: {}",
                known.join(", ")
            )
        })?;
        out.push(s.clone());
    }
    Ok(out)
}

fn cmd_tier0(args: Tier0Args) -> Result<()> {
    let selected = select_scenarios(&args.scenarios)?;
    if args.list {
        println!("Tier 0 scenarios ($0 — a scripted model on loopback, no provider contacted):\n");
        for s in &selected {
            println!("  {}", s.id);
            println!("    {}", s.measures);
            if !s.env.is_empty() {
                println!("    env: {}", render_env_pairs(s.env));
            }
            println!();
        }
        return Ok(());
    }

    let work_root = args
        .work_dir
        .clone()
        .unwrap_or_else(|| std::env::temp_dir().join("permagent-eval-tier0"));
    if !binary_resolves(&args.permagent_bin) {
        eprintln!(
            "warning: harness binary {:?} not found on PATH — every scenario will error. \
             Pass --permagent-bin <path> or build it first.",
            args.permagent_bin
        );
    }
    eprintln!(
        "==> tier0 — {} scenario(s) against a scripted stub model; nothing is spent",
        selected.len()
    );

    let report = tier0::run_all(&selected, &args.permagent_bin, &work_root)?;
    println!("{}", tier0::render_markdown(&report));
    if let Some(path) = &args.out {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        std::fs::write(path, serde_json::to_string_pretty(&report)?)
            .with_context(|| format!("writing {}", path.display()))?;
        println!("result file: {}", path.display());
    }
    eprintln!("scratch kept under {}", work_root.display());

    if args.fail_on_regression && !report.all_passed() {
        let failed: Vec<&str> = report
            .scenarios
            .iter()
            .filter(|s| !s.passed)
            .map(|s| s.id.as_str())
            .collect();
        bail!("tier-0 scenario(s) failed: {}", failed.join(", "));
    }
    Ok(())
}

fn cmd_report(args: ReportArgs) -> Result<()> {
    let text = std::fs::read_to_string(&args.file)
        .with_context(|| format!("reading {}", args.file.display()))?;
    let report: AbReport = serde_json::from_str(&text).with_context(|| {
        format!(
            "{} is not a `{}` result file",
            args.file.display(),
            permagent_eval::ab::AB_SCHEMA
        )
    })?;
    if report.schema != permagent_eval::ab::AB_SCHEMA {
        bail!(
            "{} declares schema {:?}, but this build reads {:?}",
            args.file.display(),
            report.schema,
            permagent_eval::ab::AB_SCHEMA
        );
    }
    match args.format.as_str() {
        "json" => println!("{}", serde_json::to_string_pretty(&report)?),
        _ => println!("{}", ab::render_markdown(&report)),
    }
    Ok(())
}

// --- K16: re-grade pre-K15 `errored: provider unavailable` verdicts from an
// existing --record's already-paid-for run directories --------------------

/// Find one task's run directory under `runs_dir`, matching
/// `crate::runner::run_task`'s own `"{tier}-{task_id}-{nanos}-{n}"` naming
/// (`run_dir = cfg.runs_root.join(format!("{}-{}-{}", tier.name,
/// task.spec.id, unique_stamp()))`, where `unique_stamp()` is
/// `"{nanos}-{n}"`). Matched by EXACT prefix equality after stripping the
/// trailing `-<nanos>-<n>` — a plain substring/suffix check would
/// mismatch when one task id is itself a suffix of another (e.g. a
/// `...-roadmap` task against a `...-skips-roadmap` one). "Newest" (Lane K16
/// brief) is the directory with the largest embedded nanosecond timestamp,
/// so a re-run of the same task under the same `--runs-dir` always wins over
/// an older attempt.
fn find_run_dir(runs_dir: &Path, tier_name: &str, task_id: &str) -> Result<Option<PathBuf>> {
    static RUN_DIR_RE: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"^(.+)-(\d+)-(\d+)$").expect("valid regex"));
    let wanted = format!("{tier_name}-{task_id}");
    let entries = match fs::read_dir(runs_dir) {
        Ok(entries) => entries,
        Err(_) => return Ok(None),
    };
    let mut best: Option<(u128, PathBuf)> = None;
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some(caps) = RUN_DIR_RE.captures(name) else {
            continue;
        };
        if &caps[1] != wanted.as_str() {
            continue;
        }
        let nanos: u128 = caps[2].parse().unwrap_or(0);
        if best.as_ref().is_none_or(|(n, _)| nanos > *n) {
            best = Some((nanos, entry.path()));
        }
    }
    Ok(best.map(|(_, path)| path))
}

/// K15's own rule (`crate::provider_unavailable::classify_in_run`), applied
/// to one task's run directory: `<run_dir>/logs/harness.log` (missing is not
/// an error — an empty log, like `runner::run_task`'s own
/// `unwrap_or_default()`) plus every `<run_dir>/data/logs/llm_request.*
/// .jsonl`.
fn regrade_classify(run_dir: &Path, tier_provider: &str) -> provider_unavailable::Classification {
    let harness_log_text =
        fs::read_to_string(run_dir.join("logs").join("harness.log")).unwrap_or_default();
    let data_root = run_dir.join("data");
    provider_unavailable::classify_in_run(tier_provider, &harness_log_text, &data_root)
}

/// `permagent-eval regrade`: for a `--record` report JSON's `--tier` entry,
/// re-grade every `oracle: "errored"` task whose run directory (under
/// `--runs-dir`) shows, under K15's `classify_in_run`, that its
/// provider-unavailable evidence does NOT name the tier's own provider and
/// is not a terminal exit — i.e. K15 would never have forced it to
/// `errored` in the first place. Such a task is re-graded from its own
/// `oracle_exit` (`0` -> `pass`, anything else -> `fail`), `solved` is set to
/// match, `note` is cleared, `signals.provider_unavailable_ignored` is set
/// from the classification's ignored-marker count, and a `regraded: {rule:
/// "K15", from: "errored"}` marker is appended so a report reader can see
/// this task's grade was derived, not originally measured. A task whose
/// evidence DOES name the tier's provider (or is terminal) is left
/// `errored`, unchanged — K15 would still force it today.
///
/// Never touches `--record` (or its `--runs-dir` evidence): the regraded
/// record — with its tier's `summary.solved`/`pass_rate`/
/// `dollars_per_solved` recomputed from the new verdicts (`total_cost_usd`
/// and every other cost figure are left exactly as measured; nothing here
/// re-derives spend) — is written to `--out`. When `<record>.qual.json`
/// exists (the sidecar every `run` invocation already writes alongside its
/// own `--out`, via `write_qualification_records` — reused here verbatim,
/// "the same serializer"), the matching provider's
/// `TaskQualificationEvidence` entries are patched the same way (`result`,
/// `errored`, `provider_error`) and the whole array is written to
/// `<out>.qual.json`, so `qualify --record <out>.qual.json` reads the
/// regraded verdicts.
fn cmd_regrade(args: RegradeArgs) -> Result<()> {
    let raw = fs::read_to_string(&args.record)
        .with_context(|| format!("reading record {}", args.record.display()))?;
    let mut value: serde_json::Value = serde_json::from_str(&raw)
        .with_context(|| format!("parsing record {}", args.record.display()))?;

    let tiers = value
        .get_mut("tiers")
        .and_then(|v| v.as_array_mut())
        .ok_or_else(|| anyhow::anyhow!("{} has no `tiers` array", args.record.display()))?;

    let mut matched_tier = false;
    let mut tier_provider = String::new();
    let mut examined = 0usize;
    let mut promoted_pass = 0usize;
    let mut promoted_fail = 0usize;
    let mut kept_errored = 0usize;
    // Every task actually regraded here (never one left `errored`), keyed by
    // task id — reused for the `.qual.json` pass below so the SAME verdict
    // is applied there without re-running `classify_in_run`'s file scan.
    let mut regrades: std::collections::HashMap<String, (&'static str, usize)> =
        std::collections::HashMap::new();

    for tier_value in tiers.iter_mut() {
        if tier_value.get("tier").and_then(|v| v.as_str()) != Some(args.tier.as_str()) {
            continue;
        }
        matched_tier = true;
        tier_provider = tier_value
            .get("provider")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("tier {:?} entry has no `provider`", args.tier))?
            .to_string();

        let tasks = tier_value
            .get_mut("tasks")
            .and_then(|v| v.as_array_mut())
            .ok_or_else(|| anyhow::anyhow!("tier {:?} entry has no `tasks` array", args.tier))?;

        for task in tasks.iter_mut() {
            if task.get("oracle").and_then(|v| v.as_str()) != Some("errored") {
                continue;
            }
            examined += 1;
            // A judge failure or timeout produced no task verdict. Regrading
            // provider availability must not turn missing evidence into a fail.
            let category = task.get("category").and_then(|v| v.as_str()).unwrap_or("");
            let oracle_exit = task
                .get("oracle_exit")
                .and_then(|v| v.as_i64())
                .and_then(|exit| i32::try_from(exit).ok());
            if task.get("oracle_timed_out").and_then(|v| v.as_bool()) == Some(true)
                || oracle_exit.is_none()
                || permagent_eval::swebench::is_judge_infra_exit(category, oracle_exit)
            {
                kept_errored += 1;
                continue;
            }
            let task_id = task
                .get("task_id")
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow::anyhow!("task in {:?} is missing task_id", args.tier))?
                .to_string();
            let Some(run_dir) = find_run_dir(&args.runs_dir, &args.tier, &task_id)? else {
                eprintln!(
                    "warning: no run dir for task {task_id:?} under {} — leaving errored",
                    args.runs_dir.display()
                );
                kept_errored += 1;
                continue;
            };
            let classification = regrade_classify(&run_dir, &tier_provider);
            if classification.unavailable {
                kept_errored += 1;
                continue;
            }
            let oracle_exit = task.get("oracle_exit").and_then(|v| v.as_i64());
            let new_oracle = if oracle_exit == Some(0) {
                "pass"
            } else {
                "fail"
            };
            if new_oracle == "pass" {
                promoted_pass += 1;
            } else {
                promoted_fail += 1;
            }
            regrades.insert(task_id.clone(), (new_oracle, classification.ignored_count));
            let obj = task
                .as_object_mut()
                .ok_or_else(|| anyhow::anyhow!("task {task_id:?} is not a JSON object"))?;
            obj.insert("oracle".to_string(), serde_json::json!(new_oracle));
            obj.insert(
                "solved".to_string(),
                serde_json::json!(new_oracle == "pass"),
            );
            obj.insert("note".to_string(), serde_json::Value::Null);
            if let Some(signals) = obj.get_mut("signals").and_then(|v| v.as_object_mut()) {
                signals.insert(
                    "provider_unavailable_ignored".to_string(),
                    serde_json::json!(classification.ignored_count),
                );
            }
            obj.insert(
                "regraded".to_string(),
                serde_json::json!({ "rule": "K15", "from": "errored" }),
            );
        }

        // Recompute only what depends on the new verdicts. `total_cost_usd`
        // (and every other cost figure) is left exactly as measured — K16
        // re-grades PAST verdicts from evidence already on disk, it never
        // re-derives spend.
        let solved = tasks
            .iter()
            .filter(|t| t.get("solved").and_then(|v| v.as_bool()) == Some(true))
            .count();
        let attempted = tasks
            .iter()
            .filter(|t| t.get("oracle").and_then(|v| v.as_str()) != Some("not_run"))
            .count();
        let pass_rate = if attempted == 0 {
            0.0
        } else {
            solved as f64 / attempted as f64
        };
        if let Some(summary) = tier_value
            .get_mut("summary")
            .and_then(|v| v.as_object_mut())
        {
            summary.insert("solved".to_string(), serde_json::json!(solved));
            summary.insert("pass_rate".to_string(), serde_json::json!(pass_rate));
            let total_cost_usd = summary.get("total_cost_usd").and_then(|v| v.as_f64());
            let dollars_per_solved = if solved == 0 {
                None
            } else {
                total_cost_usd.map(|t| t / solved as f64)
            };
            summary.insert(
                "dollars_per_solved".to_string(),
                dollars_per_solved.map_or(serde_json::Value::Null, |v| serde_json::json!(v)),
            );
        }
    }

    if !matched_tier {
        bail!(
            "no tier named {:?} found in {} (see `tiers[].tier`)",
            args.tier,
            args.record.display()
        );
    }
    if args.out == args.record {
        bail!("--out must not be the same path as --record");
    }

    if let Some(parent) = args.out.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
        }
    }
    fs::write(&args.out, serde_json::to_string_pretty(&value)?)
        .with_context(|| format!("writing regraded record to {}", args.out.display()))?;

    // Companion .qual.json: patch the SAME result/errored/provider_error
    // fields on the sidecar `run` already wrote next to --record (never
    // rebuilt from scratch — it carries provenance/signal fields, e.g.
    // `harness_overhead`/`landed_goals`/`dag_enforcement`, that the report
    // JSON `--record` never serializes at all).
    let input_qual_path = qualification_sibling_path(&args.record);
    let qual_out_path = if input_qual_path.is_file() {
        let mut records = read_qualification_records(&input_qual_path)?;
        for record in records.iter_mut().filter(|r| r.provider == tier_provider) {
            for task in record.tasks.iter_mut() {
                if !task.errored {
                    continue;
                }
                let Some((new_oracle, _ignored_count)) = regrades.get(task.task_id.as_str()) else {
                    continue;
                };
                task.result = (*new_oracle).to_string();
                task.errored = false;
                task.provider_error = None;
            }
            record.provider_unavailable = record.tasks.iter().any(|t| t.provider_error.is_some());
        }
        let out_qual_path = qualification_sibling_path(&args.out);
        write_qualification_records(&out_qual_path, &records)?;
        Some(out_qual_path)
    } else {
        None
    };

    eprintln!(
        "regrade[{}]: {examined} errored task(s) examined -> {promoted_pass} promoted to pass, \
         {promoted_fail} promoted to fail, {kept_errored} left errored; wrote {}{}",
        args.tier,
        args.out.display(),
        qual_out_path
            .map(|p| format!(", {}", p.display()))
            .unwrap_or_default()
    );
    Ok(())
}

/// Decide whether a `--fail-under PERCENT` threshold is violated. Returns
/// `Ok(Some((best_pct, threshold_pct)))` when the best tier's pass-rate is below
/// the threshold (the caller should fail), `Ok(None)` when the bar is met, and
/// `Err` when the threshold is out of the `[0, 100]` range. Pure over the
/// reports so it is unit-tested without running anything.
fn fail_under_violation(reports: &[TierReport], threshold_pct: f64) -> Result<Option<(f64, f64)>> {
    if !(0.0..=100.0).contains(&threshold_pct) {
        bail!("--fail-under must be a percentage in [0, 100], got {threshold_pct}");
    }
    let best_pct = reports
        .iter()
        .map(|r| r.aggregate().pass_rate * 100.0)
        .fold(0.0_f64, f64::max);
    if best_pct + f64::EPSILON < threshold_pct {
        Ok(Some((best_pct, threshold_pct)))
    } else {
        Ok(None)
    }
}

/// Error (unless allowed) when a selected tier needs an API key that is not set.
/// A set-but-empty (or whitespace-only) value counts as missing — it would only
/// send an empty credential and fail deeper in the harness.
fn preflight_keys(tiers: &[Tier], allow_missing: bool, use_keyring: bool) -> Result<()> {
    // With `--use-keyring` the CHILD reads secrets from the OS keychain, so this
    // process's environment is not where the credential lives and its absence
    // proves nothing. Erroring on it forced `--allow-missing-keys` on every
    // keychain-only provider, which then also silenced the case this check
    // exists for: a genuinely absent key, which otherwise fails 68 times in a
    // row instead of once up front.
    preflight_keys_with(tiers, allow_missing || use_keyring, |k| {
        std::env::var(k).ok()
    })
}

/// Testable core of [`preflight_keys`]: `lookup` supplies each env var's value so
/// the empty-key policy can be exercised without mutating the process
/// environment.
fn preflight_keys_with(
    tiers: &[Tier],
    allow_missing: bool,
    lookup: impl Fn(&str) -> Option<String>,
) -> Result<()> {
    for tier in tiers {
        let Some(key) = &tier.required_key_env else {
            continue;
        };
        let present = lookup(key).is_some_and(|v| !v.trim().is_empty());
        if present {
            continue;
        }
        if allow_missing {
            eprintln!(
                "note: tier {} declares {}, which is not in this process's environment. \
                 The child reads the OS keychain, so this is expected for a keychain-only \
                 provider — but if the credential is missing there too, every run will fail.",
                tier.name, key
            );
        } else {
            bail!(
                "tier {} needs environment variable {} (set it, or pass --allow-missing-keys)",
                tier.name,
                key
            );
        }
    }
    Ok(())
}

/// Best-effort check that the harness binary resolves (path exists, or a bare
/// name is found on PATH) — a no-spawn preflight.
fn binary_resolves(bin: &str) -> bool {
    let p = Path::new(bin);
    if p.components().count() > 1 || p.is_absolute() {
        return p.exists();
    }
    let Some(paths) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&paths).any(|dir| dir.join(bin).exists())
}

/// Hash the same executable used by the harness. Bare commands are resolved
/// via PATH on Unix, never by silently hashing a namesake in the current
/// directory. Relative PATH entries can resolve differently in each task.
fn harness_executable_sha256(bin: &str) -> Option<String> {
    use permagent_eval::provenance::bin_sha256_best_effort;
    if Path::new(bin).is_absolute() {
        return bin_sha256_best_effort(bin);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for dir in std::env::split_paths(&std::env::var_os("PATH")?) {
            if !dir.is_absolute() {
                return None;
            }
            let path = dir.join(bin);
            if path
                .metadata()
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            {
                return bin_sha256_best_effort(path.to_str()?);
            }
        }
    }
    None
}

fn resolved_binary(bin: &str) -> String {
    let path = Path::new(bin);
    if path.is_absolute() || path.components().count() <= 1 {
        return bin.to_string();
    }
    std::fs::canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

#[cfg(test)]
mod critic_keyring_env_tests {
    use super::apply_critic_keyring_env;
    use std::ffi::OsStr;

    fn env_of(cmd: &std::process::Command, key: &str) -> Option<Option<String>> {
        cmd.get_envs()
            .find(|(k, _)| *k == OsStr::new(key))
            .map(|(_, v)| v.map(|v| v.to_string_lossy().into_owned()))
    }

    #[test]
    fn use_keyring_opts_the_critic_child_into_the_read_only_live_service() {
        let mut cmd = std::process::Command::new("true");
        apply_critic_keyring_env(&mut cmd, true);
        assert_eq!(
            env_of(&cmd, "PERMAGENT_KEYRING_SERVICE"),
            Some(Some("permagent".to_string()))
        );
        // Removed (explicitly unset), not set to a value.
        assert_eq!(env_of(&cmd, "PERMAGENT_DISABLE_KEYRING"), Some(None));
    }

    #[test]
    fn without_use_keyring_the_critic_child_has_no_keychain_at_all() {
        let mut cmd = std::process::Command::new("true");
        apply_critic_keyring_env(&mut cmd, false);
        assert_eq!(
            env_of(&cmd, "PERMAGENT_DISABLE_KEYRING"),
            Some(Some("1".to_string()))
        );
        assert_eq!(env_of(&cmd, "PERMAGENT_KEYRING_SERVICE"), None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use permagent_eval::cost::CostReading;
    use permagent_eval::oracle::OracleOutcome;

    #[test]
    fn source_revision_requires_explicit_unambiguous_version_metadata() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(source_revision_from_version("permagent 1.31.0"), None);
        assert_eq!(
            source_revision_from_version(&format!("permagent 1.31.0 {sha}")),
            None
        );
        assert_eq!(
            source_revision_from_version(&format!("permagent 1.31.0 (git-sha: {sha})")),
            Some(sha.into())
        );
        assert_eq!(
            source_revision_from_version(&format!("git_sha={sha}")),
            Some(sha.into())
        );
        assert_eq!(
            source_revision_from_version(&format!("git_sha={sha}0")),
            None
        );
        assert_eq!(source_revision_from_version("git_sha=01234567"), None);
        assert_eq!(
            source_revision_from_version(&format!(
                "git_sha={sha} git_sha=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            )),
            None
        );
    }

    #[cfg(unix)]
    #[test]
    fn binary_revision_ignores_hashes_embedded_outside_the_version_response() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let binary = tmp.path().join("harness");
        std::fs::write(
            &binary,
            "#!/bin/sh\n# dependency commit 1317252dfe8824fd9cfee125d2aaa94004db2f3b\nprintf 'permagent 1.31.0\\n'\n",
        ).unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(detect_binary_git_sha(binary.to_str().unwrap()), None);
    }

    #[test]
    fn graduate_qualification_retains_executable_digest_and_replay_status() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("harness");
        std::fs::write(&file, "abc").unwrap();
        let bin = file.to_str().unwrap();
        let digest = harness_executable_sha256(bin);
        assert_eq!(
            digest.as_deref(),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );
        let records = build_qualification_records(
            dir.path(),
            bin,
            digest.clone(),
            true,
            &[tier_report("baseline", 1, 1)],
        );
        assert_eq!(records[0].binary.executable_sha256, digest);
        assert!(records[0].binary.git_sha.is_none());
        assert!(records[0].cassette_replay);
    }

    #[test]
    fn relative_binary_paths_are_resolved_before_scratch_cwd_changes() {
        let cwd = std::env::current_dir().unwrap();
        let resolved = resolved_binary("./Cargo.toml");
        assert_eq!(Path::new(&resolved), cwd.join("Cargo.toml"));
        assert_eq!(resolved_binary("permagent"), "permagent");
    }

    fn tier_report(name: &str, solved: usize, total: usize) -> TierReport {
        let results = (0..total)
            .map(|i| {
                let o = if i < solved {
                    OracleOutcome::Pass
                } else {
                    OracleOutcome::Fail
                };
                TaskResult::new(
                    format!("t{i}"),
                    "classic",
                    o,
                    CostReading::known(0.0, false, 1),
                )
            })
            .collect();
        TierReport {
            tier: name.to_string(),
            provider: "p".to_string(),
            model: "m".to_string(),
            pinned_packs: true,
            results,
        }
    }

    /// Regression: `--use-keyring` means the CHILD reads the OS keychain, so this
    /// process's environment is not where the credential lives. Erroring on its
    /// absence forced `--allow-missing-keys` onto every keychain-only provider,
    /// which then also silenced the genuinely-missing case this check exists for
    /// — turning one clear failure up front into 68 identical failures.
    #[test]
    fn preflight_accepts_a_keychain_only_provider_but_still_catches_a_truly_absent_key() {
        let tiers = vec![Tier::builtin("dschat").expect("dschat is a built-in tier")];
        let absent = |_: &str| None;

        // Without the keyring the absence is decisive: fail once, up front.
        assert!(preflight_keys_with(&tiers, false, absent).is_err());

        // The keyring makes the environment non-authoritative, so this proceeds
        // and the child resolves the credential itself.
        assert!(preflight_keys_with(&tiers, true, absent).is_ok());
    }

    // --- Nit 1: preflight rejects a set-but-empty key -----------------------

    #[test]
    fn preflight_treats_empty_key_as_missing() {
        let tiers = vec![Tier::builtin("frontier").unwrap()]; // needs ANTHROPIC_API_KEY
                                                              // Set-but-empty must be rejected (the bug: `var(key).is_ok()` accepted it).
        assert!(preflight_keys_with(&tiers, false, |_| Some(String::new())).is_err());
        // Whitespace-only likewise.
        assert!(preflight_keys_with(&tiers, false, |_| Some("   ".to_string())).is_err());
        // A real value passes.
        assert!(preflight_keys_with(&tiers, false, |_| Some("sk-abc".to_string())).is_ok());
        // Absent + allow_missing => a warning, not an error.
        assert!(preflight_keys_with(&tiers, true, |_| None).is_ok());
    }

    #[test]
    fn preflight_skips_keyless_tiers() {
        let tiers = vec![Tier::builtin("local").unwrap()]; // no required key
        assert!(preflight_keys_with(&tiers, false, |_| None).is_ok());
    }

    // --- Nit 2: --fail-under gates the exit code ----------------------------

    #[test]
    fn fail_under_uses_the_best_tier_and_respects_the_threshold() {
        let reports = vec![tier_report("local", 2, 4), tier_report("frontier", 3, 4)];
        // Best is 75%. A bar of 80% is violated…
        let v = fail_under_violation(&reports, 80.0).unwrap().unwrap();
        assert!((v.0 - 75.0).abs() < 1e-9 && (v.1 - 80.0).abs() < 1e-9);
        // …a bar of 75% is met exactly (no violation)…
        assert!(fail_under_violation(&reports, 75.0).unwrap().is_none());
        // …and a bar of 50% is comfortably met.
        assert!(fail_under_violation(&reports, 50.0).unwrap().is_none());
    }

    #[test]
    fn fail_under_rejects_out_of_range_thresholds() {
        let reports = vec![tier_report("local", 1, 1)];
        assert!(fail_under_violation(&reports, -1.0).is_err());
        assert!(fail_under_violation(&reports, 101.0).is_err());
        assert!(fail_under_violation(&reports, 100.0).unwrap().is_none());
    }

    // --- Nit 3: duplicate --tier is de-duplicated ---------------------------

    #[test]
    fn resolve_dedupes_repeated_tiers_preserving_order() {
        let sel = TierSelection {
            tiers: vec![
                "frontier".to_string(),
                "local".to_string(),
                "frontier".to_string(),
            ],
            provider: None,
            model: None,
            native_routing: false,
            escalation_worker_provider: None,
            escalation_worker_model: None,
        };
        let resolved = sel.resolve().unwrap();
        let names: Vec<&str> = resolved.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, vec!["frontier", "local"]);
    }

    #[test]
    fn resolve_applies_native_routing_to_all_tiers() {
        let sel = TierSelection {
            tiers: vec!["local".to_string(), "frontier".to_string()],
            provider: None,
            model: None,
            native_routing: true,
            escalation_worker_provider: None,
            escalation_worker_model: None,
        };
        let resolved = sel.resolve().unwrap();
        assert!(resolved.iter().all(|t| !t.pin_packs));
    }

    /// AR1: the escalation worker comes from the flags, else the environment;
    /// neither is off; one half is an error.
    #[test]
    fn ar_escalation_worker_resolves_from_flags_then_env_and_refuses_a_half_pair() {
        assert_eq!(
            resolve_escalation_worker(None, None, None, None).unwrap(),
            None
        );
        assert_eq!(
            resolve_escalation_worker(Some("fp"), Some("fm"), None, None).unwrap(),
            Some(("fp".to_string(), "fm".to_string()))
        );
        assert_eq!(
            resolve_escalation_worker(None, None, Some("ep".into()), Some(" em ".into())).unwrap(),
            Some(("ep".to_string(), "em".to_string()))
        );
        assert_eq!(
            resolve_escalation_worker(Some("fp"), None, None, Some("em".into())).unwrap(),
            Some(("fp".to_string(), "em".to_string())),
            "a flag and an env value may complete each other"
        );
        assert!(resolve_escalation_worker(Some("fp"), None, None, None).is_err());
        assert!(resolve_escalation_worker(None, None, None, Some("em".into())).is_err());
        assert_eq!(
            resolve_escalation_worker(Some(" "), Some(" "), None, None).unwrap(),
            None
        );

        let sel = TierSelection {
            tiers: vec!["dschat".to_string()],
            provider: None,
            model: None,
            native_routing: false,
            escalation_worker_provider: Some("fp".to_string()),
            escalation_worker_model: Some("fm".to_string()),
        };
        let resolved = sel.resolve().unwrap();
        assert_eq!(
            resolved[0].escalation_worker_provider.as_deref(),
            Some("fp")
        );
        assert_eq!(resolved[0].escalation_worker_model.as_deref(), Some("fm"));
    }

    // --- --use-keyring / --budget-usd parse and default correctly ----------

    #[test]
    fn use_keyring_and_budget_usd_default_off() {
        let cli = Cli::try_parse_from(["permagent-eval", "run", "--tier", "local"]).unwrap();
        let Command::Run(args) = cli.command else {
            panic!("expected Run");
        };
        assert!(!args.use_keyring);
        assert_eq!(args.budget_usd, None);
    }

    #[test]
    fn use_keyring_and_budget_usd_parse_on_run() {
        let cli = Cli::try_parse_from([
            "permagent-eval",
            "run",
            "--tier",
            "local",
            "--use-keyring",
            "--budget-usd",
            "12.50",
        ])
        .unwrap();
        let Command::Run(args) = cli.command else {
            panic!("expected Run");
        };
        assert!(args.use_keyring);
        assert_eq!(args.budget_usd, Some(12.50));
    }

    // --- Lane R1: `--cassette`/`--cassette-mode` parse, default, and wire
    // into `RunConfig.arm_env` exactly like an A/B arm knob -------------

    /// Lane N: `--best-of` parses (1 or 2 only), defaults off, and becomes
    /// `PERMAGENT_BEST_OF` through the arm env; absent, the env stays empty.
    #[test]
    fn n1_best_of_flag_becomes_the_best_of_env_var() {
        let parse = |extra: &[&str]| {
            let mut argv = vec!["permagent-eval", "run", "--tier", "local"];
            argv.extend_from_slice(extra);
            Cli::try_parse_from(argv)
        };
        let Command::Run(args) = parse(&[]).unwrap().command else {
            panic!("expected Run");
        };
        assert_eq!(args.best_of, None);
        assert!(best_of_arm_env(args.best_of).is_empty());
        let Command::Run(args) = parse(&["--best-of", "2"]).unwrap().command else {
            panic!("expected Run");
        };
        assert_eq!(args.best_of, Some(2));
        assert_eq!(
            best_of_arm_env(args.best_of),
            vec![("PERMAGENT_BEST_OF".to_string(), "2".to_string())]
        );
        assert!(parse(&["--best-of", "3"]).is_err());
        assert!(parse(&["--best-of", "0"]).is_err());
    }

    #[test]
    fn cassette_defaults_off_and_replay_mode() {
        let cli = Cli::try_parse_from(["permagent-eval", "run", "--tier", "local"]).unwrap();
        let Command::Run(args) = cli.command else {
            panic!("expected Run");
        };
        assert_eq!(args.cassette, None);
        assert_eq!(args.cassette_mode, "replay");
    }

    #[test]
    fn cassette_flag_parses_dir_and_mode() {
        let cli = Cli::try_parse_from([
            "permagent-eval",
            "run",
            "--tier",
            "local",
            "--cassette",
            "/tmp/my-cassette",
            "--cassette-mode",
            "record",
        ])
        .unwrap();
        let Command::Run(args) = cli.command else {
            panic!("expected Run");
        };
        assert_eq!(args.cassette, Some(PathBuf::from("/tmp/my-cassette")));
        assert_eq!(args.cassette_mode, "record");
    }

    #[test]
    fn cassette_mode_rejects_unknown_value() {
        let result = Cli::try_parse_from([
            "permagent-eval",
            "run",
            "--tier",
            "local",
            "--cassette",
            "/tmp/x",
            "--cassette-mode",
            "playback",
        ]);
        assert!(
            result.is_err(),
            "an unknown cassette mode must be rejected at parse time"
        );
    }

    #[test]
    fn cassette_arg_becomes_the_provider_cassette_env_var() {
        // Pins the exact seam `cmd_run` uses -- `RunConfig.arm_env`, applied
        // LAST over both the invocation's own defaults and the inherited
        // environment (runner.rs: "The arm's knobs go on LAST so they
        // outrank the invocation's own defaults... as well as the inherited
        // environment"). This is the same seam an A/B arm's `--a-env`/
        // `--b-env` already rides, so `--cassette` needs no new plumbing in
        // `runner.rs`/`invocation.rs`.
        assert_eq!(
            cassette_arm_env(Some(Path::new("/tmp/fx03-cassette")), "replay"),
            vec![(
                "PERMAGENT_PROVIDER_CASSETTE".to_string(),
                "replay:/tmp/fx03-cassette".to_string()
            )]
        );
        assert_eq!(
            cassette_arm_env(Some(Path::new("/tmp/fx03-cassette")), "record"),
            vec![(
                "PERMAGENT_PROVIDER_CASSETTE".to_string(),
                "record:/tmp/fx03-cassette".to_string()
            )]
        );
    }

    /// No `--cassette` must leave the arm environment EMPTY, so an ordinary
    /// run is byte-for-byte what it was before this lane — the same "unset
    /// means never reached" discipline the provider side keeps.
    #[test]
    fn no_cassette_arg_leaves_the_arm_environment_untouched() {
        assert!(cassette_arm_env(None, "replay").is_empty());
        assert!(cassette_arm_env(None, "record").is_empty());
    }

    /// Only `replay` may skip the API-key preflight: a `record` run really
    /// does call the paid provider and must still be refused without a key.
    #[test]
    fn only_replay_waives_the_api_key_preflight() {
        let dir = PathBuf::from("/tmp/fx03-cassette");
        assert!(cassette_is_replaying(Some(dir.as_path()), "replay"));
        assert!(!cassette_is_replaying(Some(dir.as_path()), "record"));
        assert!(!cassette_is_replaying(None, "replay"));
    }

    // --- `ab`: arg parsing, arm resolution, honesty guard, reporting -------

    fn ab_args(argv: &[&str]) -> AbArgs {
        let mut full = vec!["permagent-eval", "ab"];
        full.extend_from_slice(argv);
        let cli = Cli::try_parse_from(full).expect("args should parse");
        let Command::Ab(args) = cli.command else {
            panic!("expected Ab");
        };
        args
    }

    #[test]
    fn ab_parses_a_knob_run_with_repeats_and_defaults_to_one_repeat() {
        let a = ab_args(&["--tier", "haiku", "--knob", "repo-map", "--repeats", "4"]);
        assert_eq!(a.knob.as_deref(), Some("repo-map"));
        assert_eq!(a.repeats, 4);
        assert!(!a.dry_run);
        assert!(!a.require_conclusive);
        assert_eq!(a.baseline, "baseline");
        assert_eq!(a.candidate, "candidate");
        assert_eq!(
            ab_args(&["--tier", "haiku", "--knob", "repo-map"]).repeats,
            1
        );
    }

    #[test]
    fn ab_refuses_a_knob_mixed_with_ad_hoc_env() {
        // clap-level conflict: the two ways of defining an arm are exclusive,
        // so a run can never half-apply both.
        assert!(Cli::try_parse_from([
            "permagent-eval",
            "ab",
            "--tier",
            "haiku",
            "--knob",
            "repo-map",
            "--a-env",
            "X=1",
        ])
        .is_err());
    }

    #[test]
    fn ab_holds_the_model_constant_by_refusing_more_than_one_tier() {
        let tiers = vec![
            Tier::builtin("haiku").unwrap(),
            Tier::builtin("sonnet").unwrap(),
        ];
        let err = single_tier(&tiers).unwrap_err().to_string();
        assert!(err.contains("measures the models"), "{err}");
        assert!(single_tier(&tiers[..1]).is_ok());
    }

    #[test]
    fn resolve_arms_expands_a_registry_knob_into_two_labelled_arms() {
        let args = ab_args(&["--tier", "haiku", "--knob", "premature-done-guard"]);
        let (a, b, knob) = resolve_arms(&args).unwrap();
        assert_eq!(knob.unwrap().name, "premature-done-guard");
        assert_eq!(
            a.env,
            vec![("PERMAGENT_AFTER_TURN_HOLD".into(), "0".into())]
        );
        assert_eq!(
            b.env,
            vec![("PERMAGENT_AFTER_TURN_HOLD".into(), "1".into())]
        );
        assert!(a.label.contains("baseline") && a.label.contains("off"));
        assert!(b.label.contains("candidate") && b.label.contains("on"));
    }

    #[test]
    fn resolve_arms_rejects_an_unknown_knob_and_names_the_real_ones() {
        let args = ab_args(&["--tier", "haiku", "--knob", "turbo-mode"]);
        let err = format!("{:#}", resolve_arms(&args).unwrap_err());
        assert!(err.contains("unknown knob"), "{err}");
        assert!(
            err.contains("repo-map"),
            "the error must list what IS valid: {err}"
        );
    }

    #[test]
    fn resolve_arms_refuses_to_compare_a_configuration_against_itself() {
        let args = ab_args(&["--tier", "haiku", "--a-env", "X=1", "--b-env", "X=1"]);
        let err = format!("{:#}", resolve_arms(&args).unwrap_err());
        assert!(err.contains("against itself"), "{err}");
    }

    #[test]
    fn resolve_arms_requires_something_to_compare() {
        let args = ab_args(&["--tier", "haiku"]);
        let err = format!("{:#}", resolve_arms(&args).unwrap_err());
        assert!(err.contains("nothing to compare"), "{err}");
    }

    #[test]
    fn resolve_arms_accepts_ad_hoc_env_pairs_and_rejects_malformed_ones() {
        let args = ab_args(&[
            "--tier",
            "haiku",
            "--a-env",
            "GOOSE_TEMPERATURE=0",
            "--b-env",
            "GOOSE_TEMPERATURE=1",
        ]);
        let (a, b, knob) = resolve_arms(&args).unwrap();
        assert!(knob.is_none());
        assert_eq!(a.env[0].1, "0");
        assert_eq!(b.env[0].1, "1");

        let bad = ab_args(&["--tier", "haiku", "--a-env", "NOEQUALS"]);
        assert!(resolve_arms(&bad).is_err());
    }

    /// The whole point of the lane: a saved result renders without the run
    /// that produced it, and a file that is not one is refused rather than
    /// half-rendered.
    #[test]
    fn report_renders_a_saved_result_and_rejects_a_foreign_file() {
        let tmp = tempfile::tempdir().unwrap();
        let tier = Tier::builtin("haiku").unwrap();
        let results: Vec<TaskResult> = (0..3)
            .map(|i| {
                TaskResult::new(
                    format!("t{i}"),
                    "classic",
                    OracleOutcome::Pass,
                    CostReading::known(0.01, false, 1),
                )
            })
            .collect();
        let arm_a = ArmConfig::new("a");
        let arm_b = ArmConfig::new("b");
        let report = AbReport::build(&tier, None, 1, 3, &arm_a, &results, &arm_b, &results);

        let path = tmp.path().join("nested").join("ab.json");
        write_ab_result(&path, &report).unwrap();
        assert!(path.exists(), "the parent directory must be created");
        cmd_report(ReportArgs {
            file: path.clone(),
            format: "md".to_string(),
        })
        .unwrap();

        // A file that parses as JSON but is not an AB result is refused.
        let foreign = tmp.path().join("other.json");
        std::fs::write(&foreign, "{\"tiers\":[]}").unwrap();
        let err = format!(
            "{:#}",
            cmd_report(ReportArgs {
                file: foreign,
                format: "md".to_string(),
            })
            .unwrap_err()
        );
        assert!(err.contains("result file"), "{err}");
    }

    /// A result file whose schema string is from another version must be
    /// refused outright rather than rendered with fields silently missing.
    #[test]
    fn report_refuses_a_result_file_from_another_schema_version() {
        let tmp = tempfile::tempdir().unwrap();
        let tier = Tier::builtin("haiku").unwrap();
        let mut report = AbReport::build(
            &tier,
            None,
            1,
            0,
            &ArmConfig::new("a"),
            &[],
            &ArmConfig::new("b"),
            &[],
        );
        report.schema = "permagent-eval/ab-result@99".to_string();
        let path = tmp.path().join("future.json");
        write_ab_result(&path, &report).unwrap();
        let err = format!(
            "{:#}",
            cmd_report(ReportArgs {
                file: path,
                format: "md".to_string(),
            })
            .unwrap_err()
        );
        assert!(err.contains("@99"), "{err}");
    }

    #[test]
    fn knobs_listing_renders_every_registry_entry() {
        cmd_knobs().unwrap();
        for k in permagent_eval::ab::KNOBS {
            assert!(!render_env_pairs(k.off).is_empty(), "{}", k.name);
            assert!(!render_env_pairs(k.on).is_empty(), "{}", k.name);
        }
    }

    #[test]
    fn the_default_result_path_is_unique_per_tier_and_knob() {
        let root = Path::new("/tmp/runs");
        let p = default_ab_out(root, "haiku", permagent_eval::ab::knob("repo-map"));
        let name = p.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.starts_with("ab-haiku-repo-map-"), "{name}");
        assert!(name.ends_with(".json"), "{name}");
        let adhoc = default_ab_out(root, "haiku", None);
        assert!(
            adhoc.to_string_lossy().contains("-adhoc-"),
            "{}",
            adhoc.display()
        );
    }

    // --- `tier0` -----------------------------------------------------------

    #[test]
    fn tier0_selects_every_scenario_by_default_and_names_unknown_ids() {
        assert_eq!(
            select_scenarios(&[]).unwrap().len(),
            tier0::scenarios().len()
        );
        let one = select_scenarios(&["tool-result-pruning".to_string()]).unwrap();
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].id, "tool-result-pruning");

        let err = format!(
            "{:#}",
            select_scenarios(&["not-a-scenario".to_string()]).unwrap_err()
        );
        assert!(err.contains("unknown tier-0 scenario"), "{err}");
        assert!(
            err.contains("tool-result-pruning"),
            "the error must list what IS valid: {err}"
        );
    }

    #[test]
    fn tier0_args_default_to_the_permagent_binary_and_no_ci_gate() {
        let cli = Cli::try_parse_from(["permagent-eval", "tier0"]).unwrap();
        let Command::Tier0(args) = cli.command else {
            panic!("expected Tier0");
        };
        assert_eq!(args.permagent_bin, "permagent");
        assert!(args.scenarios.is_empty());
        assert!(!args.fail_on_regression);
        assert!(!args.list);
    }

    /// `--list` must be side-effect free: it is the one Tier-0 path that runs
    /// with no binary present, so it must not try to spawn anything.
    #[test]
    fn tier0_list_runs_without_a_harness_binary() {
        cmd_tier0(Tier0Args {
            permagent_bin: "/nonexistent/permagent".to_string(),
            scenarios: vec![],
            work_dir: None,
            out: None,
            list: true,
            fail_on_regression: true,
        })
        .unwrap();
    }

    #[test]
    fn qualify_subcommand_requires_input_and_accepts_output() {
        let cli = Cli::try_parse_from([
            "permagent-eval",
            "qualify",
            "--input",
            "evidence.json",
            "--out",
            "scorecard.json",
        ])
        .unwrap();
        let Command::Qualify(args) = cli.command else {
            panic!("expected Qualify");
        };
        assert_eq!(args.input, Some(PathBuf::from("evidence.json")));
        assert_eq!(args.out, Some(PathBuf::from("scorecard.json")));
        assert!(args.records.is_empty());
    }

    #[test]
    fn qualify_accepts_token_flags_only_with_records() {
        let cli = Cli::try_parse_from([
            "permagent-eval",
            "qualify",
            "--record",
            "run.qual.json",
            "--heldout-task",
            "fizzbuzz",
            "--token-baseline",
            "locked.qual.json",
            "--reference-record",
            "ref-a.qual.json",
            "--reference-record",
            "ref-b.qual.json",
        ])
        .unwrap();
        let Command::Qualify(args) = cli.command else {
            panic!("expected Qualify");
        };
        assert_eq!(args.token_baseline, Some(PathBuf::from("locked.qual.json")));
        assert_eq!(args.reference_records.len(), 2);
        assert!(Cli::try_parse_from([
            "permagent-eval",
            "qualify",
            "--input",
            "abstract.json",
            "--token-baseline",
            "locked.qual.json",
        ])
        .is_err());
    }

    fn capability_test_record(results: &[TaskResult]) -> RunQualificationRecord {
        build_run_qualification_record(
            "capability-test",
            None,
            BinaryProvenance {
                path: "unused".to_string(),
                version: None,
                git_sha: None,
                executable_sha256: None,
            },
            "test-provider",
            "test-model",
            true,
            results,
        )
    }

    #[test]
    fn capability_builder_reuses_per_run_graduation_and_requires_measurements() {
        use permagent_eval::cost::CostReading;
        use permagent_eval::oracle::OracleOutcome;

        let today = chrono::NaiveDate::from_ymd_opt(2026, 9, 11).unwrap();
        let smoke = TaskResult::new(
            "fizzbuzz",
            "classic",
            OracleOutcome::Pass,
            CostReading::unknown(),
        );
        let mut selection = TaskResult::new(
            "select-dag",
            "selection",
            OracleOutcome::Pass,
            CostReading::unknown(),
        );
        selection.selection_correct = Some(true);
        let mut results = vec![smoke, selection];
        let record = capability_test_record(&results);
        let verdict = capability_verdict(&record, "test-tier", &results, today).unwrap();
        assert!(verdict.graduated);
        assert_eq!(verdict.tier, "test-tier");
        assert_eq!(verdict.micro_suite_pass_pct, Some(1.0));
        assert_eq!(verdict.dag_selection_pct, Some(1.0));
        let mut unavailable = record.clone();
        unavailable.provider_unavailable = true;
        assert!(capability_verdict(&unavailable, "test-tier", &results, today).is_none());
        results[1].selection_correct = Some(false);
        let record = capability_test_record(&results);
        assert!(
            !capability_verdict(&record, "test-tier", &results, today)
                .unwrap()
                .graduated
        );
        results[1].selection_correct = None;
        let record = capability_test_record(&results);
        assert!(capability_verdict(&record, "test-tier", &results, today).is_none());
        results.remove(0);
        results[0].selection_correct = Some(true);
        let record = capability_test_record(&results);
        assert!(capability_verdict(&record, "test-tier", &results, today).is_none());
    }

    #[test]
    fn qualify_command_uses_locked_token_baseline_without_rewriting_it() {
        let dir = tempfile::tempdir().unwrap();
        let record_path = dir.path().join("runs.qual.json");
        let baseline_path = dir.path().join("locked.qual.json");
        let out = dir.path().join("scorecard.json");
        let mut task = TaskResult::new(
            "fizzbuzz",
            "classic",
            permagent_eval::oracle::OracleOutcome::Pass,
            permagent_eval::cost::CostReading::unknown(),
        );
        task.cost.input_tokens = Some(80);
        // A token comparison is only valid between runs that recorded the same
        // fixture revision and the same harness knobs (`comparison_compatible`);
        // the test's records were built without them, so it never compared.
        task.headless_autoland = Some("1".to_string());
        task.headless_drain_secs = Some("840".to_string());
        task.harness_timeout_secs = Some(900);
        let mut record = capability_test_record(&[task]);
        record.fixture_revision = Some("deadbeef".to_string());
        let records: Vec<_> = (0..3)
            .map(|i| {
                let mut copy = record.clone();
                copy.run_id = format!("r{i}");
                copy
            })
            .collect();
        let mut baseline = record;
        baseline.input_tokens_per_solved_median = Some(100.0);
        let locked_bytes = serde_json::to_vec(&baseline).unwrap();
        std::fs::write(&record_path, serde_json::to_vec(&records).unwrap()).unwrap();
        std::fs::write(&baseline_path, &locked_bytes).unwrap();
        cmd_qualify(QualifyArgs {
            records: vec![record_path],
            heldout_tasks: vec!["fizzbuzz".to_string()],
            token_baseline: Some(baseline_path.clone()),
            ..qualify_args(Some(out.clone()))
        })
        .unwrap();
        let report: serde_json::Value =
            serde_json::from_slice(&std::fs::read(out).unwrap()).unwrap();
        assert_eq!(report["areas"]["token_efficiency"]["rating"], "Excellent");
        assert_eq!(std::fs::read(baseline_path).unwrap(), locked_bytes);
    }

    /// The default `QualifyArgs` this test module reuses for both the
    /// `--input` and `--record` paths — filling in the new X-obs-1 fields
    /// with their empty/default values so each test only sets what it cares
    /// about.
    fn qualify_args(out: Option<PathBuf>) -> QualifyArgs {
        QualifyArgs {
            input: None,
            records: Vec::new(),
            token_baseline: None,
            reference_records: Vec::new(),
            optimizer_tasks: Vec::new(),
            heldout_tasks: Vec::new(),
            benchmark_version: "eval-records-v1".to_string(),
            out,
        }
    }

    #[test]
    fn qualify_command_ingests_retained_json_without_provider_calls() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("evidence.json");
        let out = dir.path().join("scorecard.json");
        let evidence = serde_json::json!({
            "benchmark_version": "heldout-v1",
            "optimizer_task_ids": ["train-1"],
            "heldout_task_ids": ["held-1"],
            "runs": [{"run_id": "r1", "heldout_passed": true, "areas": {}}]
        });
        std::fs::write(&input, serde_json::to_vec(&evidence).unwrap()).unwrap();
        cmd_qualify(QualifyArgs {
            input: Some(input),
            ..qualify_args(Some(out.clone()))
        })
        .unwrap();
        let report: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(out).unwrap()).unwrap();
        assert_eq!(report["overall"], "Unrated");
        assert_eq!(report["heldout_passed"], false);
    }

    #[test]
    fn qualify_command_requires_either_input_or_record() {
        let err = format!("{:#}", cmd_qualify(qualify_args(None)).unwrap_err());
        assert!(err.contains("--input or --record"), "{err}");
    }

    #[test]
    fn qualify_command_folds_run_records_into_the_nine_areas() {
        let dir = tempfile::tempdir().unwrap();
        let record_path = dir.path().join("run.qual.json");
        let out = dir.path().join("scorecard.json");
        let record = build_run_qualification_record(
            "r0",
            Some("deadbeef".to_string()),
            BinaryProvenance {
                path: "/opt/permagent".to_string(),
                version: Some("1.0.0".to_string()),
                git_sha: Some("cafebabecafebabecafebabecafebabecafebabe".to_string()),
                executable_sha256: None,
            },
            "anthropic",
            "claude-sonnet-5",
            true,
            &[permagent_eval::metrics::TaskResult::new(
                "held-1",
                "classic",
                permagent_eval::oracle::OracleOutcome::Pass,
                permagent_eval::cost::CostReading::known(0.1, false, 1),
            )],
        );
        std::fs::write(&record_path, serde_json::to_vec(&record).unwrap()).unwrap();
        cmd_qualify(QualifyArgs {
            records: vec![record_path],
            heldout_tasks: vec!["held-1".to_string()],
            ..qualify_args(Some(out.clone()))
        })
        .unwrap();
        let report: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(out).unwrap()).unwrap();
        // A single retained record cannot reach a three-run streak, but the
        // area map must still be rendered for all nine names.
        assert_eq!(report["areas"].as_object().unwrap().len(), 9);
        assert_eq!(report["areas"]["observability"]["rating"], "Unrated");
    }

    #[test]
    fn qualify_command_requires_heldout_task_with_record() {
        let dir = tempfile::tempdir().unwrap();
        let record_path = dir.path().join("run.qual.json");
        std::fs::write(&record_path, "{}").unwrap();
        let err = format!(
            "{:#}",
            cmd_qualify(QualifyArgs {
                records: vec![record_path],
                ..qualify_args(None)
            })
            .unwrap_err()
        );
        assert!(err.contains("--heldout-task"), "{err}");
    }

    #[test]
    fn use_keyring_parses_on_plan() {
        let cli =
            Cli::try_parse_from(["permagent-eval", "plan", "--tier", "local", "--use-keyring"])
                .unwrap();
        let Command::Plan(args) = cli.command else {
            panic!("expected Plan");
        };
        assert!(args.use_keyring);
    }

    #[test]
    fn program_inspection_is_explicitly_read_only() {
        let cli = Cli::try_parse_from([
            "permagent-eval",
            "program",
            "frontier",
            "--manifest",
            "program.yaml",
        ])
        .unwrap();
        let Command::Program {
            command: ProgramCommand::Frontier(args),
        } = cli.command
        else {
            panic!("expected program frontier");
        };
        assert_eq!(args.manifest, PathBuf::from("program.yaml"));
        assert_eq!(args.format, "text");
    }

    #[test]
    fn program_transition_requires_an_explicit_receipt_and_rejects_output_conflicts() {
        assert!(Cli::try_parse_from([
            "permagent-eval",
            "program",
            "transition",
            "--manifest",
            "program.yaml",
            "--node",
            "one",
        ])
        .is_err());
        assert!(Cli::try_parse_from([
            "permagent-eval",
            "program",
            "transition",
            "--manifest",
            "program.yaml",
            "--node",
            "one",
            "--receipt",
            "check=passed",
            "--out",
            "next.yaml",
            "--in-place",
        ])
        .is_err());
    }

    #[test]
    fn program_reopen_requires_a_reason_and_rejects_output_conflicts() {
        assert!(Cli::try_parse_from([
            "permagent-eval",
            "program",
            "reopen",
            "--manifest",
            "program.yaml",
            "--node",
            "one",
        ])
        .is_err());
        assert!(Cli::try_parse_from([
            "permagent-eval",
            "program",
            "reopen",
            "--manifest",
            "program.yaml",
            "--node",
            "one",
            "--reason",
            "held-out regression",
            "--out",
            "next.yaml",
            "--in-place",
        ])
        .is_err());
    }

    #[test]
    fn daemon_in_place_retry_uses_durable_manifest_without_reapplying_transition() {
        let source = r#"schema: 1
program_id: daemon-retry-test
objective: exercise pending handoff retry
terminal_node: finish
nodes:
  - id: start
    child_dag: start.md
    status: passed
    depends_on: []
    next_on_pass: [finish]
    entry_gate: [ready]
    exit_gate: [checks]
    worker_policy: cheap
  - id: finish
    child_dag: finish.md
    status: active
    depends_on: [start]
    next_on_pass: []
    entry_gate: [start passed]
    exit_gate: [approved]
    worker_policy: cheap
"#;
        let mut in_place_program = ProgramDag::from_yaml(source).unwrap();
        assert!(in_place_program
            .transition_node("start", &[ExitGateReceipt::passed("checks")])
            .is_err());

        let response = DaemonHandoffResponse {
            status: "pending_dispatch".to_string(),
            program_id: "daemon-retry-test".to_string(),
            node_id: "start".to_string(),
            activated: vec!["finish".to_string()],
            approval_required: Vec::new(),
            manifest: source.to_string(),
        };
        let transition = daemon_response_transition(&response).unwrap();
        assert_eq!(transition.node_id, "start");
        assert_eq!(transition.activated, vec!["finish".to_string()]);
        assert!(!transition.frontier.complete);
        assert!(transition
            .frontier
            .active
            .iter()
            .any(|node| node == "finish"));

        // A second response can be decoded from the same in-place manifest
        // after the durable daemon claim is retried; the CLI never attempts to
        // apply the already-completed local transition again.
        let retry = DaemonHandoffResponse {
            status: "applied".to_string(),
            ..response
        };
        assert_eq!(
            daemon_response_transition(&retry).unwrap().activated,
            vec!["finish".to_string()]
        );
    }

    #[test]
    fn program_receipt_parser_requires_a_known_status() {
        assert_eq!(
            parse_exit_gate_receipt(" tests = passed ").unwrap(),
            ExitGateReceipt::passed("tests")
        );
        assert!(parse_exit_gate_receipt("tests").is_err());
        assert!(parse_exit_gate_receipt("tests=unknown").is_err());
        assert!(parse_exit_gate_receipt("=passed").is_err());
    }

    #[test]
    fn failed_transition_leaves_manifest_untouched_and_success_writes_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let manifest = dir.path().join("program.yaml");
        let output = dir.path().join("next.yaml");
        let raw = r#"schema: 1
program_id: cli-test
objective: exercise the program cli
terminal_node: finish
nodes:
  - id: start
    child_dag: start.md
    status: active
    depends_on: []
    next_on_pass: [finish]
    entry_gate: [ready]
    exit_gate: [checks]
    worker_policy: cheap
  - id: finish
    child_dag: finish.md
    status: planned
    depends_on: [start]
    next_on_pass: []
    entry_gate: [start passed]
    exit_gate: [approved]
    worker_policy: integrator
    approval: human
"#;
        fs::write(&manifest, raw).unwrap();

        cmd_program_transition(ProgramTransitionArgs {
            manifest: manifest.clone(),
            node: "start".into(),
            receipts: vec!["checks=failed".into()],
            goal: None,
            daemon: false,
            out: Some(output.clone()),
            in_place: false,
            format: "text".into(),
        })
        .unwrap_err();
        assert_eq!(fs::read_to_string(&manifest).unwrap(), raw);
        assert!(!output.exists());

        cmd_program_transition(ProgramTransitionArgs {
            manifest: manifest.clone(),
            node: "start".into(),
            receipts: vec!["checks=passed".into()],
            goal: None,
            daemon: false,
            out: Some(output.clone()),
            in_place: false,
            format: "json".into(),
        })
        .unwrap();
        let transitioned = ProgramDag::from_yaml(&fs::read_to_string(output).unwrap()).unwrap();
        assert_eq!(
            transitioned
                .nodes
                .iter()
                .find(|node| node.id == "start")
                .unwrap()
                .status,
            permagent_eval::ProgramNodeStatus::Passed
        );
        // The input is still unchanged when --out is used.
        assert_eq!(fs::read_to_string(&manifest).unwrap(), raw);
    }

    #[test]
    fn program_reopen_cli_resets_downstream_nodes_and_preserves_input_with_out() {
        let dir = tempfile::tempdir().unwrap();
        let manifest = dir.path().join("program.yaml");
        let output = dir.path().join("reopened.yaml");
        let raw = r#"schema: 1
program_id: reopen-cli-test
objective: reopen a retained defect
terminal_node: finish
nodes:
  - id: start
    child_dag: start.md
    status: passed
    depends_on: []
    next_on_pass: [finish]
    entry_gate: [ready]
    exit_gate: [checks]
    worker_policy: cheap
  - id: finish
    child_dag: finish.md
    status: active
    depends_on: [start]
    next_on_pass: []
    entry_gate: [start passed]
    exit_gate: [approved]
    worker_policy: integrator
    approval: human
"#;
        fs::write(&manifest, raw).unwrap();

        cmd_program_reopen(ProgramReopenArgs {
            manifest: manifest.clone(),
            node: "start".into(),
            reason: "held-out regression".into(),
            out: Some(output.clone()),
            in_place: false,
            format: "json".into(),
        })
        .unwrap();

        let reopened = ProgramDag::from_yaml(&fs::read_to_string(output).unwrap()).unwrap();
        assert_eq!(
            reopened.nodes[0].status,
            permagent_eval::ProgramNodeStatus::Active
        );
        assert_eq!(
            reopened.nodes[1].status,
            permagent_eval::ProgramNodeStatus::Planned
        );
        assert_eq!(fs::read_to_string(&manifest).unwrap(), raw);
    }

    // ── D2: JSON envelope stamping ─────────────────────────────────────────

    #[test]
    fn stamp_json_envelope_adds_run_id_and_generated_at_without_touching_other_fields() {
        let base = serde_json::json!({"tiers": []});
        let when = chrono::DateTime::parse_from_rfc3339("2026-09-09T10:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let stamped = stamp_json_envelope(base, "run-20260909T100000Z", when);
        assert_eq!(stamped["run_id"], "run-20260909T100000Z");
        assert_eq!(stamped["generated_at"], "2026-09-09T10:00:00+00:00");
        assert_eq!(stamped["tiers"], serde_json::json!([]));
    }

    // ── G3: dag_selection_pct envelope stamping ─────────────────────────────

    #[test]
    fn stamp_dag_selection_pct_inserts_the_field_when_some() {
        let base = serde_json::json!({"tiers": []});
        let stamped = stamp_dag_selection_pct(base, Some(0.97));
        assert!((stamped["dag_selection_pct"].as_f64().unwrap() - 0.97).abs() < 1e-12);
    }

    #[test]
    fn stamp_dag_selection_pct_omits_the_field_when_none() {
        let base = serde_json::json!({"tiers": []});
        let stamped = stamp_dag_selection_pct(base, None);
        assert!(
            stamped
                .as_object()
                .unwrap()
                .get("dag_selection_pct")
                .is_none(),
            "must not fabricate a value when no selection fixture ran: {stamped}"
        );
    }

    #[test]
    fn m1_stamp_task_order_records_seed_and_ids() {
        let base = serde_json::json!({"tiers": []});
        let stamped = stamp_task_order(base, Some(99), &["b".into(), "a".into()]);
        assert_eq!(stamped["task_order_seed"], 99);
        assert_eq!(stamped["task_order"], serde_json::json!(["b", "a"]));
    }

    // ── D1/D4: `graduate` subcommand ────────────────────────────────────────

    #[test]
    fn graduate_subcommand_parses_run_provider_model_role_and_dry_run() {
        let cli = Cli::try_parse_from([
            "permagent-eval",
            "graduate",
            "--run",
            "a.json",
            "--run",
            "b.json",
            "--provider",
            "anthropic",
            "--model",
            "claude-sonnet-5",
            "--role",
            "edit",
            "--smoke-task-id",
            "edit-fixture",
            "--dry-run",
        ])
        .unwrap();
        let Command::Graduate(args) = cli.command else {
            panic!("expected Graduate");
        };
        assert_eq!(
            args.runs,
            vec![PathBuf::from("a.json"), PathBuf::from("b.json")]
        );
        assert_eq!(args.provider.as_deref(), Some("anthropic"));
        assert_eq!(args.role.as_deref(), Some("edit"));
        assert_eq!(args.smoke_task_id.as_deref(), Some("edit-fixture"));
        assert!(args.dry_run);
    }

    /// A retained run report shaped exactly like `render_json`'s output plus
    /// the additive `generated_at`/`dag_selection_pct` fields, with the
    /// fizzbuzz smoke solved and a high pass rate — a qualifying run for the
    /// default ORCHESTRATE role.
    fn qualifying_run_json(days_ago: i64, pass: bool) -> serde_json::Value {
        let date = chrono::Utc::now().date_naive() - chrono::Duration::days(days_ago);
        serde_json::json!({
            "generated_at": format!("{date}T00:00:00Z"),
            "dag_selection_pct": if pass { 0.97 } else { 0.5 },
            "tiers": [{
                "tier": "sonnet5",
                "provider": "anthropic",
                "model": "claude-sonnet-5",
                "pinned_packs": true,
                "summary": {
                    "attempted": 10,
                    "solved": if pass { 9 } else { 5 },
                    "total_cost_usd": 0.42,
                    "median_duration_secs": 12.0,
                },
                "tasks": [{"task_id": "fizzbuzz", "solved": pass}],
            }],
        })
    }

    #[test]
    fn cmd_graduate_dry_run_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let directory_path = dir.path().join("capability_directory.json");
        let mut runs = Vec::new();
        for day in 1..=3 {
            let path = dir.path().join(format!("run{day}.json"));
            fs::write(
                &path,
                serde_json::to_vec(&qualifying_run_json(3 - day, true)).unwrap(),
            )
            .unwrap();
            runs.push(path);
        }
        cmd_graduate(GraduateArgs {
            runs,
            provider: None,
            model: None,
            role: None,
            worker: false,
            smoke_task_id: None,
            snapshot_date: None,
            directory: Some(directory_path.clone()),
            dry_run: true,
        })
        .unwrap();
        assert!(
            !directory_path.exists(),
            "dry-run must not write the directory file"
        );
    }

    #[test]
    fn cmd_graduate_three_qualifying_runs_graduate_the_orchestrate_role() {
        let dir = tempfile::tempdir().unwrap();
        let directory_path = dir.path().join("capability_directory.json");
        let mut runs = Vec::new();
        for day in 1..=3 {
            let path = dir.path().join(format!("run{day}.json"));
            fs::write(
                &path,
                serde_json::to_vec(&qualifying_run_json(3 - day, true)).unwrap(),
            )
            .unwrap();
            runs.push(path);
        }
        cmd_graduate(GraduateArgs {
            runs,
            provider: None,
            model: None,
            role: None,
            worker: false,
            smoke_task_id: None,
            snapshot_date: None,
            directory: Some(directory_path.clone()),
            dry_run: false,
        })
        .unwrap();

        let saved = permagent_eval::graduate::load_directory_json(&directory_path)
            .expect("cmd_graduate must have written the directory");
        let evidence = permagent_eval::graduate::existing_role_evidence(
            &saved,
            "anthropic",
            "claude-sonnet-5",
            WorkflowRole::Orchestrate,
        )
        .expect("the graded role must exist");
        assert!(evidence.graduated, "three qualifying runs must graduate");
        assert_eq!(evidence.evidence_run_ids.len(), 3);
        assert!((evidence.micro_suite_pass_pct.unwrap() - 0.9).abs() < 1e-9);
    }

    #[test]
    fn cmd_graduate_two_qualifying_runs_do_not_graduate() {
        let dir = tempfile::tempdir().unwrap();
        let directory_path = dir.path().join("capability_directory.json");
        let mut runs = Vec::new();
        for day in 1..=2 {
            let path = dir.path().join(format!("run{day}.json"));
            fs::write(
                &path,
                serde_json::to_vec(&qualifying_run_json(2 - day, true)).unwrap(),
            )
            .unwrap();
            runs.push(path);
        }
        cmd_graduate(GraduateArgs {
            runs,
            provider: None,
            model: None,
            role: None,
            worker: false,
            smoke_task_id: None,
            snapshot_date: None,
            directory: Some(directory_path.clone()),
            dry_run: false,
        })
        .unwrap();
        let saved = permagent_eval::graduate::load_directory_json(&directory_path).unwrap();
        let evidence = permagent_eval::graduate::existing_role_evidence(
            &saved,
            "anthropic",
            "claude-sonnet-5",
            WorkflowRole::Orchestrate,
        )
        .unwrap();
        assert!(!evidence.graduated);
    }

    #[test]
    fn cmd_graduate_refuses_a_run_with_no_provider_model_and_no_flags() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("run.json");
        let raw = serde_json::json!({
            "generated_at": "2026-09-01T00:00:00Z",
            "tiers": [{
                "summary": {"attempted": 1, "solved": 1},
                "tasks": [{"task_id": "fizzbuzz", "solved": true}],
            }],
        });
        fs::write(&path, serde_json::to_vec(&raw).unwrap()).unwrap();
        let err = cmd_graduate(GraduateArgs {
            runs: vec![path],
            provider: None,
            model: None,
            role: None,
            worker: false,
            smoke_task_id: None,
            snapshot_date: None,
            directory: Some(dir.path().join("capability_directory.json")),
            dry_run: false,
        })
        .expect_err("missing provider/model with no flags must be refused");
        let msg = err.to_string();
        assert!(msg.contains("never guessed"), "{msg}");
    }

    // --- K16: `regrade` ----------------------------------------------------

    const REGRADE_ANTHROPIC_CREDIT_LINE: &str =
        "Planner decomposition failed (LLM decomposition failed: complete_fast \
         physical attempt failed: Credits exhausted: Your credit balance is too \
         low to access the Anthropic API. Please go to Plans & Billing to upgrade \
         or purchase credits.); escalating to default provider";

    const REGRADE_DEEPSEEK_CREDIT_LINE: &str =
        "deepseek request failed: credits exhausted, please recharge your account";

    /// Build one `<runs_dir>/<tier>-<task_id>-<nanos>-0` run directory with a
    /// harness log and (optionally) one `llm_request.0.jsonl`, mirroring
    /// `runner::run_task`'s own layout closely enough for `find_run_dir`/
    /// `classify_in_run` to read it.
    fn regrade_write_run_dir(
        runs_dir: &Path,
        tier: &str,
        task_id: &str,
        nanos: u64,
        harness_log: &str,
        llm_log: Option<&str>,
    ) -> PathBuf {
        let dir = runs_dir.join(format!("{tier}-{task_id}-{nanos}-0"));
        std::fs::create_dir_all(dir.join("logs")).unwrap();
        std::fs::create_dir_all(dir.join("data").join("logs")).unwrap();
        std::fs::write(dir.join("logs").join("harness.log"), harness_log).unwrap();
        if let Some(text) = llm_log {
            std::fs::write(
                dir.join("data").join("logs").join("llm_request.0.jsonl"),
                text,
            )
            .unwrap();
        }
        dir
    }

    /// One `errored: "provider unavailable"` task, `render_json`-shaped, as
    /// the pre-K15 driver would have written it.
    fn regrade_errored_task_json(task_id: &str, oracle_exit: i64) -> serde_json::Value {
        serde_json::json!({
            "task_id": task_id,
            "category": "classic",
            "solved": false,
            "oracle": "errored",
            "cost_usd": 0.01,
            "cost_estimated": false,
            "ledger_rows": 1,
            "input_tokens": 100,
            "output_tokens": 10,
            "cache_read_tokens": 0,
            "cache_write_tokens": 0,
            "cache_hit_rate": null,
            "duration_secs": 1.0,
            "harness_exit": 0,
            "harness_timed_out": false,
            "oracle_exit": oracle_exit,
            "oracle_timed_out": false,
            "oracle_secs": 0.1,
            "harness_timeout_secs": 900,
            "note": "provider unavailable: credits exhausted",
            "seed_commit": null,
            "selection_correct": null,
            "selection_check_failures": [],
            "signals": {
                "tool_calls": 1,
                "tool_names": [],
                "executed_tool_names": [],
                "refused_tool_calls": [],
                "rate_limit_events": 0,
                "rate_limit_examples": [],
                "max_turns_hit": false,
                "provider_unavailable_ignored": 1,
            },
        })
    }

    fn regrade_record_json(tasks: Vec<serde_json::Value>) -> serde_json::Value {
        serde_json::json!({
            "tiers": [{
                "tier": "dschat",
                "provider": "custom_deepseek",
                "model": "deepseek-chat",
                "pinned_packs": true,
                "summary": {
                    "total": tasks.len(),
                    "attempted": tasks.len(),
                    "not_run": 0,
                    "solved": 0,
                    "pass_rate": 0.0,
                    "dollars_per_solved": null,
                    "median_cost_per_task": 0.01,
                    "total_cost_usd": 0.03,
                    "any_cost_unknown": false,
                    "any_estimated": false,
                    "median_duration_secs": 1.0,
                    "total_tool_calls": tasks.len(),
                    "total_rate_limit_events": 0,
                    "cache_hit_rate": null,
                    "dag_selection_pct": null,
                },
                "tasks": tasks,
            }],
            "run_id": "run-test-dschat",
            "generated_at": "2026-01-01T00:00:00Z",
        })
    }

    /// The Lane K16 brief's three-task contract: a non-tier-provider marker
    /// with `oracle_exit: 0` promotes to `pass`, a marker naming the tier's
    /// own provider stays `errored`, and a non-tier-provider marker with a
    /// nonzero `oracle_exit` promotes to `fail`.
    #[test]
    fn regrade_preserves_missing_judge_verdicts() {
        let dir = tempfile::tempdir().unwrap();
        let runs_dir = dir.path().join("runs");
        let mut tasks = Vec::new();
        for id in ["infra", "timeout", "missing-exit"] {
            regrade_write_run_dir(&runs_dir, "dschat", id, 1, "", None);
            let mut task = regrade_errored_task_json(id, 2);
            task["category"] = serde_json::json!("swe-bench");
            task["note"] = serde_json::json!("judge did not produce a verdict");
            if id == "timeout" {
                task["oracle_timed_out"] = serde_json::json!(true);
                task["oracle_exit"] = serde_json::json!(0);
            } else if id == "missing-exit" {
                task["oracle_exit"] = serde_json::Value::Null;
            }
            tasks.push(task);
        }
        let record = dir.path().join("before.json");
        let out = dir.path().join("after.json");
        fs::write(
            &record,
            serde_json::to_vec(&regrade_record_json(tasks.clone())).unwrap(),
        )
        .unwrap();
        cmd_regrade(RegradeArgs {
            record,
            runs_dir,
            tier: "dschat".to_string(),
            out: out.clone(),
        })
        .unwrap();
        let actual: serde_json::Value = serde_json::from_slice(&fs::read(out).unwrap()).unwrap();
        assert_eq!(actual["tiers"][0]["tasks"], serde_json::json!(tasks));
    }

    #[test]
    fn regrade_applies_the_k15_rule_from_existing_run_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let runs_dir = dir.path().join("runs");
        std::fs::create_dir_all(&runs_dir).unwrap();

        regrade_write_run_dir(
            &runs_dir,
            "dschat",
            "t-pass",
            1,
            "",
            Some(REGRADE_ANTHROPIC_CREDIT_LINE),
        );
        regrade_write_run_dir(
            &runs_dir,
            "dschat",
            "t-stays-errored",
            2,
            "",
            Some(REGRADE_DEEPSEEK_CREDIT_LINE),
        );
        regrade_write_run_dir(
            &runs_dir,
            "dschat",
            "t-fail",
            3,
            "",
            Some(REGRADE_ANTHROPIC_CREDIT_LINE),
        );

        let record = regrade_record_json(vec![
            regrade_errored_task_json("t-pass", 0),
            regrade_errored_task_json("t-stays-errored", 1),
            regrade_errored_task_json("t-fail", 1),
        ]);
        let record_path = dir.path().join("m.json");
        std::fs::write(&record_path, serde_json::to_vec(&record).unwrap()).unwrap();

        let out_path = dir.path().join("m-regraded.json");
        cmd_regrade(RegradeArgs {
            record: record_path,
            runs_dir,
            tier: "dschat".to_string(),
            out: out_path.clone(),
        })
        .unwrap();

        let regraded: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&out_path).unwrap()).unwrap();
        let tasks = regraded["tiers"][0]["tasks"].as_array().unwrap();
        let by_id = |id: &str| tasks.iter().find(|t| t["task_id"] == id).unwrap();

        let pass = by_id("t-pass");
        assert_eq!(pass["oracle"], "pass");
        assert_eq!(pass["solved"], true);
        assert!(pass["note"].is_null());
        assert_eq!(pass["signals"]["provider_unavailable_ignored"], 1);
        assert_eq!(pass["regraded"]["rule"], "K15");
        assert_eq!(pass["regraded"]["from"], "errored");

        let stays = by_id("t-stays-errored");
        assert_eq!(stays["oracle"], "errored");
        assert_eq!(stays["solved"], false);
        assert!(stays.get("regraded").is_none());

        let fail = by_id("t-fail");
        assert_eq!(fail["oracle"], "fail");
        assert_eq!(fail["solved"], false);
        assert_eq!(fail["regraded"]["rule"], "K15");

        // Summary: 1 of 3 solved, cost untouched.
        let summary = &regraded["tiers"][0]["summary"];
        assert_eq!(summary["solved"], 1);
        assert_eq!(summary["attempted"], 3);
        assert!((summary["pass_rate"].as_f64().unwrap() - (1.0 / 3.0)).abs() < 1e-12);
        assert_eq!(summary["total_cost_usd"], 0.03);
        assert!((summary["dollars_per_solved"].as_f64().unwrap() - 0.03).abs() < 1e-12);

        // The input record is never touched.
        let original: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.path().join("m.json")).unwrap())
                .unwrap();
        assert_eq!(original["tiers"][0]["tasks"][0]["oracle"], "errored");
    }

    #[test]
    fn regrade_patches_the_companion_qual_json_sidecar() {
        let dir = tempfile::tempdir().unwrap();
        let runs_dir = dir.path().join("runs");
        std::fs::create_dir_all(&runs_dir).unwrap();
        regrade_write_run_dir(
            &runs_dir,
            "dschat",
            "t-pass",
            1,
            "",
            Some(REGRADE_ANTHROPIC_CREDIT_LINE),
        );

        let record = regrade_record_json(vec![regrade_errored_task_json("t-pass", 0)]);
        let record_path = dir.path().join("m.json");
        std::fs::write(&record_path, serde_json::to_vec(&record).unwrap()).unwrap();

        // The sidecar `run` would have written alongside it — same shape as
        // `build_run_qualification_record` produces for one errored task.
        let qual_record = build_run_qualification_record(
            "run-test-dschat",
            None,
            BinaryProvenance {
                path: "unused".to_string(),
                version: None,
                git_sha: None,
                executable_sha256: None,
            },
            "custom_deepseek",
            "deepseek-chat",
            true,
            &[permagent_eval::metrics::TaskResult {
                provider_error: Some("credits exhausted".to_string()),
                ..permagent_eval::metrics::TaskResult::new(
                    "t-pass",
                    "classic",
                    permagent_eval::oracle::OracleOutcome::Errored,
                    permagent_eval::cost::CostReading::known(0.01, false, 1),
                )
            }],
        );
        assert!(qual_record.provider_unavailable);
        std::fs::write(
            qualification_sibling_path(&record_path),
            serde_json::to_vec(&vec![qual_record]).unwrap(),
        )
        .unwrap();

        let out_path = dir.path().join("m-regraded.json");
        cmd_regrade(RegradeArgs {
            record: record_path,
            runs_dir,
            tier: "dschat".to_string(),
            out: out_path.clone(),
        })
        .unwrap();

        let qual_out = qualification_sibling_path(&out_path);
        assert!(qual_out.is_file(), "companion .qual.json was not written");
        let records: Vec<RunQualificationRecord> =
            serde_json::from_str(&std::fs::read_to_string(&qual_out).unwrap()).unwrap();
        assert_eq!(records.len(), 1);
        let task = &records[0].tasks[0];
        assert_eq!(task.result, "pass");
        assert!(!task.errored);
        assert!(task.provider_error.is_none());
        assert!(!records[0].provider_unavailable);
    }

    /// A Docker host the judge must never reach in these tests.
    struct NoDockerHost;
    impl permagent_eval::swebench::RemoteExec for NoDockerHost {
        fn run(
            &self,
            command: &str,
            _stdin: Option<&str>,
            _timeout: std::time::Duration,
        ) -> Result<permagent_eval::swebench::RemoteOutput> {
            panic!("the judge reached the Docker host: {command}")
        }
    }

    /// `swe-judge` failing before it has a patch (the harness was killed mid
    /// auto-land and left `.git/index.lock`, so `git add` fails) used to
    /// print and exit 2 with no verdict, so swe-summary read the run as the
    /// agent's failure. It now writes an InfraError verdict keyed to the run.
    #[test]
    fn swe_judge_failing_before_a_patch_still_writes_a_keyed_infra_error_verdict() {
        use permagent_eval::swebench::{load_verdicts, JudgeOutcome};
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp
            .path()
            .join("cheap-django__django-11880-1-0")
            .join("workspace");
        fs::create_dir_all(&ws).unwrap();
        fs::write(ws.join("a.py"), "x = 1\n").unwrap();
        let seed = permagent_eval::runner::seed_git_repo(&ws, "django__django-11880").unwrap();
        fs::write(ws.join("a.py"), "x = 2\n").unwrap();
        fs::write(ws.join(".git").join("index.lock"), "").unwrap();
        let verdicts = tmp.path().join("verdicts");
        let slice = Path::new(env!("CARGO_MANIFEST_DIR")).join("benchmarks/swe-arm-30.yaml");
        let cli = Cli::try_parse_from([
            "permagent-eval",
            "swe-judge",
            "--slice",
            slice.to_str().unwrap(),
            "--instance",
            "django__django-11880",
            "--workspace",
            ws.to_str().unwrap(),
            "--verdict-dir",
            verdicts.to_str().unwrap(),
        ])
        .unwrap();
        let Command::SweJudge(args) = cli.command else {
            panic!("not parsed as swe-judge");
        };
        let cfg = args.host.to_config();
        let (verdict, patch, candidate) = swe_judge_verdict(&args, &cfg, &NoDockerHost);
        assert!(candidate.is_none());
        assert_eq!(
            verdict.outcome,
            JudgeOutcome::InfraError,
            "{:?}",
            verdict.reason
        );
        assert_eq!(verdict.outcome.exit_code(), 2);
        assert!(
            verdict
                .reason
                .as_deref()
                .unwrap_or("")
                .contains("index.lock"),
            "{:?}",
            verdict.reason
        );
        assert!(patch.is_none());
        assert_eq!(
            verdict.run_dir.as_deref(),
            Some("cheap-django__django-11880-1-0")
        );
        assert_eq!(verdict.seed_commit.as_deref(), Some(seed.as_str()));

        record_swe_verdict(&verdicts, &verdict, patch.as_deref(), None).unwrap();
        assert_eq!(load_verdicts(&verdicts), vec![verdict]);
    }

    /// The oracle ceiling baked into task.yaml outlasts the judge's own worst
    /// case, and a smaller explicit one is refused: the runner could only
    /// kill swe-judge, which would then never reach its cleanup.
    #[test]
    fn swe_materialize_oracle_ceiling_outlasts_the_judge() {
        let tmp = tempfile::tempdir().unwrap();
        let slice = Path::new(env!("CARGO_MANIFEST_DIR")).join("benchmarks/swe-arm-30.yaml");
        let parse = |extra: &[&str]| {
            let mut argv = vec![
                "permagent-eval".to_string(),
                "swe-materialize".to_string(),
                "--slice".to_string(),
                slice.to_string_lossy().into_owned(),
                "--out".to_string(),
                tmp.path().join("tasks").to_string_lossy().into_owned(),
                "--instance".to_string(),
                "nonexistent__instance-1".to_string(),
            ];
            argv.extend(extra.iter().map(|a| a.to_string()));
            match Cli::try_parse_from(argv).unwrap().command {
                Command::SweMaterialize(args) => args,
                _ => panic!("not parsed as swe-materialize"),
            }
        };
        // The old default (run cap + 30 min) is below the judge's worst case.
        let err = cmd_swe_materialize(parse(&["--oracle-timeout-secs", "3600"])).unwrap_err();
        assert!(format!("{err:#}").contains("worst case"), "{err:#}");
        let judge = parse(&[]).host.to_config();
        assert!(judge.default_oracle_timeout_secs() > judge.worst_case_secs());
        assert!(judge.worst_case_secs() > judge.run_timeout_secs + 1800);
    }

    /// Lane D2: a report whose `--out` cannot be written lands in the next
    /// location, and the run only errors when none takes it.
    #[test]
    fn d2_a_report_falls_back_when_the_requested_path_is_unwritable() {
        let dir = tempfile::tempdir().unwrap();
        // A file where a parent directory is needed: `create_dir_all` fails.
        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, "x").unwrap();
        let primary = blocker.join("sub").join("report.json");
        let runs = dir.path().join("runs");
        let candidates = report_write_candidates(&primary, &runs);
        assert_eq!(candidates[1], runs.join("report.json"));
        let landed = write_with_fallbacks(&candidates, b"{}").unwrap();
        assert_eq!(landed, runs.join("report.json"));
        assert_eq!(std::fs::read(&landed).unwrap(), b"{}");

        let none = vec![
            blocker.join("a").join("r.json"),
            blocker.join("b").join("r.json"),
        ];
        assert!(write_with_fallbacks(&none, b"{}").is_err());
    }

    #[test]
    fn ab_run_config_points_custom_providers_dir_at_operator_folder() {
        let cli = Cli::try_parse_from([
            "permagent-eval",
            "ab",
            "--tier",
            "local",
            "--knob",
            "after-turn-hold",
        ])
        .unwrap();
        let Command::Ab(args) = cli.command else {
            panic!("expected Ab");
        };
        let cfg = ab_run_config(&args, &[]);
        assert_eq!(
            cfg.custom_providers_dir,
            permagent_eval::runner::operator_custom_providers_dir()
        );
    }
}
