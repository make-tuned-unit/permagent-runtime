//! Goal dispatch engines (#59).
//!
//! `dispatch_goal` selects a worker, then hands the goal to a [`GoalEngine`]
//! chosen by the worker's engine kind. The engine owns *how* a goal is run; the
//! orchestrator owns the card lifecycle (selection, baseline commit, state
//! transitions, completion tracking) around it.
//!
//! Slice 0 extracts the original in-process subagent body verbatim into
//! [`InternalSubagentEngine`]. Slice 1 adds [`ExternalCliEngine`], which spawns
//! an external agentic CLI (Claude Code, Codex) in an isolated git worktree.
//!
//! Every engine satisfies one completion contract: it returns a [`JoinHandle`]
//! that resolves to a [`GoalOutcome`], which the dispatch tracker routes to
//! `handle_goal_completion` (success / retriable failure) or — for `TimedOut` —
//! `handle_goal_timeout` (park as an unblock decision, never a silent retry).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use once_cell::sync::Lazy;
use regex::Regex;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::agents::subagent_handler::{run_subagent_task, OnMessageCallback, SubagentRunParams};
use crate::agents::subagent_task_config::TaskConfig;
use crate::agents::{AgentRunnerConfig, GoosePlatform};
use crate::config::permission::PermissionManager;
use crate::config::search_path::SearchPaths;
use crate::config::{ExtensionConfig, GooseMode};
use crate::conversation::message::{Message, MessageContent};
use crate::icloud::is_cloud_synced_path;
use crate::providers;
use crate::providers::base::Provider;
use crate::recipe::Recipe;
use crate::session::session_manager::SessionType;
use crate::session::SessionManager;
use crate::subprocess::configure_subprocess;

/// Default wall-clock bound for a single external-CLI dispatch. On expiry the
/// goal is PARKED (unblock decision), never retried.
///
/// 2 h (#467): the old 30-min cap killed legitimately long goals (bug audits,
/// large refactors) mid-work. Per-worker override: `timeout_secs` on the
/// worker's agent.yaml entry. Per-goal bounds are a future enhancement,
/// deliberately not this knob.
pub const DEFAULT_EXTERNAL_CLI_TIMEOUT_SECS: u64 = 2 * 60 * 60;

/// dagK Q2: a candidate "worker's plan" message shorter than this cannot be
/// one — it filters bare acknowledgements ("Got it, starting now.") from a
/// genuine stated approach. Applied identically by both engines' plan-capture
/// heuristics ([`worker_first_plan`], [`worker_plan_from_message`]) so a goal
/// dispatched to either one is held to the same honesty bar.
const MIN_PLAN_CHARS: usize = 60;

/// Literal token in an external worker's arg template, replaced with the goal
/// prompt at dispatch time. Everything else passes through verbatim.
pub const PROMPT_TOKEN: &str = "{prompt}";

/// #522 — the worker cannot push. An ephemeral `remote.origin.pushurl`
/// override points its git at this sentinel (an unsupported protocol), so any
/// `git push` from the worker fails deterministically with this string in the
/// error. Permagent itself pushes a goal's commits only in `push_clean_work`,
/// off by default and AFTER the credential scan of those commits
/// (`scan_and_push`) passes — the leak-before-scan window of the post-exit-only
/// guard (#508) is closed: a secret can never reach origin.
pub const PUSH_BLOCK_SENTINEL: &str = "permagent-credential-guard://push-disabled";

/// Standing constraint appended to every external-CLI worker prompt (#522).
/// The pushurl override above is the enforcement; this line keeps the worker
/// from burning its run retrying a push that can never succeed.
pub(crate) const COMMIT_ONLY_BRIEF: &str =
    "\n\nIMPORTANT: Commit your work in this worktree, but do NOT push. \
Pushing from this worktree is disabled — Permagent scans your commits for \
credential-shaped content and keeps them on this goal's branch, on this Mac.";

/// Deterministic dependency facts for the newly isolated worker. Missing
/// dependencies are setup work, never evidence that a stronger model is needed.
fn dependency_setup_brief(worktree: &Path) -> String {
    if !worktree.join("package.json").is_file() {
        return String::new();
    }
    let manager = super::developer::verify::detect_node_package_manager(worktree);
    let installed = which::which(manager).is_ok();
    let runner = if installed {
        manager.to_string()
    } else if super::developer::verify::node_manager_uses_corepack(manager) {
        format!("corepack {manager}")
    } else {
        return format!("\n\nDEPENDENCY PREFLIGHT: This Node worktree uses {manager}, but its executable is missing from PATH. Repair the package-manager setup before running checks or editing application code. This is an environment blocker, not a coding failure; do not repeat failing commands or escalate the model.");
    };
    let setup = match manager {
        "npm" if worktree.join("package-lock.json").is_file() => format!("{runner} ci"),
        "pnpm" => format!("{runner} install --frozen-lockfile"),
        "bun" => format!("{runner} install --frozen-lockfile"),
        _ => format!("{runner} install"),
    };
    let dependencies = if worktree.join("node_modules").is_dir() {
        "node_modules is present; inspect relevant installed framework documentation before editing.".to_string()
    } else {
        format!("node_modules is absent in this isolated worktree. Run `{setup}` here before checks and before reading framework docs under node_modules. If installation fails, report the exact environment blocker without repeated code-search/model retries.")
    };
    format!("\n\nDEPENDENCY PREFLIGHT: Package-manager command: `{runner}`. {dependencies} Run package scripts with `{runner} run <script>`. Preserve the declared package manager and lockfiles; do not share mutable node_modules through a symlink to another checkout.")
}

/// Lane Y9: name the worker's worktree as its ONE writable root, in the prompt
/// as well as in the enforcement.
///
/// The enforcement is `security::write_jail`'s goal-worker jail (a refusal that
/// names this same path). A model that is told the boundary up front does not
/// have to discover it by being refused: A12's fx07 and A14's fx05/fx07 each
/// edited the project checkout by absolute path FIRST and the worktree second,
/// leaving a dirty trunk that then blocked their own goal from landing.
pub(crate) fn worktree_scope_brief(worktree: &Path) -> String {
    format!(
        "EXECUTION DIRECTORY / WRITABLE ROOT: {} — this worktree is the ONLY directory you may create, edit, \
         delete or commit files in, and it is where your goal branch is checked out. Read \
         anywhere you like, but never write outside it: the project checkout is NOT yours to \
         touch, and a stray write or commit there blocks your own work from landing. Your \
         shell already starts in this worktree and relative paths resolve there. \
         Any Project root or Working directory named in the original task below is source-reference \
         context, not your execution directory. Resolve repository-relative paths for reads, edits, \
         dependency setup, tests and commits against this execution directory. Do not cd to the \
         source checkout to run those operations.",
        worktree.display()
    )
}

/// Lean profile only: the response format, repeated in the task message (not
/// just the system prompt) with an example, the way mini-swe-agent's instance
/// template does. With it only in the system prompt, the worker still sent
/// bare tool calls on ~60% of steps (r44-parity-b, 2026-10-31).
pub(crate) const LEAN_RESPOND_BRIEF: &str = "\n\n## How to respond\n\
This is an interactive process: you think, run at least one command, see the result, then think \
and run your next command(s). Every response MUST contain:\n\
1. A THOUGHT: what the last result showed, what you now believe about the cause, and what you \
will do next and why.\n\
2. At least one tool call. Independent commands (searching several files, reading different \
parts of the code) can go in the same response.\n\n\
Example of a correct response:\n\
THOUGHT: The traceback ends in `parse_args`, but the value is already wrong when it arrives \
there, so the bug is upstream. I'll find every caller of `parse_args` and read the one the \
issue's example goes through.\n\
[tool calls: shell `grep -rn \"parse_args(\" src/`, shell `sed -n 1,80p src/cli.py`]";

/// The task part of an in-process goal worker's first message: the brief as
/// dispatched, then the worktree's codebase map, then [`COMMIT_ONLY_BRIEF`].
/// The lean profile (`PERMAGENT_WORKER_PROFILE=lean`) leaves the map out; the
/// brief (and the task text it carries) is passed through unchanged either way.
pub(crate) fn worker_task_body(instructions: &str, code_map: &str, lean: bool) -> String {
    if lean {
        format!("{instructions}{COMMIT_ONLY_BRIEF}{LEAN_RESPOND_BRIEF}")
    } else {
        format!("{}{}{}", instructions, code_map, COMMIT_ONLY_BRIEF)
    }
}

/// Assemble the actual in-process prompt. The passive editor has confined
/// file tools and a host checkpoint. Its owner-bound instructions already
/// describe the applicable check and completion contract.
fn internal_worker_prompt(
    instructions: &str,
    worktree: &Path,
    environment: &str,
    code_map: &str,
    lean: bool,
    concise_override: Option<&str>,
    passive_advisory: bool,
) -> String {
    if passive_advisory {
        return format!(
            "EXECUTION DIRECTORY: {}. Use the provided file tools in this worktree.\n\n{}",
            worktree.display(),
            instructions
        );
    }
    scoped_worker_prompt(
        &worker_task_body(instructions, code_map, lean),
        worktree,
        environment,
        concise_override,
    )
}

const WORKER_CONCISE_ENV: &str = "PERMAGENT_WORKER_CONCISE_V1";
const WORKER_CONCISE_INSTRUCTION: &str = "Keep planning and progress narration concise. State the next action and why it is needed once; do not repeat unchanged plans, task text, or observations. During repair, address the supplied supported findings first and reuse prior evidence when it still applies to the current candidate. Preserve necessary code, tool arguments, diagnostics, and test evidence in full. Investigate any unresolved issue and complete the required checks; brevity is not a reason to skip work or claim success.";

/// Put the actual execution directory before any preserved task paths. The
/// original contract remains byte-for-byte task data, not a cwd override.
/// `environment` is [`worker_environment_block`]'s output: it sits between
/// the scope brief and the task, so before the codebase map the task carries.
///
/// Only goal-worker spawn paths call this constructor, including redispatch.
/// Keep the existing body intact and opt in only to the exact value `1`.
/// An external worker may receive an already-treated brief from its parent;
/// do not repeat that instruction if it renders another worker prompt.
fn scoped_worker_prompt(
    instructions: &str,
    worktree: &Path,
    environment: &str,
    concise_override: Option<&str>,
) -> String {
    let mut prompt = format!(
        "{}{}\n\n{}",
        worktree_scope_brief(worktree),
        environment,
        instructions
    );
    if concise_override == Some("1") && !prompt.contains(WORKER_CONCISE_INSTRUCTION) {
        prompt.push_str("\n\n");
        prompt.push_str(WORKER_CONCISE_INSTRUCTION);
    }
    prompt
}

/// K3: the brief's ENVIRONMENT section for a worktree the host bootstrapped
/// ([`super::worktree_env::bootstrap_worktree`]), as `"\n\n<section>"`. The
/// older Node preflight ("run `npm ci` here yourself") is kept only when the
/// root Node project was NOT prepared, so the two never contradict.
#[allow(dead_code)]
pub(crate) fn worker_environment_block(
    report: &super::worktree_env::EnvironmentReport,
    worktree: &Path,
) -> String {
    worker_environment_block_for(report, worktree, &[])
}

/// 2026-09-29 (M2): [`worker_environment_block`] for a goal whose likely
/// files are known ([`goal_likely_files`]). The Node preflight ("run `npm ci`
/// here") and the Environment section's description of other ecosystems'
/// projects appear only when the goal's files are in that ecosystem, or when
/// nothing is known yet (`likely_files` empty or naming no ecosystem). b0
/// sphinx: a karma `package.json` made every brief of a Python fix say "run
/// `npm ci`", which failed, three attempts running.
pub(crate) fn worker_environment_block_for(
    report: &super::worktree_env::EnvironmentReport,
    worktree: &Path,
    likely_files: &[String],
) -> String {
    let relevant =
        super::worktree_env::ecosystems_of_paths(likely_files.iter().map(String::as_str));
    let relevant = (!relevant.is_empty()).then_some(relevant);
    // 2026-09-29 (b1 forensics, django-11964): with the goal's files not
    // known, a repository that is ALSO another language's project (Django
    // ships a `package.json` for its JS tests) is not told to `npm install`:
    // that created an untracked 3,197-line lockfile which was committed and
    // blew the review window. A Node-only repository still gets it.
    let node_relevant = match relevant.as_ref() {
        Some(set) => set.contains(&super::worktree_env::Ecosystem::Node),
        None => !root_has_non_node_project(worktree),
    };
    let preflight = if report.node_ready() || !node_relevant {
        String::new()
    } else {
        dependency_setup_brief(worktree)
    };
    format!(
        "\n\n{}{}",
        report.brief_section_for(relevant.as_ref()),
        preflight
    )
}

/// Whether `worktree`'s root is also a project of a language other than Node
/// (a Python, Rust or Go marker next to its `package.json`).
fn root_has_non_node_project(worktree: &Path) -> bool {
    [
        "pyproject.toml",
        "setup.py",
        "setup.cfg",
        "requirements.txt",
        "tox.ini",
        "Cargo.toml",
        "go.mod",
    ]
    .iter()
    .any(|marker| worktree.join(marker).is_file())
}

/// 2026-09-29 (M2/M5): the environment part of a goal worker's brief —
/// [`worker_environment_block_for`] with the goal's likely files, then
/// [`acceptance_commands_block`] for the commands the task names, checked
/// against the PATH this worktree's worker will have.
pub(crate) async fn worker_environment_brief(
    task: &GoalTask,
    report: &super::worktree_env::EnvironmentReport,
    worktree: &Path,
) -> String {
    #[cfg(not(windows))]
    let login_path = super::developer::shell::shared_login_path()
        .get()
        .await
        .map(|p| p.to_string());
    #[cfg(windows)]
    let login_path: Option<String> = None;
    format!(
        "{}{}",
        worker_environment_block_for(report, worktree, &goal_likely_files(task)),
        acceptance_commands_block(&task.instructions, worktree, login_path.as_deref(), report)
    )
}

/// Path-like tokens with a source or manifest extension.
static LIKELY_PATH_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?:^|[\s`'(\[])((?:[\w.-]+/)*[\w.-]+\.[A-Za-z]{1,6})\b").expect("static regex")
});

/// 2026-09-29 (M2): the files a goal is likely to change: the planner's
/// identifier scan, plus every source-file path in the goal's instructions
/// (the goal text, the previous attempt's diff). Manifests and the previous
/// attempt's list of files it merely READ do not count: b0 sphinx's third
/// attempt read `package.json`, which says nothing about what the fix
/// touches. Empty when nothing is known.
pub(crate) fn goal_likely_files(task: &GoalTask) -> Vec<String> {
    likely_files_from(
        task.code_map
            .as_ref()
            .map(|request| request.planner_files.as_slice())
            .unwrap_or_default(),
        &task.instructions,
    )
}

pub(crate) fn likely_files_from(planner_files: &[String], instructions: &str) -> Vec<String> {
    let mut files: Vec<String> = planner_files.to_vec();
    for line in instructions.lines().filter(|line| {
        !line
            .trim_start()
            .starts_with("Files the previous attempt read")
    }) {
        for caps in LIKELY_PATH_RE.captures_iter(line) {
            let path = caps[1].trim_matches('.').to_string();
            if super::worktree_env::source_ecosystem_for_path(&path).is_some()
                && !files.contains(&path)
            {
                files.push(path);
            }
        }
    }
    files
}

/// 2026-09-29 (M5): the commands the task names, checked against the PATH
/// this worktree's worker will have (the prepared environment first — its
/// planned entries while the install is still running — then the login
/// PATH). A command that runs as written is not mentioned; a rewrite to an
/// equivalent that exists is stated; a command whose program cannot be found
/// is named as NOT something the worker must make pass. Empty when there is
/// nothing to say.
pub(crate) fn acceptance_commands_block(
    instructions: &str,
    worktree: &Path,
    login_path: Option<&str>,
    report: &super::worktree_env::EnvironmentReport,
) -> String {
    use super::developer::verify::{commands_named_in, ground_command, GroundedCommand};
    use super::worktree_env::{Ecosystem, ProjectOutcome, ReportState};
    // The brief's own "dropped" line names its commands; do not announce them
    // a second time.
    let instructions = instructions
        .lines()
        .filter(|line| {
            !line
                .trim_start()
                .starts_with(super::dispatch_brief::DROPPED_CRITERIA_LINE_PREFIX)
        })
        .collect::<Vec<_>>()
        .join("\n");
    let commands = commands_named_in(&instructions);
    if commands.is_empty() {
        return String::new();
    }
    // U4: a command of an ecosystem whose bootstrap failed here is dropped
    // (the S2 rule, `criterion_drop_reason`), not handed to the worker.
    let bootstrap_failed = |ecosystem: Ecosystem| {
        report.projects.iter().any(|p| {
            p.ecosystem == ecosystem
                && matches!(
                    p.outcome,
                    ProjectOutcome::Failed { .. } | ProjectOutcome::Blocked(_)
                )
        })
    };
    let no_changed_files = std::collections::BTreeSet::new();
    let mut dropped: Vec<String> = Vec::new();
    let activation = super::worktree_env::process_activation(worktree);
    let inherited = std::env::var("PATH").ok();
    let path_value = activation
        .as_ref()
        .map(|a| a.child_env(login_path.or(inherited.as_deref())))
        .and_then(|env| env.into_iter().find(|(k, _)| k == "PATH").map(|(_, v)| v))
        .or_else(|| login_path.map(str::to_string))
        .or(inherited);
    // While the install runs, the environment's own programs do not exist
    // yet; do not call them missing.
    let python_pending = report.state == ReportState::Installing
        && report
            .projects
            .iter()
            .any(|p| p.ecosystem == Ecosystem::Python);
    let resolves = |program: &str| {
        (python_pending
            && matches!(
                program,
                "python" | "python3" | "pip" | "pip3" | "pytest" | "py.test"
            ))
            || super::worktree_env::resolve_program(program, path_value.as_deref(), worktree)
                .is_some()
    };
    let mut lines: Vec<String> = Vec::new();
    // AI4: the commands as criteria, so a bare whole-suite one can be judged
    // against the targeted ones beside it.
    let as_criteria: Vec<String> = commands.iter().map(|c| format!("run `{c}`")).collect();
    for (command, as_criterion) in commands.iter().zip(&as_criteria) {
        if let Some(reason) = super::developer::verify::criterion_drop_reason(
            as_criterion,
            &no_changed_files,
            &bootstrap_failed,
        )
        .or_else(|| {
            super::developer::verify::whole_suite_superseded_reason(as_criterion, &as_criteria)
        }) {
            dropped.push(reason);
            continue;
        }
        if let Some(note) =
            super::developer::verify::whole_suite_scope_note(as_criterion, &as_criteria)
        {
            lines.push(format!(
                "- `{command}` runs the whole suite: {note}, and run that check instead."
            ));
        }
        match ground_command(command, &resolves) {
            GroundedCommand::Runnable => {}
            GroundedCommand::Rewritten {
                command: rewritten,
                note,
            } => lines.push(format!(
                "- `{command}` cannot run here as written ({note}): run `{rewritten}` instead; \
                 it checks the same thing."
            )),
            GroundedCommand::Unrunnable { reason, .. } => lines.push(format!(
                "- `{command}` is UN-RUNNABLE here: {reason}. It is not something you must make \
                 pass — do not spend turns trying to make it run; say in your report that it \
                 could not run, and why."
            )),
        }
    }
    if let Some(line) = super::dispatch_brief::dropped_criteria_line(&dropped) {
        lines.push(line.trim_end().to_string());
    }
    if lines.is_empty() {
        return String::new();
    }
    format!(
        "\n\nCOMMANDS IN YOUR TASK, CHECKED AGAINST THIS WORKTREE'S PATH BY THE HOST:\n{}",
        lines.join("\n")
    )
}

/// Compose the ephemeral `GIT_CONFIG_*` env pairs injected into the worker's
/// process (#523 hooks pattern): the push block is unconditional; the
/// work-base hooks are added when available. The user's repo config is never
/// touched.
///
/// Every git process below the worker inherits the pairs, including those its
/// test suite starts in other repositories. A plain `core.hooksPath` pair would
/// run the hooks there too: they would overwrite this goal's record with foreign
/// commits, and that repository's own hooks would not run. So the pair is a
/// conditional include, which git follows only for the goal worktree's git dir,
/// of the config file that sets `core.hooksPath` ([`install_work_base_hooks`]).
pub(crate) fn worker_git_env(hooks_dir: Option<&PathBuf>) -> Vec<(String, String)> {
    let mut pairs = vec![(
        "remote.origin.pushurl".to_string(),
        PUSH_BLOCK_SENTINEL.to_string(),
    )];
    if let Some((dir, git_dir)) = hooks_dir.and_then(|dir| Some((dir, dir.parent()?))) {
        pairs.push((
            format!(
                "includeIf.gitdir:{}.path",
                escape_gitdir_pattern(&git_dir.to_string_lossy())
            ),
            work_base_hooks_config(dir).to_string_lossy().into_owned(),
        ));
    }
    pairs
}

/// `path` as a `gitdir:` condition that matches only itself: git reads the
/// condition as a wildcard pattern.
fn escape_gitdir_pattern(path: &str) -> String {
    let mut pattern = String::with_capacity(path.len());
    for c in path.chars() {
        if matches!(c, '\\' | '*' | '?' | '[' | ']') {
            pattern.push('\\');
        }
        pattern.push(c);
    }
    pattern
}

/// The [`GoalOutcome::Failed`] text for an in-process worker whose reply loop
/// ended at its turn cap (`subagent_task_config::DEFAULT_SUBAGENT_MAX_TURNS`)
/// with the attempt unfinished. The run itself only reports a bare runtime
/// failure for that stop, the same one every unclassified failure gets, so
/// [`InternalSubagentEngine`] substitutes this exact text when the run's last
/// message was the loop's own turn-cap notice. `orchestrator`'s checkpoint
/// reason matches on it. Worded to trip none of the orchestrator's
/// failure-text classifiers (it is neither a transport failure nor a wall
/// ceiling), so retry routing is unchanged.
pub const TURN_CAP_FAILURE: &str = "worker stopped at its turn cap with the attempt unfinished";

/// The [`GoalOutcome::Failed`] text for an in-process worker that reached a
/// turn-budget progress check without recent progress (no file edit or
/// passing check in its last few turns — `after_turn::WorkerTurnBudget`),
/// so its budget was not extended. `orchestrator`'s checkpoint reason tags
/// it `stalled`. Like [`TURN_CAP_FAILURE`], it trips none of the
/// orchestrator's failure-text classifiers.
pub const STALLED_FAILURE: &str =
    "worker stopped at a turn-budget progress check with no recent progress";

/// Stable marker for an applied route rejected before the worker's first
/// inference request. The orchestrator uses this narrowly to classify the
/// failure as transient infrastructure and avoid counting a no-send dispatch
/// as a zero-progress worker attempt.
pub(crate) const APPLIED_ROUTE_STALE_FAILURE_PREFIX: &str = "applied_route_stale:";

pub(crate) fn applied_route_stale_failure(reason: impl AsRef<str>) -> String {
    format!("{APPLIED_ROUTE_STALE_FAILURE_PREFIX} {}", reason.as_ref())
}

pub(crate) fn is_applied_route_stale_failure(error: &str) -> bool {
    error.starts_with(APPLIED_ROUTE_STALE_FAILURE_PREFIX)
}

/// The failure text a turn-limit stop maps to, when `msg` is the reply
/// loop's own stop notice ([`crate::agents::agent::MAX_TURNS_REACHED_TEXT`]
/// or [`crate::agents::agent::MAX_TURNS_STALLED_TEXT`]).
fn turn_stop_failure(msg: &Message) -> Option<&'static str> {
    if msg.role != rmcp::model::Role::Assistant {
        return None;
    }
    let text = msg.as_concat_text();
    if text == crate::agents::agent::MAX_TURNS_REACHED_TEXT {
        Some(TURN_CAP_FAILURE)
    } else if text == crate::agents::agent::MAX_TURNS_STALLED_TEXT {
        Some(STALLED_FAILURE)
    } else {
        None
    }
}

/// The failure text an in-process run reports: the turn-stop text when its
/// last message was a turn-limit stop notice, otherwise the run's own error.
fn internal_run_failure_text(error: String, turn_stop: Option<&'static str>) -> String {
    match turn_stop {
        Some(text) => text.to_string(),
        None => error,
    }
}

/// Terminal outcome of a dispatched goal, produced by every engine.
#[derive(Debug)]
pub enum GoalOutcome {
    /// Worker finished cleanly; the work product is in the working dir.
    /// Carries deterministic verification evidence (commit SHAs, diffstat,
    /// push target, worker summary); every engine runs in a worktree and
    /// produces it.
    Success(Option<GoalEvidence>),
    /// Retriable failure within budget — routes through the existing
    /// budget/retry logic in `handle_goal_completion`.
    Failed(String),
    /// The worker exceeded its time bound. Routes to an unconditional PARK
    /// (`handle_goal_timeout`) — never a silent retry.
    TimedOut { secs: u64 },
    /// The worker's committed changes contain credential-shaped content (#508).
    /// A terminal, non-retriable block: parks the goal for human attention with
    /// the offending file + pattern, so a re-dispatch can't just re-leak. Carries
    /// the human-readable block reason.
    Blocked { reason: String },
}

/// E2b (Round E, coding-harness excellence loop): the run's remaining
/// wall-clock budget was too small to safely start another attempt, so the
/// attempt loop refused rather than starting work almost certain to be
/// killed mid-way by the outer headless-drain timeout. An honest outcome —
/// see [`wall_budget_exhausted_outcome`].
///
/// Deliberately NOT a new [`GoalOutcome`] variant: `GoalOutcome` is matched
/// exhaustively at call sites outside this lane's file boundary
/// (`orchestrator.rs`'s `handle_goal_completion`/`handle_goal_timeout`,
/// `supervised_cli.rs`'s dispatch/test code) — adding a variant there would
/// force non-exhaustive-match compile breaks in files this lane does not
/// own and was told not to touch. This type is the honest record; wiring it
/// into the live attempt/retry loop (which lives in those same
/// out-of-boundary files) is next-lane work — see this lane's report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WallBudgetExhausted {
    /// Human-readable reason naming the remaining/needed wall time.
    pub reason: String,
    /// What state the goal's prior work was left in, using the SAME
    /// `"landed_on_trunk"` / `"left_in_working_tree"` vocabulary E1's
    /// landing-outcome receipt uses (see
    /// `goal_landing::LandOutcome::trunk_state`) — `None` when no prior
    /// attempt this run ever produced anything to describe.
    pub partial_state: Option<String>,
}

/// E2b: whether a headless goal run may start ANOTHER attempt — a retry, a
/// redispatch, or another pass of a hold-recheck loop — given how much
/// wall-clock budget remains (derived from `PERMAGENT_HEADLESS_DRAIN_SECS` /
/// the harness timeout the driver injects) and how long the LAST attempt
/// actually took.
///
/// Refuses when `remaining < last_attempt * 1.2`. The 20% margin is
/// deliberately conservative, not a tight "just barely fits" bound: an
/// attempt whose remaining budget is close to (but nominally above) the
/// last attempt's own duration is more likely to be killed mid-work by the
/// outer timeout than to land cleanly, and a silently-killed attempt is
/// strictly worse than refusing up front — it burns the same wall time AND
/// leaves no honest receipt of what happened (F9's fx01/fx04/fx07/fx09
/// forensics: every one of those runs "idled out its wall-clock cap" with
/// no structured signal of why). `>=` at the boundary (not `>`) so an
/// attempt whose remaining budget is EXACTLY 1.2x the last one's duration is
/// permitted, not refused.
pub fn wall_budget_permits_another_attempt(remaining: Duration, last_attempt: Duration) -> bool {
    remaining >= last_attempt.mul_f64(1.2)
}

/// Format a [`Duration`] as whole seconds for a human-readable receipt —
/// deliberately coarse (this reason text is read by a person or an
/// after-the-fact log scan, never re-parsed for a decision).
fn format_wall_secs(d: Duration) -> String {
    format!("{}s", d.as_secs())
}

/// Build the honest [`WallBudgetExhausted`] outcome once
/// [`wall_budget_permits_another_attempt`] has refused. `partial_state`
/// should be the goal's current `landed_on_trunk` / `left_in_working_tree`
/// receipt (`goal_landing::LandOutcome::trunk_state`) when a prior attempt
/// this run produced one, so a reader can see at a glance whether the
/// refused retry cost any real work or not.
pub fn wall_budget_exhausted_outcome(
    remaining: Duration,
    last_attempt: Duration,
    partial_state: Option<String>,
) -> WallBudgetExhausted {
    let needed = last_attempt.mul_f64(1.2);
    let reason = format!(
        "wall budget exhausted: {} remaining, the last attempt took {} (need >= {} at the \
         20% margin) — refusing to start another attempt rather than risk a silent timeout \
         mid-work; {}",
        format_wall_secs(remaining),
        format_wall_secs(last_attempt),
        format_wall_secs(needed),
        match &partial_state {
            Some(state) => format!("prior work is {state}"),
            None => "no prior attempt this run produced committed work".to_string(),
        }
    );
    WallBudgetExhausted {
        reason,
        partial_state,
    }
}

/// Deterministic proof-of-work captured at goal completion, persisted to the
/// goal card and surfaced in the Decision Inbox Evidence panel + the
/// Discuss-with-Henry context. Every field is derived from git in the worker's
/// own worktree (or the worker's stdout) — zero LLM, zero guessing. This is the
/// evidence a reviewer needs to trust a dispatched goal without manually
/// running git against the (stale) local main.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct GoalEvidence {
    /// Absolute path to the isolated worktree the worker committed in.
    pub worktree_path: String,
    /// Dispatch-time HEAD the work was branched off (the diff baseline).
    pub baseline_commit: String,
    /// The worktree's HEAD when this evidence was collected: the commit that the
    /// credential scan, the checks, the push and the landing act on. The last
    /// commit the in-worktree hook recorded for the worker (#531) only bears
    /// witness ([`work_missing_from_head`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_commit: Option<String>,
    /// Fix (#523): the worker's TRUE base — the parent of its FIRST commit,
    /// captured by an in-worktree git hook (re-captured on rebase). This is the
    /// commit the worker actually forked onto AFTER any pull/fast-forward, so
    /// `work_base_commit..head_commit` is the worker's own work — correct for N
    /// commits and robust to fast-forward/rebase after dispatch — plus whatever
    /// it merged after its first commit.
    /// The dispatch `baseline_commit` is a stale project-root snapshot and must NOT
    /// be used on its own to anchor verification. If the daemon made the
    /// attempt's first commit, teardown can supply its directly observed,
    /// verified checkpoint parent. Without either observation this is `None`, and
    /// so it is when `head_commit` lacks work of the run: the verifier then
    /// records Uncertain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_base_commit: Option<String>,
    /// Commits the worker produced (`baseline..HEAD`), newest first, as
    /// `"<short-sha> <subject>"`. Empty when the worker committed nothing.
    #[serde(default)]
    pub commits: Vec<String>,
    /// `git diff --stat baseline..HEAD`, truncated. Human-readable diffstat.
    #[serde(default)]
    pub diffstat: String,
    pub files_changed: u32,
    pub insertions: u32,
    pub deletions: u32,
    /// Remote ref the work was pushed to (e.g. `"origin/main"`), or `None`
    /// when the commits are not pushed (the default) or there are none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub push_target: Option<String>,
    /// Tail of the worker's own stdout — its final summary of what it did
    /// (Layer 2a self-report). Empty if the worker printed nothing.
    #[serde(default)]
    pub worker_summary: String,
    /// dagK Q2: the worker's own stated plan, if it gave one — the FIRST
    /// plan-shaped assistant turn, not the closing one ([`worker_summary`] is
    /// that). Carrier-only: deliberately `#[serde(skip)]` because this rides
    /// inside `GoalEvidence` purely to get the text from the engine (which
    /// owns the raw stdout/message stream) to the orchestrator's completion
    /// tracker (which owns the card write) — the tracker persists it to its
    /// OWN `worker_plan` metadata key via `cards::set_goal_worker_plan`, never
    /// into the `dispatch_evidence` blob this struct otherwise serializes to.
    /// `None` when no turn ever qualified; the UI then shows nothing rather
    /// than a guess.
    #[serde(skip)]
    pub worker_plan: Option<Box<str>>,
    /// Fix A (#505): `true` when the diff/diffstat git command itself FAILED
    /// (non-zero exit / could not run) while collecting evidence — e.g. the
    /// baseline was unreachable. Distinguishes a git ERROR from a genuine empty
    /// diff so `files_changed == 0` is never silently trusted as "no work".
    #[serde(default)]
    pub diff_errored: bool,
}

/// Per-goal data handed to an engine. Engine-specific capabilities (provider,
/// session manager, CLI binary) live on the engine struct, not here.
pub struct GoalTask {
    pub start_permit: Option<crate::goal_attempts::StartPermit>,
    pub card_title: String,
    /// Fully-formatted goal instructions (goal / description / project / root).
    pub instructions: String,
    pub working_dir: PathBuf,
    /// Repo HEAD at dispatch time (recorded by the orchestrator). The external
    /// engine branches a worktree off this; `None` when the working dir is not
    /// a git repo (external dispatch then fails fast).
    pub baseline_commit: Option<String>,
    pub timeout: Duration,
    /// Best-effort progress events consumed by the orchestrator's receipt
    /// tracker. External workers emit one event for every stdout read; engines
    /// without a byte stream leave this unused.
    pub output_tx: Option<mpsc::UnboundedSender<WorkerOutputEvent>>,
    /// Chat / orchestrator session that dispatched this goal, when known.
    /// Internal subagent engines record it as `sessions.parent_session_id` so
    /// cost rolls up to the parent. `None` for headless / auto-dispatch with
    /// no parent session in scope.
    pub parent_session_id: Option<String>,
    /// Stable card/goal identity from the dispatching orchestrator. External
    /// workers receive it through [`crate::session::GOAL_ID_ENV`].
    pub goal_id: Option<String>,
    /// Durable budget identity of the dispatching parent turn. Workers inherit
    /// this value so their spend remains in the same task after restart.
    pub budget_task_id: Option<String>,
    /// Explicit worker billing classification copied from the roster's
    /// canonical `cost_tier` field. This is
    /// intentionally independent of provider/bin names: generic external
    /// CLIs are admitted only when this parses as local_free or subscription.
    pub billing_class: Option<crate::config::agent_identity::WorkerBillingClass>,
    /// Configured identity of the selected external runtime. These values are
    /// observational routing metadata, not a source for billing inference.
    pub provider: Option<String>,
    pub model: Option<String>,
    pub cli_identity: Option<String>,
    /// The dispatching goal's project. External-CLI workers get a read-only MCP
    /// bridge ([`super::goal_context_mcp`]) scoped to exactly this id — it is
    /// the whole enforcement boundary, so it is carried explicitly rather than
    /// re-derived inside the engine from a working dir that may be a worktree.
    /// `None` leaves the worker with no bridge, as before.
    pub project_id: Option<String>,
    /// What the worker's codebase map needs besides its worktree. The map is
    /// built from the worktree right after it is cut
    /// ([`worktree_code_map_section`]) — per dispatch, never reused from an
    /// earlier build — and appended to the task. `None`: no map section.
    pub code_map: Option<WorkerMapRequest>,
}

impl GoalTask {
    /// Lane N: the task of a best-of partner attempt — the same brief, seed,
    /// time bound, identities and budget task as `self`, and nothing of the
    /// first attempt's run: no progress channel (the receipt tracker belongs
    /// to the primary), so the engine cuts its own fresh worktree off the same
    /// baseline and opens its own session.
    pub fn independent_copy(&self) -> Result<GoalTask, &'static str> {
        if self.start_permit.is_some() {
            return Err("native best-of partner requires its own prepared attempt claim; primary permit cannot be reused");
        }
        Ok(GoalTask {
            start_permit: None,
            card_title: self.card_title.clone(),
            instructions: self.instructions.clone(),
            working_dir: self.working_dir.clone(),
            baseline_commit: self.baseline_commit.clone(),
            timeout: self.timeout,
            output_tx: None,
            parent_session_id: self.parent_session_id.clone(),
            goal_id: self.goal_id.clone(),
            budget_task_id: self.budget_task_id.clone(),
            billing_class: self.billing_class,
            provider: self.provider.clone(),
            model: self.model.clone(),
            cli_identity: self.cli_identity.clone(),
            project_id: self.project_id.clone(),
            code_map: self.code_map.clone(),
        })
    }
}

/// What a goal worker's map needs besides the worktree itself. Built by the
/// orchestrator at dispatch from the goal card; rendered by the engine once
/// the worktree exists (`code_map::worker_code_map_block`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkerMapRequest {
    pub project_id: String,
    /// The goal's title and description.
    pub goal_text: String,
    /// Files the planner's identifier scan found (relative to the project
    /// root), from `roadmap_planning.planner_complexity_signals`.
    pub planner_files: Vec<String>,
    /// The identifiers that scan resolved.
    pub planner_identifiers: Vec<String>,
    /// The file a skipped planner's decision rested on
    /// (`roadmap_planning.planner_skipped.target`) and, in a few words, why —
    /// it leads the worker's "Start here" list. Also in `planner_files`.
    pub planner_target: Option<(String, String)>,
    /// Compact worker profile bounds `(max_lines, max_chars)`; `None` for the
    /// default profile.
    pub compact_bounds: Option<(usize, usize)>,
}

/// The worker's codebase-map section, built from `worktree` — the tree it
/// will edit — at spawn: `"\n\n<block>"`, or empty when the task carries no
/// map request. The block is always present for a goal dispatch: a map, the
/// stored fallback, or one line saying there is none and why.
pub(crate) async fn worktree_code_map_section(task: &GoalTask, worktree: &Path) -> String {
    match &task.code_map {
        Some(request) => format!(
            "\n\n{}",
            super::code_map::worker_code_map_block(request, worktree).await
        ),
        None => String::new(),
    }
}

/// Timestamped evidence that an external worker produced stdout. The timestamp
/// is captured at the read boundary so a queued event still records when the
/// worker first became observable, rather than when the database write ran.
#[derive(Debug, Clone)]
pub struct WorkerOutputEvent {
    pub observed_at: String,
}

/// What an engine returns once the goal is spawned: a stable run identifier
/// (recorded in card metadata as the worker session id), the join handle the
/// tracker awaits, a [`GoalKill`] handle the cancel path uses to stop the
/// worker on demand (#490), and — for steerable workers — a [`SteerHandle`]
/// the orchestrator can use to inject a mid-run correction.
pub struct DispatchedWork {
    pub run_id: String,
    /// OS pid for an external CLI, persisted before the tracker starts.
    pub process_id: Option<u32>,
    pub join: JoinHandle<GoalOutcome>,
    pub kill: GoalKill,
    /// `Some` only for claude external-CLI workers (the one engine with a
    /// bidirectional stdin protocol today). `None` = not steerable; the steer
    /// tool reports that honestly instead of pretending.
    pub steer: Option<std::sync::Arc<SteerHandle>>,
    /// `(provider, model)` the engine actually built for this attempt, when it
    /// chose one itself (the internal engine). `None` for external workers,
    /// which own their model flag. Recorded on the card as `served_models`.
    pub served_model: Option<(String, String)>,
}

/// Worker resources with no provider/tool/child execution yet. The native
/// orchestrator finalizes the exact claim before consuming this start gate.
pub struct PreparedWork {
    pub run_id: String,
    #[allow(clippy::type_complexity)] // boxed one-shot start gate
    pub(crate) start: Option<
        Box<
            dyn FnOnce() -> futures::future::BoxFuture<'static, Result<DispatchedWork, String>>
                + Send,
        >,
    >,
    pub(crate) cleanup: Option<PreparedCleanup>,
}

pub(crate) struct PreparedCleanup {
    repo: PathBuf,
    pub(crate) worktree: Option<PathBuf>,
    pub(crate) baseline: Option<String>,
    /// D2: true only after this attempt's own `create_goal_worktree` returned
    /// Ok. A failed-prepare cleanup never touches a path unless this is set,
    /// so a pre-existing directory at the predicted path (id collision) is safe.
    pub(crate) created: bool,
    session_id: String,
    manager: Option<Arc<SessionManager>>,
    permit: Option<crate::goal_attempts::StartPermit>,
    crossed: std::sync::atomic::AtomicBool,
    kill: Arc<std::sync::Mutex<GoalKill>>,
}

impl PreparedCleanup {
    pub(crate) fn new(
        repo: PathBuf,
        session_id: String,
        manager: Option<Arc<SessionManager>>,
        permit: Option<crate::goal_attempts::StartPermit>,
    ) -> Self {
        Self {
            repo,
            worktree: None,
            baseline: None,
            created: false,
            session_id,
            manager,
            permit,
            crossed: std::sync::atomic::AtomicBool::new(false),
            kill: Arc::new(std::sync::Mutex::new(GoalKill::None)),
        }
    }
    fn kill_owned(&self) {
        if let Ok(kill) = self.kill.lock() {
            kill.kill();
        }
    }
    async fn discard(self, cancelled: bool) {
        self.discard_with(cancelled, false).await;
    }

    /// D2 (2026-10-19): the prepare step bailed AFTER this attempt created
    /// its worktree. No worker ran, so nothing in the worktree is work
    /// product (the pristine-only guard in [`Self::discard`] exists to protect
    /// a candidate, and there is none): remove the worktree and its
    /// `goal/<session>` branch, and nothing else. Returns the sentence
    /// appended to the attempt's error.
    async fn discard_failed_prepare(self) -> Option<String> {
        self.discard_with(false, true).await
    }

    async fn discard_with(self, cancelled: bool, failed_prepare: bool) -> Option<String> {
        let mut note: Option<String> = None;
        let mut started = self.crossed.load(std::sync::atomic::Ordering::SeqCst);
        if let Some(permit) = &self.permit {
            if let Ok(mut tx) = permit.pool.begin_with("BEGIN IMMEDIATE").await {
                let state = sqlx::query_scalar::<_, String>(
                    "SELECT execution_state FROM goal_attempts WHERE goal_id=? AND claim_id=?",
                )
                .bind(&permit.goal_id)
                .bind(&permit.claim_id)
                .fetch_optional(&mut *tx)
                .await;
                // A cancelled await can occur after the start transaction
                // committed. Missing state is unknown, never cleanup authority.
                // A failed prepare never crossed the start gate (the start
                // closure does not exist yet), so the state read cannot
                // promote it to "started".
                if !failed_prepare {
                    started |=
                        !matches!(state, Ok(Some(ref s)) if s == "claimed" || s == "prepared");
                }
                let result = if cancelled && started {
                    crate::goal_attempts::cancel_tx(&mut tx, &permit.goal_id, &permit.claim_id)
                        .await
                } else {
                    crate::goal_attempts::release_tx(
                        &mut tx,
                        &permit.goal_id,
                        &permit.claim_id,
                        if started {
                            "Worker start failed after execution boundary"
                        } else {
                            "Prepared worker discarded before execution"
                        },
                    )
                    .await
                };
                if result.is_ok() {
                    let _ = tx.commit().await;
                }
            } else if !failed_prepare {
                started = true;
            }
        }
        if started {
            self.kill_owned();
            return None;
        }
        if failed_prepare {
            if let (true, Some(worktree)) = (self.created, &self.worktree) {
                note = remove_failed_prepare_worktree(&self.repo, worktree, &self.session_id).await;
                if note.as_deref().is_some_and(|n| n.contains("could not")) {
                    return note;
                }
            }
        } else if let (Some(worktree), Some(baseline)) = (&self.worktree, &self.baseline) {
            let clean = Command::new("git")
                .arg("-C")
                .arg(worktree)
                .args(NO_PROJECT_HOOKS)
                .args(["status", "--porcelain"])
                .output()
                .await
                .is_ok_and(|o| o.status.success() && o.stdout.is_empty());
            let unchanged = Command::new("git")
                .arg("-C")
                .arg(worktree)
                .args(["rev-parse", "HEAD"])
                .output()
                .await
                .is_ok_and(|o| {
                    o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == baseline
                });
            if !clean || !unchanged || worktree == &self.repo {
                return None;
            }
            let removed = Command::new("git")
                .arg("-C")
                .arg(&self.repo)
                .args(NO_PROJECT_HOOKS) // asks for the status once more
                .args(["worktree", "remove"])
                .arg(worktree)
                .output()
                .await;
            if !removed.is_ok_and(|o| o.status.success()) {
                return None;
            }
        }
        // No execution occurred and no changed work is discarded. The native
        // journal keeps the failed preparation identity even after empty session cleanup.
        if let Some(manager) = self.manager {
            let _ = manager.delete_session(&self.session_id).await;
        }
        note
    }
}

/// D2: remove the worktree a failed prepare created, plus its
/// `goal/<session>` branch. Refuses anything that is not exactly
/// `<repo parent>/.permagent-goal-worktrees/<session>` (so the primary
/// checkout and every other worktree are untouchable), and deletes the
/// branch (with `-d`) only after the directory was removed. Returns the note to append to the error, or
/// `None` when there was nothing on disk to clean.
async fn remove_failed_prepare_worktree(
    repo: &Path,
    worktree: &Path,
    session_id: &str,
) -> Option<String> {
    let expected = goal_worktrees_dir(repo).join(session_id);
    if worktree != expected || worktree == repo || !worktree.exists() {
        return None;
    }
    match remove_worktree_dir(repo, worktree).await {
        ReapOutcome::RemovedTracked | ReapOutcome::RemovedOrphaned => {
            // `-d`, not `-D`: a failed-prepare branch sits at the baseline, so
            // it is merged and `-d` succeeds. If git refuses, the branch holds
            // something we did not expect; keep it and say so.
            let branch = goal_branch_name(session_id);
            if crate::steward::hygiene::git_checked(repo, &["branch", "-d", &branch])
                .await
                .is_some()
            {
                Some("worktree removed".to_string())
            } else {
                Some(format!("worktree removed; branch {branch} kept"))
            }
        }
        _ => Some(format!(
            "worktree could not be removed: {}",
            worktree.display()
        )),
    }
}

/// D2: finish a prepare that returned an error. Releases the attempt, removes
/// what the attempt created, and returns the error with the cleanup recorded
/// (`… (worktree removed)`). Taking the cleanup out of the work also stops
/// its `Drop` from running a second, weaker discard.
pub(crate) async fn finish_failed_prepare(prepared: Option<PreparedWork>, error: String) -> String {
    let Some(mut prepared) = prepared else {
        return error;
    };
    let Some(cleanup) = prepared.cleanup.take() else {
        return error;
    };
    match cleanup.discard_failed_prepare().await {
        Some(note) => format!("{error} ({note})"),
        None => error,
    }
}

impl PreparedWork {
    pub async fn start(mut self) -> Result<DispatchedWork, String> {
        if let Some(permit) = self.cleanup.as_ref().and_then(|c| c.permit.as_ref()) {
            if let Err(error) = permit.start().await {
                if let Some(cleanup) = self.cleanup.take() {
                    cleanup.discard(false).await;
                }
                return Err(error.to_string());
            }
        }
        let start = self
            .start
            .take()
            .ok_or_else(|| "Prepared worker already consumed".to_string())?;
        if let Some(cleanup) = self.cleanup.as_ref() {
            cleanup
                .crossed
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }
        match start().await {
            Ok(work) => {
                self.cleanup.take();
                Ok(work)
            }
            Err(error) => {
                if let Some(cleanup) = self.cleanup.take() {
                    cleanup.discard(false).await;
                }
                Err(error)
            }
        }
    }
}

impl Drop for PreparedWork {
    fn drop(&mut self) {
        if let Some(cleanup) = self.cleanup.take() {
            cleanup.kill_owned();
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                runtime.spawn(cleanup.discard(true));
            }
        }
    }
}

/// Mid-run steering for a claude external-CLI worker (hardening pass,
/// 2026-08-10). The CLI's `--input-format stream-json` mode is bidirectional:
/// user messages written to stdin become new turns. The lifecycle rule that
/// makes this SAFE for completion detection: the CLI exits only when stdin
/// closes, so the reader loop closes stdin after each `result` event UNLESS a
/// steer arrived during the turn — one pending steer buys exactly one more
/// turn, and an unsteered worker behaves byte-identically to the old one-shot
/// dispatch (first result → close → exit).
///
/// Proven against a live CLI before this was written: with
/// `--input-format stream-json` the `-p` argument is NOT auto-run — the first
/// stdin message is the first turn — and the process exits 0 on stdin close.
pub struct SteerHandle {
    writer: tokio::sync::Mutex<Option<tokio::process::ChildStdin>>,
    steer_pending: std::sync::atomic::AtomicBool,
}

impl SteerHandle {
    fn new(stdin: tokio::process::ChildStdin) -> Self {
        Self {
            writer: tokio::sync::Mutex::new(Some(stdin)),
            steer_pending: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Encode one user message as the CLI's NDJSON wire line.
    fn user_message_line(text: &str) -> String {
        serde_json::json!({
            "type": "user",
            "message": { "role": "user", "content": [{ "type": "text", "text": text }] }
        })
        .to_string()
            + "\n"
    }

    /// Inject a correction into the running worker. Sets the pending flag
    /// BEFORE writing so a result event racing this call cannot close stdin
    /// between the write and the flag.
    pub async fn steer(&self, text: &str) -> Result<(), String> {
        use tokio::io::AsyncWriteExt;
        self.steer_pending
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let mut guard = self.writer.lock().await;
        let Some(writer) = guard.as_mut() else {
            self.steer_pending
                .store(false, std::sync::atomic::Ordering::SeqCst);
            return Err(
                "the worker has already finished its final turn — steering arrived too late"
                    .to_string(),
            );
        };
        writer
            .write_all(Self::user_message_line(text).as_bytes())
            .await
            .map_err(|e| format!("could not write to the worker's stdin: {e}"))?;
        writer
            .flush()
            .await
            .map_err(|e| format!("could not flush the worker's stdin: {e}"))?;
        Ok(())
    }

    /// Called by the reader on each `result` event: a pending steer buys one
    /// more turn; otherwise close stdin so the CLI exits and the existing
    /// completion path runs unchanged.
    async fn close_unless_steered(&self) {
        if self
            .steer_pending
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return;
        }
        self.writer.lock().await.take();
    }

    /// Send the opening turn (the goal prompt). Same write path as steer but
    /// without the pending flag — the first result after an unsteered opening
    /// turn must close stdin.
    async fn open_with_prompt(&self, prompt: &str) -> Result<(), String> {
        use tokio::io::AsyncWriteExt;
        let mut guard = self.writer.lock().await;
        let Some(writer) = guard.as_mut() else {
            return Err("worker stdin closed before the opening prompt".to_string());
        };
        writer
            .write_all(Self::user_message_line(prompt).as_bytes())
            .await
            .map_err(|e| format!("could not send the goal prompt: {e}"))?;
        writer
            .flush()
            .await
            .map_err(|e| format!("could not flush the goal prompt: {e}"))?;
        Ok(())
    }
}

/// Handle to stop a dispatched goal's worker (#490). The orchestrator holds one
/// per in-flight goal in a process-global registry keyed by card id; the cancel
/// path takes it and calls [`kill`](GoalKill::kill) before marking the goal
/// Cancelled.
#[derive(Clone)]
pub enum GoalKill {
    /// External CLI: the worker runs in its own process group (pgid == the
    /// leader pid). SIGKILLing the whole group reaps the CLI *and* any tool
    /// subprocesses it spawned — killing just the leader would orphan them.
    ProcessGroup(u32),
    /// In-process subagent: cooperative cancellation token.
    Cancel(CancellationToken),
    /// No handle available (the child never reported a pid). Cancel still marks
    /// the goal terminal; a still-running worker no-ops at completion (its card
    /// has already left in_progress) and dies on the dispatch timeout.
    None,
}

/// Owns a started execution until the registry and completion tracker take over.
/// Dropping a dispatch future during bookkeeping must stop only its own worker.
pub(crate) struct StartedWorkGuard {
    kill: Option<GoalKill>,
    permit: crate::goal_attempts::StartPermit,
}
impl StartedWorkGuard {
    pub(crate) fn new(kill: &GoalKill, permit: crate::goal_attempts::StartPermit) -> Self {
        Self {
            kill: Some(kill.clone()),
            permit,
        }
    }
    pub(crate) fn disarm(&mut self) {
        self.kill.take();
    }
}
impl Drop for StartedWorkGuard {
    fn drop(&mut self) {
        if let Some(kill) = self.kill.take() {
            kill.kill();
            let permit = self.permit.clone();
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                runtime.spawn(async move {
                    if let Ok(mut tx) = permit.pool.begin_with("BEGIN IMMEDIATE").await {
                        if crate::goal_attempts::cancel_tx(
                            &mut tx,
                            &permit.goal_id,
                            &permit.claim_id,
                        )
                        .await
                        .is_ok()
                        {
                            let _ = tx.commit().await;
                        }
                    }
                });
            }
        }
    }
}

impl GoalKill {
    /// Best-effort stop: SIGKILL the process group (external) or fire the
    /// cancellation token (in-process). Safe to call once per dispatch.
    pub fn kill(&self) {
        match self {
            GoalKill::ProcessGroup(pid) => kill_process_group(*pid),
            GoalKill::Cancel(token) => token.cancel(),
            GoalKill::None => {}
        }
    }
}

/// SIGKILL an entire process group by pgid (== the group leader's pid). The
/// negative argument targets the group. Unix only; a no-op elsewhere
/// (`kill_on_drop` still reaps the direct child).
#[cfg(unix)]
pub(crate) fn kill_process_group(pid: u32) {
    // SIGKILL, not SIGTERM: the worker is being abandoned, not asked to wind
    // down. Unsafe FFI; the worst case of a stale/reused pid is a no-op because
    // a fresh group with that leader pid is astronomically unlikely mid-cancel.
    unsafe {
        libc::kill(-(pid as i32), libc::SIGKILL);
    }
}

#[cfg(not(unix))]
pub(crate) fn kill_process_group(_pid: u32) {}

#[async_trait]
pub trait GoalEngine: Send + Sync {
    /// Spawn the goal. Returns immediately with a handle the orchestrator's
    /// completion tracker awaits. `Err` here means the goal never started
    /// (card stays Ready, attempt not consumed).
    async fn spawn(&self, task: GoalTask) -> Result<DispatchedWork, String>;
    async fn prepare(&self, _task: GoalTask) -> Result<PreparedWork, String> {
        Err("This engine has no native prepare/start gate".into())
    }
}

// ── Internal subagent engine (Slice 0 — extracted verbatim) ───────────────

/// Runs the goal as an in-process subagent on the parent session's provider.
/// Behaviour is identical to the pre-refactor `dispatch_goal` body.
pub struct InternalSubagentEngine {
    pub passive_advisory: bool,
    pub session_manager: Arc<SessionManager>,
    pub provider: Arc<dyn Provider>,
    pub extensions: Vec<ExtensionConfig>,
    /// `(system_prompt_block, display_name)` prepended to the subagent prompt.
    pub persona_override: Option<(String, String)>,
    /// The workflow role the selected worker plays (for the live cache guard).
    /// `None` when the worker yields no role signal.
    pub role: Option<crate::cost_router::WorkflowRole>,
    /// The role's provider+model (#730 wiring) — hand-configured, else the
    /// recommender-derived best fit from the models the user actually has.
    /// `Some` ⇒ route the goal to it; `None` ⇒ clone the parent session's model
    /// — the single-model fallback, never a baked-in vendor default.
    pub model_override: Option<crate::cost_router::RoleModel>,
    /// For a production Applied-Laya route, bind the selected model to the
    /// inventory generation through provider construction and the first-turn
    /// dispatch gate. A stale generation refuses the worker before inference.
    pub applied_route_generation: Option<u64>,
    pub applied_route_receipt: Option<crate::cost_router::laya_routing::LayaRoutingReceipt>,
    /// R48c: whether the dispatching orchestrator selected the compact
    /// worker prompt profile for this goal (`orchestrator::worker_prompt_
    /// profile`). `self.extensions`/`task.instructions` were already built
    /// under that decision by the time `spawn` runs; this flag only carries
    /// it the rest of the way, to `AgentRunnerConfig`, so the always-on
    /// `platform__load_feature_lesson` tool (added at the `Agent::list_
    /// tools` layer, outside the extension-grant mechanism entirely — see
    /// that function's own doc comment) is dropped for a compact worker too.
    pub compact_worker_profile: bool,
    /// `PERMAGENT_WORKER_PROFILE=lean` (`orchestrator::lean_worker_profile`):
    /// the worker gets the lean system prompt and tool set
    /// (`AgentRunnerConfig::lean_worker_profile`) and a brief without the
    /// codebase map ([`worker_task_body`]).
    pub lean_worker_profile: bool,
    /// Role-scoped sampling temperature (`PERMAGENT_ROLE_<ROLE>_TEMPERATURE`)
    /// for this worker, resolved by the dispatching orchestrator; `None` for an
    /// escalation-worker attempt or when the role's variable is unset. Takes
    /// precedence over `GOOSE_TEMPERATURE`.
    pub temperature: Option<f32>,
    /// Persistent dispatch barrier: every attempt of this engine, including a
    /// best-of partner started later, waits until the orchestrator has
    /// persisted and bound the primary attempt-start event.
    pub dispatch_start_signal: Option<CancellationToken>,
}

async fn wait_for_dispatch_start(
    start_signal: Option<CancellationToken>,
    cancellation: &CancellationToken,
) -> Result<(), String> {
    let Some(start_signal) = start_signal else {
        return Ok(());
    };
    if cancellation.is_cancelled() {
        return Err("dispatch_cancelled_before_worker_start".to_string());
    }
    if start_signal.is_cancelled() {
        return Ok(());
    }
    tokio::select! {
        biased;
        _ = cancellation.cancelled() => Err("dispatch_cancelled_before_worker_start".to_string()),
        _ = start_signal.cancelled() => {
            if cancellation.is_cancelled() {
                Err("dispatch_cancelled_before_worker_start".to_string())
            } else {
                Ok(())
            }
        },
    }
}

#[async_trait]
impl GoalEngine for InternalSubagentEngine {
    async fn spawn(&self, task: GoalTask) -> Result<DispatchedWork, String> {
        self.prepare(task).await?.start().await
    }
    async fn prepare(&self, task: GoalTask) -> Result<PreparedWork, String> {
        let mut slot: Option<PreparedWork> = None;
        match self.prepare_into(task, &mut slot).await {
            Ok(prepared) => Ok(prepared),
            Err(error) => Err(finish_failed_prepare(slot.take(), error).await),
        }
    }
}

impl InternalSubagentEngine {
    async fn prepare_into(
        &self,
        task: GoalTask,
        slot: &mut Option<PreparedWork>,
    ) -> Result<PreparedWork, String> {
        if let Some(reason) = self.applied_route_stale_reason() {
            return Err(reason);
        }
        let subagent_session = self
            .session_manager
            .create_session_with_parent(
                task.parent_session_id.as_deref(),
                task.working_dir.clone(),
                format!("Goal: {}", task.card_title),
                SessionType::SubAgent,
                GooseMode::Auto,
            )
            .await
            .map_err(|e| format!("Failed to create subagent session: {}", e))?;

        let session_id = subagent_session.id.clone();
        let prepared = slot.insert(PreparedWork {
            run_id: session_id.clone(),
            start: None,
            cleanup: Some(PreparedCleanup::new(
                task.working_dir.clone(),
                session_id.clone(),
                Some(self.session_manager.clone()),
                task.start_permit.clone(),
            )),
        });

        inherit_worker_metadata(
            &self.session_manager,
            &session_id,
            task.budget_task_id.as_deref(),
            task.goal_id.as_deref(),
        )
        .await?;

        // Isolate exactly like the external engine — worktree off the baseline
        // on goal/<session_id> — so landing derives the same branch name it does
        // for CLI workers. The shared project root voided the first three
        // benchmark cells (2026-08-11 bench contamination) and left the
        // completion path with no worktree to credential-scan, so a failure to
        // isolate now fails the dispatch rather than degrading into it.
        if let (Some(cleanup), Some(baseline)) =
            (prepared.cleanup.as_mut(), task.baseline_commit.as_ref())
        {
            cleanup.worktree = Some(goal_worktrees_dir(&task.working_dir).join(&session_id));
            cleanup.baseline = Some(baseline.clone());
        }
        let (worktree, baseline) = resolve_internal_isolation(
            &task.working_dir,
            task.baseline_commit.as_deref(),
            &session_id,
        )
        .await?;
        let work_dir = worktree.clone();
        if let Some(cleanup) = prepared.cleanup.as_mut() {
            cleanup.worktree = Some(worktree.clone());
            cleanup.created = true;
            cleanup.baseline = Some(baseline.clone());
        }

        mark_goal_no_push(&self.session_manager, task.goal_id.as_deref(), &worktree).await?;

        // Y3: the session row above was created with `task.working_dir` — the
        // PRIMARY checkout — because the worktree branch name (`goal/<session_id>`)
        // can only be minted once the session id exists, so isolation can only be
        // resolved *after* creation. Every downstream consumer of a session's
        // `working_dir` reads this DB column directly: the developer tools'
        // `ToolCallContext` (`agent.rs::dispatch_tool_call`, built from
        // `session.working_dir.clone()`) and the write jail's containment root
        // (`security/write_jail.rs::session_row`). `TaskConfig::parent_working_dir`
        // below is set to the worktree too, but nothing in the subagent reply loop
        // (`subagent_handler.rs::get_agent_messages`) ever reads it back out for cwd
        // purposes — it is inert. Without this repoint, the worker's shell/edit/write
        // tools ran in the PRIMARY checkout (review-before-land isolation silently
        // bypassed) while the write jail's boundary was inverted: it silently allowed
        // writes to the primary tree and would have required approval for writes to
        // the worker's own assigned worktree.
        point_session_at_worktree(&self.session_manager, &session_id, &worktree).await?;

        // The native prepare checks the fresh worktree (exact input head,
        // nothing dirty) BEFORE the environment bootstrap below, which may
        // leave an egg-info, a `_version.py` or a lockfile in it and may still
        // be installing in the background when it returns. Checked after it,
        // a correct dispatch was refused as "not pristine".
        if let Some(permit) = &task.start_permit {
            permit
                .prepare_worker(&session_id, &worktree, task.budget_task_id.as_deref())
                .await
                .map_err(|e| e.to_string())?;
            permit
                .mark_provider_accounting(&session_id)
                .await
                .map_err(|e| e.to_string())?;
        }

        // K1: a runnable, isolated environment for the worktree before the
        // worker's first turn — bounded, never fatal, reported in the brief.
        // `GooseMode::Auto` is this worker's own mode (the session above).
        let environment =
            super::worktree_env::bootstrap_worktree(&worktree, &session_id, GooseMode::Auto).await;

        // Route this goal to its workflow role's model (#730 wiring — configured,
        // else derived) when the orchestrator resolved one; otherwise clone the parent session's
        // provider+model — the single-model fallback, never a baked-in default.
        // Best-of partner on a different model (`PERMAGENT_BEST_OF_PARTNER_MODEL`):
        // the partner task names that model; use it instead of the engine's.
        let partner_model = std::env::var("PERMAGENT_BEST_OF_PARTNER_MODEL").ok();
        let model_override: Option<crate::cost_router::RoleModel> =
            match (&task.provider, &task.model) {
                (Some(provider), Some(model))
                    if partner_model.as_deref().map(str::trim) == Some(model.as_str()) =>
                {
                    Some(crate::cost_router::RoleModel {
                        provider: provider.clone(),
                        model: model.clone(),
                    })
                }
                _ => self.model_override.clone(),
            };
        let (provider_name, model_config) = match &model_override {
            Some(rm) => {
                let mc = crate::model::ModelConfig::new(&rm.model)
                    .map(|c| c.with_canonical_limits(&rm.provider))
                    .map_err(|e| {
                        format!(
                            "Failed to build model config for role model {}/{}: {}",
                            rm.provider, rm.model, e
                        )
                    })?;
                let mc = match self.temperature {
                    Some(t) => mc.with_temperature(Some(t)),
                    None => mc,
                };
                (rm.provider.clone(), mc)
            }
            None => (
                self.provider.get_name().to_string(),
                self.provider.get_model_config(),
            ),
        };
        let served_model = Some((provider_name.clone(), model_config.model_name.clone()));
        // Session/worktree setup above awaits filesystem and database work.
        // Recheck immediately before the selected adapter is constructed.
        if let Some(reason) = self.applied_route_stale_reason() {
            return Err(reason);
        }
        // With no role model to honour, the worker runs on the session's OWN
        // provider — so reuse the live object rather than asking the registry
        // to build a second one from its name. Rebuilding by name is not just
        // wasteful, it can fail outright for a provider that exists as an
        // instance but not as a registry entry, which is exactly how the
        // untagged-default change (Mechanical -> Edit, 2026-09-21) turned a
        // passing dispatch into "Unknown provider: <session's own provider>":
        // the old default happened to resolve to a registry-creatable model,
        // and nothing else was holding this path up.
        let task_provider = match &model_override {
            // A role temperature on the session's own model needs a provider
            // built with it; keep the live provider if that cannot be built.
            None if self.temperature.is_some() => {
                match providers::create(
                    &provider_name,
                    model_config.with_temperature(self.temperature),
                    self.extensions.clone(),
                )
                .await
                {
                    Ok(p) => p,
                    Err(e) => {
                        tracing::warn!(
                            target: "permagentd::brain",
                            "role temperature not applied to the session model: {e}"
                        );
                        Arc::clone(&self.provider)
                    }
                }
            }
            None => Arc::clone(&self.provider),
            Some(_) => providers::create(&provider_name, model_config, self.extensions.clone())
                .await
                .map_err(|e| format!("Failed to create provider for goal dispatch: {}", e))?,
        };

        // Live cache guard: a cache-heavy role routed by the role map to a
        // non-caching provider forfeits the warm-prefix saving. Fires only when the
        // role map selected this provider (not the parent-model fallback).
        if let Some(role) = self.role {
            // J3: `supports_cache_control` means "takes explicit cache
            // markers"; a provider that caches automatically answers false
            // yet caches (2026-09-29: 72-86% measured hit rates under this
            // warning). Warn only when this process MEASURED no caching.
            let supports_cache = task_provider.supports_cache_control().await
                || !crate::cost_router::routing_receipt::cache_absence_measured(&provider_name);
            if crate::cost_router::cache_guard_should_warn(
                role,
                model_override.is_some(),
                supports_cache,
            ) {
                tracing::warn!(
                    target: "permagentd::brain",
                    "cost-router cache guard: cache-heavy role '{}' routed to provider '{}' \
                     which has no prompt caching — prefer a caching provider for the {} role",
                    role.as_str(),
                    provider_name,
                    role.as_str()
                );
            }
        }

        let task_config = TaskConfig::new(
            task_provider,
            &session_id,
            &work_dir,
            self.extensions.clone(),
        );

        let agent_config = AgentRunnerConfig::new(
            self.session_manager.clone(),
            PermissionManager::instance(),
            None,
            GooseMode::Auto,
            true,
            GoosePlatform::GooseCli,
        )
        .with_compact_worker_profile(self.compact_worker_profile)
        .with_lean_worker_profile(self.lean_worker_profile);

        let code_map = if self.lean_worker_profile || self.passive_advisory {
            String::new()
        } else {
            worktree_code_map_section(&task, &work_dir).await
        };
        let environment_brief = if self.passive_advisory {
            String::new()
        } else {
            worker_environment_brief(&task, &environment, &work_dir).await
        };
        let worker_prompt = internal_worker_prompt(
            &task.instructions,
            &work_dir,
            &environment_brief,
            &code_map,
            self.lean_worker_profile,
            std::env::var(WORKER_CONCISE_ENV).ok().as_deref(),
            self.passive_advisory,
        );
        let recipe = Recipe::builder()
            .version("1.0.0")
            .title(format!("Goal: {}", task.card_title))
            .description("Orchestrator-dispatched goal")
            .prompt(&worker_prompt)
            .build()
            .map_err(|e| format!("Failed to build recipe: {}", e))?;

        let persona_override = self.persona_override.clone();
        let cancel_token = CancellationToken::new();
        // The cancel path (#490) fires this token to stop an in-flight subagent.
        let kill = GoalKill::Cancel(cancel_token.clone());
        let run_session_id = session_id.clone();
        // dagK Q2: the in-process counterpart to the external engine's
        // forward NDJSON scan (`worker_first_plan`) — captures the worker's
        // own first plan-shaped assistant turn as it streams. A plain
        // `Mutex<Option<String>>`, not a `tokio::sync::Mutex`, because
        // `on_message` is a synchronous `Fn` invoked from inside the agent's
        // own reply loop (`subagent_handler::get_agent_messages`), not from
        // an async task that could `.await` a lock.
        let dispatch_start_signal = self.dispatch_start_signal.clone();
        let applied_route_generation = self.applied_route_generation;
        let applied_route_receipt = self.applied_route_receipt.clone();
        let captured_plan: Arc<std::sync::Mutex<(Option<String>, bool)>> =
            Arc::new(std::sync::Mutex::new((None, false)));
        let captured_plan_for_hook = Arc::clone(&captured_plan);
        // Whether the LATEST message was one of the reply loop's turn-limit
        // stop notices, so a failed run can say how it stopped
        // (`TURN_CAP_FAILURE` / `STALLED_FAILURE`).
        let ended_at_turn_stop: Arc<std::sync::Mutex<Option<&'static str>>> =
            Arc::new(std::sync::Mutex::new(None));
        let ended_at_turn_stop_for_hook = Arc::clone(&ended_at_turn_stop);
        let on_message: OnMessageCallback = Arc::new(move |msg: &Message| {
            if let Ok(mut slot) = ended_at_turn_stop_for_hook.lock() {
                *slot = turn_stop_failure(msg);
            }
            let mut slot = captured_plan_for_hook.lock().unwrap();
            if slot.0.is_none() && !slot.1 {
                slot.0 = worker_plan_from_message(msg, MIN_PLAN_CHARS);
                slot.1 = msg
                    .content
                    .iter()
                    .any(|c| matches!(c, MessageContent::ToolRequest(_)));
            }
        });
        if let Some(cleanup) = prepared.cleanup.as_ref() {
            *cleanup
                .kill
                .lock()
                .map_err(|_| "Prepared kill guard poisoned".to_string())? =
                GoalKill::Cancel(cancel_token.clone());
        }
        prepared.start = Some(Box::new(move || {
            Box::pin(async move {
                let join = tokio::spawn(async move {
                    // Keep the first model call behind the dispatch journal/session binding.
                    // A cancelled or failed dispatch must not leave this task waiting forever.
                    if let Err(error) =
                        wait_for_dispatch_start(dispatch_start_signal, &cancel_token).await
                    {
                        return GoalOutcome::Blocked { reason: error };
                    }
                    // The orchestrator persists the dispatch journal before opening
                    // this gate. If inventory/config changed during provider setup,
                    // never let the stale selected provider make its first request.
                    if applied_route_generation.is_some_and(|expected| {
                        crate::cost_router::inventory::decision_generation() != expected
                    }) {
                        if let Some(receipt) = applied_route_receipt.clone() {
                            let _ =
                                crate::cost_router::laya_routing::refuse_applied_route_before_send(
                                    receipt,
                                    "inventory generation changed before the first worker request",
                                );
                        }
                        return GoalOutcome::Failed(applied_route_stale_failure(
                    "inventory generation changed before the first worker request; no request was sent; retry with a fresh route",
                ));
                    }
                    // GM6 (dagK): `return_last_only: true` makes the Ok value the
                    // worker's own closing message — the in-process counterpart to
                    // what `worker_closing_summary` extracts for the external-CLI
                    // engine. It used to be discarded with `.map(|_| ())`, so every
                    // in-process subagent's Evidence panel showed the literal string
                    // "in-process subagent run" instead of what the worker actually
                    // said it did.
                    let run_params = SubagentRunParams {
                        config: agent_config,
                        recipe,
                        task_config,
                        return_last_only: true,
                        session_id: run_session_id,
                        cancellation_token: Some(cancel_token),
                        on_message: Some(on_message),
                        notification_tx: None,
                        persona_override,
                    };
                    let (run, request_guard) =
                        crate::cost_router::applied_route_guard::with_first_request_guard(
                            applied_route_generation,
                            run_subagent_task(run_params),
                        )
                        .await;
                    if request_guard
                        .as_ref()
                        .is_some_and(|guard| guard.was_refused_before_send())
                    {
                        let reason = request_guard
                            .as_ref()
                            .expect("refused guard is present")
                            .refusal_reason();
                        if let Some(receipt) = applied_route_receipt {
                            let _ =
                                crate::cost_router::laya_routing::refuse_applied_route_before_send(
                                    receipt, &reason,
                                );
                        }
                        return GoalOutcome::Failed(applied_route_stale_failure(format!(
                    "route refused before first request; no request was sent; retry with a fresh route: {reason}"
                )));
                    }
                    let run = run.map_err(|e| {
                        internal_run_failure_text(
                            e.to_string(),
                            ended_at_turn_stop.lock().ok().and_then(|slot| *slot),
                        )
                    });
                    let worker_plan = captured_plan.lock().unwrap().0.clone();
                    let publish = goal_push_enabled_by_env();
                    finalize_internal_run(&worktree, &baseline, run, worker_plan, publish).await
                });

                Ok(DispatchedWork {
                    run_id: session_id,
                    process_id: None,
                    join,
                    kill,
                    // In-process subagents have no stdin protocol; steering them is a
                    // different seam (session message), not built yet.
                    steer: None,
                    served_model,
                })
            })
        }));
        Ok(slot.take().expect("prepared work was just inserted"))
    }
}

impl InternalSubagentEngine {
    fn applied_route_stale_reason(&self) -> Option<String> {
        let expected = self.applied_route_generation?;
        if crate::cost_router::inventory::decision_generation() == expected {
            return None;
        }
        if let Some(receipt) = self.applied_route_receipt.clone() {
            let _ = crate::cost_router::laya_routing::refuse_applied_route_before_send(
                receipt,
                "inventory generation changed before provider creation",
            );
        }
        Some(applied_route_stale_failure(
            "inventory generation changed before provider creation; worker was not started; no request was sent; retry with a fresh route",
        ))
    }
}

/// Terminal-outcome handling for an in-process subagent run — the internal
/// engine's counterpart to [`await_external_child`]'s completion arms, and the
/// single place its durability net lives.
///
/// Extracted from `InternalSubagentEngine::spawn` so the safe points are
/// testable without a live provider, session manager or agent runner.
///
/// The durability net is the goal's own branch: it holds the commits in the
/// project's repository on success, failure and timeout alike, and outlives the
/// worktree. The safe points here mirror the external engine's exactly:
/// [`scan_and_push`], which publishes only where the user turned that on, and
/// never work the credential guard flagged.
async fn finalize_internal_run(
    worktree: &Path,
    baseline: &str,
    run: Result<String, String>,
    worker_plan: Option<String>,
    publish: bool,
) -> GoalOutcome {
    match run {
        // Credential scan first (#508 — a secret must never survive to review),
        // then deterministic evidence from the worktree so verification diffs
        // THE WORKER'S commits.
        Ok(closing_message) => {
            match credential_scan_disposition(scan_and_push(publish, worktree, baseline).await) {
                Err(reason) => GoalOutcome::Blocked { reason },
                Ok(review_note) => {
                    // GM6: the worker's own words when it left any, tail-capped to
                    // match the external engine's cap (`worker_closing_summary`'s
                    // `max`); the old placeholder only when it said nothing at all.
                    let worker_summary = {
                        let trimmed = closing_message.trim();
                        if trimmed.is_empty() {
                            "in-process subagent run".to_string()
                        } else {
                            tail(trimmed, 4000)
                        }
                    };
                    let worker_summary = match review_note {
                        Some(note) => format!("{worker_summary}{note}"),
                        None => worker_summary,
                    };
                    let mut evidence = collect_evidence(worktree, baseline, worker_summary).await;
                    // dagK Q2: whatever `on_message` captured during the run (see
                    // `InternalSubagentEngine::spawn`), `None` when no turn ever
                    // qualified as a plan.
                    evidence.worker_plan = worker_plan.map(String::into_boxed_str);
                    GoalOutcome::Success(Some(evidence))
                }
            }
        }
        // W4: failure must not destroy the work either. Whatever the subagent
        // committed before it failed stays on the goal branch, so the retry (or
        // a human) can build on it instead of starting from nothing. It is
        // published under the same rule as a success.
        Err(e) => {
            scan_and_push(publish, worktree, baseline).await;
            GoalOutcome::Failed(e)
        }
    }
}

// ── External CLI engine (Slice 1) ─────────────────────────────────────────

/// Spawns an external agentic CLI (Claude Code, Codex, …) in an isolated git
/// worktree off the goal's baseline commit. The CLI runs its own agentic loop;
/// the commits it leaves in the worktree are the reviewed work product.
pub struct ExternalCliEngine {
    pub bin: String,
    /// Argument template. The literal token [`PROMPT_TOKEN`] is replaced with
    /// the goal prompt; every other arg passes through verbatim.
    pub args: Vec<String>,
    /// `(system_prompt_block, display_name)` prepended to the goal prompt.
    pub persona_override: Option<(String, String)>,
    /// Shared durable session store. External workers must be represented by
    /// a real session before their process starts so restart-time accounting
    /// can resolve the run id.
    pub session_manager: Arc<SessionManager>,
}

impl ExternalCliEngine {
    fn build_prompt(&self, instructions: &str) -> String {
        let base = match &self.persona_override {
            Some((block, _)) if !block.is_empty() => format!("{}\n\n{}", block, instructions),
            _ => instructions.to_string(),
        };
        format!("{}{}", base, COMMIT_ONLY_BRIEF)
    }

    fn validate_adapter(&self) -> Result<(), String> {
        let name = self.bin.to_ascii_lowercase();
        if name.contains("-acp") || name.contains("_acp") {
            return Err(format!(
                "`{}` is an ACP adapter, not a plain external CLI. Configure a supported provider-backed ACP worker engine; dispatch was refused before creating a worktree.",
                self.bin
            ));
        }
        Ok(())
    }

    /// Generic external CLIs currently expose no authoritative usage stream or
    /// finite paid-cost bound. Refuse metered/unknown adapters before any
    /// worktree or child process is created. The configured class is parsed
    /// from the task identity; provider and executable names are never used as
    /// a billing heuristic.
    fn validate_billing_contract(&self, task: &GoalTask) -> Result<(), String> {
        let billing = task.billing_class.ok_or_else(|| {
            format!(
                "External CLI '{}' has unknown billing class; configure one of local_free, subscription, or paid_api before dispatch",
                task.cli_identity.as_deref().unwrap_or(&self.bin)
            )
        })?;
        if matches!(
            billing,
            crate::config::agent_identity::WorkerBillingClass::PaidApi
        ) {
            return Err(format!(
                "External CLI '{}' is classified as paid_api, but the generic CLI protocol has no finite cost bound or authoritative usage settlement; dispatch refused before worktree/process creation",
                task.cli_identity.as_deref().unwrap_or(&self.bin)
            ));
        }
        if task.goal_id.as_deref().is_none_or(str::is_empty)
            || task.budget_task_id.as_deref().is_none_or(str::is_empty)
        {
            return Err(
                "External CLI dispatch requires durable goal_id and budget_task_id identity; worker was not started"
                    .to_string(),
            );
        }
        Ok(())
    }

    async fn create_worker_session(&self, task: &GoalTask) -> Result<String, String> {
        let session = self
            .session_manager
            .create_session_with_parent(
                task.parent_session_id.as_deref(),
                task.working_dir.clone(),
                format!("Goal: {}", task.card_title),
                SessionType::SubAgent,
                GooseMode::Auto,
            )
            .await
            .map_err(|e| format!("Failed to create durable external worker session: {e}"))?;
        Ok(session.id)
    }
}

async fn inherit_worker_metadata(
    session_manager: &SessionManager,
    session_id: &str,
    budget_task_id: Option<&str>,
    goal_id: Option<&str>,
) -> Result<(), String> {
    let budget_task_id = budget_task_id.filter(|id| !id.trim().is_empty());
    let goal_id = goal_id.filter(|id| !id.trim().is_empty());
    if budget_task_id.is_none() && goal_id.is_none() {
        return Ok(());
    }
    let session = session_manager
        .get_session(session_id, false)
        .await
        .map_err(|e| format!("Failed to load worker session for budget inheritance: {e}"))?;
    let mut extension_data = session.extension_data;
    if let Some(budget_task_id) = budget_task_id {
        extension_data.set_extension_state(
            crate::session::BUDGET_TASK_EXTENSION_NAME,
            crate::session::BUDGET_TASK_EXTENSION_VERSION,
            serde_json::Value::String(budget_task_id.to_string()),
        );
    }
    if let Some(goal_id) = goal_id {
        extension_data.set_extension_state(
            crate::session::GOAL_ID_EXTENSION_NAME,
            crate::session::GOAL_ID_EXTENSION_VERSION,
            serde_json::Value::String(goal_id.to_string()),
        );
    }
    session_manager
        .update(session_id)
        .extension_data(extension_data)
        .apply()
        .await
        .map_err(|e| format!("Failed to persist worker budget identity: {e}"))
}

/// Explicit identity metadata passed to an external process. Keeping this as
/// a small typed helper prevents callers from reconstructing either identity
/// by scraping the rendered prompt.
fn worker_identity_env(
    run_id: &str,
    goal_id: Option<&str>,
    budget_task_id: Option<&str>,
) -> Vec<(String, String)> {
    let mut env = vec![(
        crate::session::WORKER_SESSION_ID_ENV.to_string(),
        run_id.to_string(),
    )];
    if let Some(goal_id) = goal_id {
        env.push((crate::session::GOAL_ID_ENV.to_string(), goal_id.to_string()));
    }
    if let Some(budget_task_id) = budget_task_id {
        env.push((
            crate::session::BUDGET_TASK_ID_ENV.to_string(),
            budget_task_id.to_string(),
        ));
    }
    env
}

#[async_trait]
impl GoalEngine for ExternalCliEngine {
    async fn spawn(&self, task: GoalTask) -> Result<DispatchedWork, String> {
        self.prepare(task).await?.start().await
    }
    async fn prepare(&self, task: GoalTask) -> Result<PreparedWork, String> {
        let mut slot: Option<PreparedWork> = None;
        match self.prepare_into(task, &mut slot).await {
            Ok(prepared) => Ok(prepared),
            Err(error) => Err(finish_failed_prepare(slot.take(), error).await),
        }
    }
}

impl ExternalCliEngine {
    async fn prepare_into(
        &self,
        task: GoalTask,
        slot: &mut Option<PreparedWork>,
    ) -> Result<PreparedWork, String> {
        // The owner's off switch, at the one place every launch of this engine
        // passes, so no selection path can start a turned-off tool.
        crate::config::worker_probe::refuse_if_tool_turned_off(&self.bin)?;
        self.validate_adapter()?;
        let baseline = task.baseline_commit.clone().ok_or_else(|| {
            "External-CLI dispatch requires a git baseline commit, but the project root is not a \
             git repository"
                .to_string()
        })?;
        self.validate_billing_contract(&task)?;

        // Allocate the durable identity before creating the isolated worktree
        // or launching the process. The returned run id is therefore a
        // SessionManager-owned id, and goal accounting can resolve it after a
        // restart instead of losing the external worker's spend.
        let run_id = self.create_worker_session(&task).await?;
        let prepared = slot.insert(PreparedWork {
            run_id: run_id.clone(),
            start: None,
            cleanup: Some(PreparedCleanup::new(
                task.working_dir.clone(),
                run_id.clone(),
                Some(self.session_manager.clone()),
                task.start_permit.clone(),
            )),
        });

        inherit_worker_metadata(
            &self.session_manager,
            &run_id,
            task.budget_task_id.as_deref(),
            task.goal_id.as_deref(),
        )
        .await?;
        let worker = self
            .session_manager
            .get_session(&run_id, false)
            .await
            .map_err(|e| format!("Failed to verify durable external worker session: {e}"))?;
        let persisted_goal = crate::session::goal_id(&worker.extension_data);
        let persisted_budget = crate::session::budget_task_id(&worker.extension_data);
        if persisted_goal.as_deref() != task.goal_id.as_deref()
            || persisted_budget.as_deref() != task.budget_task_id.as_deref()
        {
            return Err(
                "Durable external worker session identity did not match goal_id/budget_task_id; worker was not started"
                    .to_string(),
            );
        }

        if let Some(cleanup) = prepared.cleanup.as_mut() {
            cleanup.worktree = Some(
                task.working_dir
                    .parent()
                    .unwrap_or(&task.working_dir)
                    .join(GOAL_WORKTREES_DIR)
                    .join(&run_id),
            );
            cleanup.baseline = Some(baseline.clone());
        }
        let worktree = create_goal_worktree(&task.working_dir, &baseline, &run_id).await?;
        if let Some(cleanup) = prepared.cleanup.as_mut() {
            cleanup.worktree = Some(worktree.clone());
            cleanup.created = true;
            cleanup.baseline = Some(baseline.clone());
        }
        mark_goal_no_push(&self.session_manager, task.goal_id.as_deref(), &worktree).await?;

        // Fix (#523): install the work-base capture hooks BEFORE the worker runs,
        // so the parent of its first commit (its true fork point) is recorded the
        // moment it commits — the only point at which the base is knowable (at
        // completion the history does not tell the worker's commits from those a
        // rebase put below them). Best-effort: a failure here leaves `work_base`
        // unrecorded, and the verifier records Uncertain rather than guessing a
        // stale base.
        let work_base_hooks = install_work_base_hooks(&worktree).await;

        // The native prepare checks the fresh worktree (exact input head,
        // nothing dirty) BEFORE the environment bootstrap below, which may
        // leave an egg-info, a `_version.py` or a lockfile in it and may still
        // be installing in the background when it returns. Checked after it,
        // a correct dispatch was refused as "not pristine".
        if let Some(permit) = &task.start_permit {
            permit
                .prepare_worker(&run_id, &worktree, task.budget_task_id.as_deref())
                .await
                .map_err(|e| e.to_string())?;
            permit
                .mark_external_execution(&run_id)
                .await
                .map_err(|e| e.to_string())?;
        }

        // K1: prepare the worktree's environment before the worker starts.
        // The worker session above was created in `GooseMode::Auto`.
        let environment =
            super::worktree_env::bootstrap_worktree(&worktree, &run_id, GooseMode::Auto).await;

        let code_map = worktree_code_map_section(&task, &worktree).await;
        let prompt = scoped_worker_prompt(
            &self.build_prompt(&format!("{}{}", task.instructions, code_map)),
            &worktree,
            &worker_environment_brief(&task, &environment, &worktree).await,
            std::env::var(WORKER_CONCISE_ENV).ok().as_deref(),
        );
        let mut args: Vec<String> = self
            .args
            .iter()
            .map(|a| {
                if a == PROMPT_TOKEN {
                    prompt.clone()
                } else {
                    a.clone()
                }
            })
            .collect();

        // Worker policy hooks (hardening pass, 2026-08-10): prose in the brief
        // does not bind a worker — one burned 3.85M input tokens waiting on a
        // cold-worktree cargo build it was explicitly told to skip. Claude
        // workers get a PreToolUse hook (via --settings) that BLOCKS the known
        // failure classes deterministically, with a message that teaches the
        // policy instead of a bare denial. Best-effort: a write failure logs
        // and the worker runs unhooked — a missing guard must not kill the
        // dispatch it guards.
        if self.bin.contains("claude") {
            match write_worker_policy_settings(&worktree).await {
                Ok(settings_path) => {
                    args.push("--settings".to_string());
                    args.push(settings_path);
                }
                Err(e) => {
                    tracing::warn!(
                        target: "permagentd::brain",
                        error = %e,
                        "worker policy hook not installed; worker runs unguarded",
                    );
                }
            }

            // Read-only context bridge: until now an external-CLI worker had NO
            // tool that reached back into Permagent — it could not see the board
            // it was working from, and more injection was the only lever left.
            // The server is this same binary re-invoked in a bridge mode
            // (`current_exe`, so it cannot resolve to a different build on
            // PATH), scoped to the dispatching project. Best-effort: a worker
            // without the bridge runs exactly as it did before.
            if let Some(project_id) = task
                .project_id
                .as_deref()
                .filter(|_| super::goal_context_mcp::bridge_supported(&self.bin))
            {
                match write_mcp_bridge_config(&worktree, project_id).await {
                    Ok(config_path) => {
                        args.push("--mcp-config".to_string());
                        args.push(config_path);
                    }
                    Err(e) => {
                        tracing::warn!(
                            target: "permagentd::brain",
                            error = %e,
                            "goal-context bridge not installed; worker runs without live \
                             Permagent reads",
                        );
                    }
                }
            }
        }
        let bin = self.bin.clone();
        let timeout = task.timeout;
        let output_tx = task.output_tx;

        // Steering (hardening pass): claude's stream-json stdin protocol makes
        // the worker correctable mid-run. In that mode the `-p` argument is
        // NOT auto-run (proven live) — the goal prompt is sent as the opening
        // stdin message instead, and the reader closes stdin after a result
        // event unless a steer bought another turn.
        let steerable = bin.contains("claude");
        if steerable && !args.iter().any(|a| a == "--input-format") {
            args.push("--input-format".to_string());
            args.push("stream-json".to_string());
        }

        // Spawn the worker NOW (in its own process group) so we can capture its
        // pid for a cancel/timeout group-kill before handing the wait off to the
        // tracker task. A spawn failure here means the goal never started.
        let mut cmd = build_cli_command(&bin, &args, &worktree, steerable)?;
        // Ephemeral git config for the worker (#523 hooks + #522 push block) —
        // inherited only by this worker's git subprocesses, so the user's repo
        // config is never touched.
        let env_pairs = worker_git_env(work_base_hooks.as_ref());
        cmd.env("GIT_CONFIG_COUNT", env_pairs.len().to_string());
        for (i, (key, value)) in env_pairs.iter().enumerate() {
            cmd.env(format!("GIT_CONFIG_KEY_{i}"), key)
                .env(format!("GIT_CONFIG_VALUE_{i}"), value);
        }
        if let Some(parent_session_id) = task.parent_session_id.as_deref() {
            // External Permagent workers inherit the durable parent identity
            // through their environment. Other CLIs harmlessly ignore it;
            // there is no generated or second parent-id store.
            cmd.env(crate::session::PARENT_SESSION_ID_ENV, parent_session_id);
        }
        for (key, value) in worker_identity_env(
            &run_id,
            task.goal_id.as_deref(),
            task.budget_task_id.as_deref(),
        ) {
            cmd.env(key, value);
        }
        // K2: the external CLI's own shell inherits the environment (venv /
        // node_modules first on PATH — the PLANNED one, since the install may
        // still be running in the background) and the host-install hardening.
        if let Some(activation) = super::worktree_env::process_activation(&worktree) {
            // Prepend to the search-path PATH `build_cli_command` set, not to
            // the daemon's own (launchd's PATH lacks Homebrew and npm).
            let base_path = cmd
                .as_std()
                .get_envs()
                .find(|(key, _)| *key == "PATH")
                .and_then(|(_, value)| value)
                .map(|value| value.to_string_lossy().into_owned())
                .or_else(|| std::env::var("PATH").ok());
            for (key, value) in activation.child_env(base_path.as_deref()) {
                cmd.env(key, value);
            }
        }
        let start_kill = prepared
            .cleanup
            .as_ref()
            .ok_or_else(|| "Missing prepared cleanup".to_string())?
            .kill
            .clone();
        prepared.start = Some(Box::new(move || {
            Box::pin(async move {
                let mut child = cmd
                    // permagent-dispatch: seam=goal_external_worker_v1 class=excluded reason=goal_task_supervision authority=goal_task_billing_gate
                    .spawn()
                    .map_err(|e| format!("Failed to run `{}`: {}", bin, e))?;
                if let Some(pid) = child.id() {
                    match start_kill.lock() {
                        Ok(mut guard) => *guard = GoalKill::ProcessGroup(pid),
                        Err(_) => {
                            GoalKill::ProcessGroup(pid).kill();
                            return Err("Prepared kill guard poisoned".to_string());
                        }
                    }
                }
                let kill = match child.id() {
                    Some(pid) => GoalKill::ProcessGroup(pid),
                    None => GoalKill::None,
                };
                let pid = child.id();

                let steer = if steerable {
                    match child.stdin.take() {
                        Some(stdin) => {
                            let handle = std::sync::Arc::new(SteerHandle::new(stdin));
                            handle.open_with_prompt(&prompt).await?;
                            Some(handle)
                        }
                        None => None,
                    }
                } else {
                    None
                };

                let reader_steer = steer.clone();
                let join = tokio::spawn(async move {
                    await_external_child(
                        child,
                        pid,
                        bin,
                        worktree,
                        baseline,
                        timeout,
                        output_tx,
                        reader_steer,
                    )
                    .await
                });

                Ok(DispatchedWork {
                    run_id,
                    process_id: pid,
                    join,
                    kill,
                    steer,
                    served_model: None,
                })
            })
        }));
        Ok(slot.take().expect("prepared work was just inserted"))
    }
}

/// Best-effort liveness probe for a durable external-CLI pid. `kill(pid, 0)`
/// does not terminate or signal the process; it only asks the OS whether the
/// identity currently exists. A missing/invalid pid is conservatively dead.
#[cfg(unix)]
pub(crate) fn external_process_is_alive(pid: u32) -> bool {
    // Do not cast values above the platform pid range: `u32::MAX` would become
    // -1, which means "every process" to kill(2), not this worker.
    if pid == 0 || pid > i32::MAX as u32 {
        return false;
    }
    unsafe { libc::kill(pid as i32, 0) == 0 }
}

#[cfg(not(unix))]
pub(crate) fn external_process_is_alive(_pid: u32) -> bool {
    false
}

/// Self-knowledge descriptor for the goal landing path — how dispatched work
/// becomes durable, reviewable code. Co-located with the engine per the
/// descriptor convention.
pub const GOAL_LANDING_FEATURE: crate::agents::self_knowledge::FeatureDescriptor =
    crate::agents::self_knowledge::FeatureDescriptor {
        id: "goal_landing",
        display_name: "Goal work landing path",
        category: crate::agents::self_knowledge::FeatureCategory::Guard,
        what_it_does: "Every dispatched goal runs in an isolated git worktree on its own goal/<run-id> branch; when the worker finishes, its commits are credential-scanned and stay on that goal branch on this Mac — never on main. Failed and timed-out attempts keep their partial work too, so no attempt's commits are ever lost. Landing on main happens only through the user's review and approval, never as a side effect of a worker finishing",
        why_it_matters: "When asked where a goal's work went: it is on its goal branch and cited in the review decision — not on main until the user approves. Never tell a user their goal's changes are live before the review gate has passed",
        state_source: crate::agents::self_knowledge::StateSource::Static,
        teaching: &[],
    };

/// The branch a goal run's work lives on, derived from its run id. Named (not
/// detached) so the commits are reachable from a ref: a detached worktree was
/// one `git worktree prune` away from GC — three finished goals' commits were
/// orphaned exactly that way on 2026-08-05 and had to be hand-rescued.
pub(crate) fn goal_branch_name(run_id: &str) -> String {
    format!("goal/{}", run_id)
}

/// Create a git worktree at `<repo>/../.permagent-goal-worktrees/<run_id>`
/// checked out at `baseline` on a fresh `goal/<run_id>` branch. Returns the
/// worktree path. The worktree outlives the run, because the Decision Inbox
/// review points to its commits, and goes once the goal is over
/// ([`reap_goal_worktree`]). The branch then keeps the commits.
pub(crate) async fn create_goal_worktree(
    repo: &Path,
    baseline: &str,
    run_id: &str,
) -> Result<PathBuf, String> {
    // Git creates missing parent directories after it validates the baseline.
    let dest = goal_worktrees_dir(repo).join(run_id);

    // D2: `git worktree add -b` creates the branch before it fails on an
    // occupied path. Remember whether the branch was already there, so a
    // failed add only ever cleans up a branch THIS call created.
    let branch_ref = format!("refs/heads/{}", goal_branch_name(run_id));
    let branch_preexisted = crate::steward::hygiene::git_checked(
        repo,
        &["rev-parse", "--verify", "--quiet", &branch_ref],
    )
    .await
    .is_some();

    // Before touching git on a cloud-synced repo (iCloud Drive / CloudStorage),
    // detect evicted `.git` stubs, trigger hydration (`brctl download`), pause
    // and poll until local, and alert the user if it is waiting or times out.
    if is_cloud_synced_path(repo) {
        ensure_cloud_git_hydrated(repo, baseline, false).await?;
    }

    let run_worktree_add = || async {
        let mut cmd = Command::new("git");
        cmd.kill_on_drop(true);
        cmd.arg("-C")
            .arg(repo)
            .arg("-c")
            .arg("core.fsmonitor=false")
            .arg("worktree")
            .arg("add")
            .arg("-b")
            .arg(goal_branch_name(run_id))
            .arg(&dest)
            .arg(baseline)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        configure_subprocess(&mut cmd);
        cmd.output()
            .await
            .map_err(|e| format!("Failed to run `git worktree add`: {}", e))
    };

    let mut output = run_worktree_add().await?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).to_string();
        if is_cloud_hydration_error(&stderr) {
            ensure_cloud_git_hydrated(repo, baseline, true).await?;
            // Clean up any partial directory or branch left by the failed first attempt.
            let _ = std::fs::remove_dir_all(&dest);
            if !branch_preexisted {
                // Only while it still points at the baseline: then it holds nothing.
                let branch = goal_branch_name(run_id);
                let _ = crate::steward::hygiene::delete_branch_at(repo, &branch, baseline).await;
            }
            output = run_worktree_add().await?;
        }
    }
    if !output.status.success() {
        if !branch_preexisted {
            let created_here =
                git_checked(repo, &["rev-parse", "--verify", "--quiet", &branch_ref])
                    .await
                    .is_some();
            let checked_out = git_checked(repo, &["worktree", "list", "--porcelain"])
                .await
                .is_none_or(|list| list.lines().any(|l| l == format!("branch {branch_ref}")));
            if created_here && !checked_out {
                // `-d`: the branch points at the baseline, so it is merged.
                let branch = goal_branch_name(run_id);
                let deleted = git_checked(repo, &["branch", "-d", &branch])
                    .await
                    .is_some();
                tracing::info!(
                    target: "permagentd::brain",
                    "git worktree add failed for {run_id}; stranded branch {branch} {}",
                    if deleted { "deleted" } else { "kept (git refused -d)" }
                );
            }
        }
        return Err(format!(
            "`git worktree add` failed: {}",
            tail(
                &redact_secrets(&String::from_utf8_lossy(&output.stderr)),
                2000
            )
        ));
    }
    // R62d: best-effort — a failure only means generated artefacts may show
    // up as untracked, exactly as before; it never fails the dispatch.
    if let Err(e) = install_generated_artefact_excludes(&dest).await {
        tracing::warn!(
            target: "permagentd::brain",
            worktree = %dest.display(),
            "could not install generated-artefact excludes for a goal worktree: {e}"
        );
    }
    Ok(dest)
}

/// R62d (A61_R60_MISSES.md Miss 5): directories and files a test or build
/// run regenerates, which are never a worker's work. Written into the git
/// exclude file a goal worktree actually reads by
/// [`install_generated_artefact_excludes`], and matched on paths by
/// [`is_generated_artefact_path`] — the two must name the same set.
pub(crate) const GENERATED_ARTEFACT_EXCLUDES: &[&str] = &[
    "__pycache__/",
    "*.pyc",
    ".pytest_cache/",
    "node_modules/.cache/",
];

/// R62d: the Cargo build directory, excluded only when the repository does
/// not already track anything under a `target/` directory (a repo that
/// commits one keeps its own rules).
const CARGO_TARGET_EXCLUDE: &str = "target/";

/// Header line of the block [`install_generated_artefact_excludes`] appends.
const GENERATED_ARTEFACT_EXCLUDE_HEADER: &str =
    "# permagent goal worktrees: regenerated build/bytecode artefacts (R62d)";

/// R62d: true when `path` (repo-relative, `/`-separated, as `git status`
/// prints it) is one of [`GENERATED_ARTEFACT_EXCLUDES`]: anything under a
/// `__pycache__/` or `.pytest_cache/` directory, a `.pyc` file, or anything
/// under `node_modules/.cache/`. `target/` is deliberately not matched here:
/// a tracked `target/` is the repository's own choice.
pub(crate) fn is_generated_artefact_path(path: &str) -> bool {
    let path = path.trim().trim_matches('"');
    let segments: Vec<&str> = path.split('/').collect();
    if segments
        .iter()
        .any(|seg| *seg == "__pycache__" || *seg == ".pytest_cache")
    {
        return true;
    }
    if path.ends_with(".pyc") {
        return true;
    }
    segments
        .windows(2)
        .any(|pair| pair[0] == "node_modules" && pair[1] == ".cache")
}

/// 2026-09-29 (b1 forensics, django-11964): lockfiles a package manager
/// writes. `npm install`, told to by the brief, created a 3,197-line
/// `package-lock.json`; the session-end checkpoint committed it and the review
/// window refused the 119,323-character diff. Deliberately NOT part of
/// [`is_generated_artefact_path`]: a task may legitimately change a tracked
/// lockfile (a dependency bump), and that predicate unstages tracked matches
/// at the checkpoint. These names are left out of the measured review diff
/// and listed there by name ([`is_review_excluded_artefact_path`]), and a
/// NEW one no edit/write tool created is never checkpointed. The names are
/// the brief's own lockfile set (`dispatch_brief::LOCKFILE_NAMES`) plus
/// `pdm.lock`.
pub(crate) fn is_lockfile_path(path: &str) -> bool {
    let path = path.trim().trim_matches('"');
    let name = path.rsplit('/').next().unwrap_or(path);
    super::dispatch_brief::LOCKFILE_NAMES.contains(&name) || name == "pdm.lock"
}

/// Everything the diff measured for review (and for its size window) leaves
/// out of the diff text, naming each file with its size instead: regenerated
/// artefacts ([`is_generated_artefact_path`]), lockfiles
/// ([`is_lockfile_path`]), and anything under an installed-dependency or
/// packaging-metadata directory (`node_modules/`, `*.egg-info/`).
pub(crate) fn is_review_excluded_artefact_path(path: &str) -> bool {
    if is_generated_artefact_path(path) || is_lockfile_path(path) {
        return true;
    }
    let path = path.trim().trim_matches('"');
    path.split('/')
        .any(|seg| seg == "node_modules" || seg.ends_with(".egg-info"))
}

// ── 2026-09-29 (b1 forensics, sympy-14711): the run's own wall clock ────────
//
// A correct fix sat committed from 09:17:36 while a bare `pytest` criterion
// ran the whole sympy suite for 600 s and a worker's model call then hung for
// 14.5 minutes, until the bench's wall killed the process. Nothing in the
// process knew how much of the run was left. It does: the eval (and any
// headless run) sets `PERMAGENT_HEADLESS_DRAIN_SECS`, measured from process
// start (`PERMAGENT_HEADLESS_STARTED_AT`), and the process is killed shortly
// after it runs out. Verification, provider calls and the worker's turn loop
// read the remaining wall from here and keep a reserve for review and landing.

/// Env override for [`DEFAULT_RUN_WALL_RESERVE_SECS`].
pub const RUN_WALL_RESERVE_SECS_ENV: &str = "PERMAGENT_RUN_WALL_RESERVE_SECS";

/// How much of the run's wall clock is kept back for review and landing: a
/// check is time-boxed to leave it, and a worker with a verified, committed
/// candidate stops starting turns once less than this remains. Sized for one
/// review ladder step (a reviewer answer within about two minutes) plus the
/// landing's git work.
pub const DEFAULT_RUN_WALL_RESERVE_SECS: u64 = 180;

/// What a check run as part of landing itself (the hold's fresh verify,
/// salvage — any verify without a worker session) keeps back of the run's
/// wall clock: enough for the landing's own git work, not the whole
/// [`DEFAULT_RUN_WALL_RESERVE_SECS`] a worker's checks leave for review and
/// landing — the reserve exists for exactly this check.
pub const LANDING_CHECK_WALL_MARGIN_SECS: u64 = 30;

/// [`LANDING_CHECK_WALL_MARGIN_SECS`], never more than the configured
/// reserve.
pub fn landing_check_wall_margin() -> Duration {
    Duration::from_secs(LANDING_CHECK_WALL_MARGIN_SECS).min(run_wall_reserve())
}

/// The configured reserve ([`RUN_WALL_RESERVE_SECS_ENV`], else
/// [`DEFAULT_RUN_WALL_RESERVE_SECS`]).
pub fn run_wall_reserve() -> Duration {
    let secs = std::env::var(RUN_WALL_RESERVE_SECS_ENV)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_RUN_WALL_RESERVE_SECS);
    Duration::from_secs(secs)
}

/// Pure: the wall left of a `drain_secs` run started at `started_at_unix`,
/// at `now_unix`. Never more than `drain_secs`; zero once it is spent.
pub fn remaining_run_wall_at(drain_secs: u64, started_at_unix: i64, now_unix: i64) -> Duration {
    let elapsed = now_unix.saturating_sub(started_at_unix).max(0) as u64;
    Duration::from_secs(drain_secs.saturating_sub(elapsed))
}

/// How much of this run's wall clock is left, or `None` when this process is
/// not a bounded headless run (interactive, tests, a drain of `0`, or a CLI
/// that did not stamp its start). The same two env vars and arithmetic the
/// drain's own cap uses.
pub fn remaining_run_wall() -> Option<Duration> {
    let drain_secs: u64 = std::env::var("PERMAGENT_HEADLESS_DRAIN_SECS")
        .ok()?
        .trim()
        .parse()
        .ok()
        .filter(|secs| *secs > 0)?;
    let started_at: i64 = std::env::var(super::orchestrator::PERMAGENT_HEADLESS_STARTED_AT_ENV)
        .ok()?
        .trim()
        .parse()
        .ok()?;
    Some(remaining_run_wall_at(
        drain_secs,
        started_at,
        chrono::Utc::now().timestamp(),
    ))
}

/// Pure: whether `remaining` wall is below `reserve` (`None`: unbounded run,
/// never below).
pub fn wall_below_reserve(remaining: Option<Duration>, reserve: Duration) -> bool {
    remaining.is_some_and(|remaining| remaining < reserve)
}

/// Whether this run's remaining wall has fallen below the reserve.
pub fn run_wall_below_reserve() -> bool {
    wall_below_reserve(remaining_run_wall(), run_wall_reserve())
}

/// Pure: the time box for one check: `min(configured, remaining − reserve)`.
/// `configured` of `None` means no configured timeout. Returns `None` for "no
/// bound at all" (unbounded run and no configured timeout); `Some(ZERO)`
/// when the run has no time left for the check beyond its reserve.
pub fn check_time_box(
    configured: Option<Duration>,
    remaining: Option<Duration>,
    reserve: Duration,
) -> Option<Duration> {
    let wall = remaining.map(|remaining| remaining.saturating_sub(reserve));
    match (configured, wall) {
        (Some(configured), Some(wall)) => Some(configured.min(wall)),
        (Some(configured), None) => Some(configured),
        (None, wall) => wall,
    }
}

/// R62d (A61 Miss 5, s4 `select-failing-test-decompose-before-create`): the
/// teardown checkpoint's `git add -A` and the workers' own `git add -A`
/// committed `__pycache__/*.pyc` (`709375b checkpoint…`, `d190c7c
/// Checkpoint: regenerated bytecode artifacts`). Once the next goal ran the
/// tests, the now-tracked bytecode was rewritten, read as uncommitted work,
/// and a goal whose verify passed was held.
///
/// Git never reads a linked worktree's own `$GIT_DIR/info/exclude`
/// (`.git/worktrees/<id>/info/exclude`): `info/` resolves to the COMMON dir
/// for every worktree, which `git rev-parse --git-path info/exclude` reports.
/// So the patterns go there — the one exclude file git actually consults for
/// this worktree. That file is shared with the main checkout and every other
/// worktree of the repo; the patterns only ever hide UNTRACKED regenerated
/// artefacts (an ignore rule never affects a tracked file), and the per-
/// worktree alternative (`extensions.worktreeConfig` +
/// `core.excludesFile`) would change the repository's format for every tool
/// that opens it. Idempotent: only missing lines are appended, so repeated
/// dispatches and concurrent worktree creation at worst duplicate a line.
pub(crate) async fn install_generated_artefact_excludes(worktree: &Path) -> Result<(), String> {
    let git_out = |args: Vec<&'static str>| {
        let mut cmd = Command::new("git");
        cmd.arg("-C")
            .arg(worktree)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        configure_subprocess(&mut cmd);
        cmd
    };
    let output = git_out(vec!["rev-parse", "--git-path", "info/exclude"])
        .output()
        .await
        .map_err(|e| format!("git rev-parse --git-path: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "git rev-parse --git-path info/exclude failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let reported = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
    // `--git-path` may answer relative to the directory git ran in.
    let exclude_path = if reported.is_absolute() {
        reported
    } else {
        worktree.join(reported)
    };

    let mut patterns: Vec<&str> = GENERATED_ARTEFACT_EXCLUDES.to_vec();
    let tracked_target = git_out(vec!["ls-files", "--", ":(glob)**/target/**"])
        .output()
        .await
        .map_err(|e| format!("git ls-files: {e}"))?;
    if tracked_target.status.success() && tracked_target.stdout.iter().all(u8::is_ascii_whitespace)
    {
        patterns.push(CARGO_TARGET_EXCLUDE);
    }

    let existing = match tokio::fs::read_to_string(&exclude_path).await {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("read {}: {e}", exclude_path.display())),
    };
    let present: HashSet<&str> = existing.lines().map(str::trim).collect();
    let missing: Vec<&str> = patterns
        .into_iter()
        .filter(|pattern| !present.contains(pattern))
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    let mut block = String::new();
    if !existing.is_empty() && !existing.ends_with('\n') {
        block.push('\n');
    }
    if !present.contains(GENERATED_ARTEFACT_EXCLUDE_HEADER) {
        block.push_str(GENERATED_ARTEFACT_EXCLUDE_HEADER);
        block.push('\n');
    }
    for pattern in missing {
        block.push_str(pattern);
        block.push('\n');
    }
    if let Some(parent) = exclude_path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    use tokio::io::AsyncWriteExt;
    let mut file = tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&exclude_path)
        .await
        .map_err(|e| format!("open {}: {e}", exclude_path.display()))?;
    file.write_all(block.as_bytes())
        .await
        .map_err(|e| format!("append {}: {e}", exclude_path.display()))?;
    Ok(())
}

/// Resolve the isolated worktree an internal goal runs in. Failure is fatal
/// to the dispatch (P1-5): the fallback used to be the user's project root,
/// where the completion path had no worktree to scan, so a worker's commits
/// reached the user's repo unscanned.
pub(crate) async fn resolve_internal_isolation(
    working_dir: &Path,
    baseline: Option<&str>,
    run_id: &str,
) -> Result<(PathBuf, String), String> {
    let baseline = baseline.ok_or_else(|| {
        "Internal goal dispatch requires a git baseline commit, but the project root is not a git repository".to_string()
    })?;
    let worktree = create_goal_worktree(working_dir, baseline, run_id).await?;
    // The path is not handed on: an in-process worker gets no env at dispatch,
    // its shell finds the hooks from its cwd ([`goal_worktree_hooks_dir`]).
    let _ = install_work_base_hooks(&worktree).await;
    Ok((worktree, baseline.to_string()))
}

/// Y3: repoint an already-created internal-worker session's persisted
/// `working_dir` at its resolved goal worktree.
///
/// [`InternalSubagentEngine::spawn`] must create the session (to mint a
/// session id) *before* [`resolve_internal_isolation`] can run (the worktree's
/// branch name is `goal/<session_id>`), so the session row is born pointed at
/// the caller's `task.working_dir` — the PRIMARY checkout, never a worktree.
/// This call closes that window before the subagent's reply loop starts.
///
/// This DB column is the one and only source every downstream consumer reads
/// for the worker's tool cwd: `ToolCallContext` in
/// `agent.rs::dispatch_tool_call` is built from `session.working_dir.clone()`,
/// which the developer tools' shell/edit/write/tree/search clients all
/// resolve relative paths against; the write jail's containment root
/// (`security/write_jail.rs::WriteJailInspector::session_row`) reads
/// the identical column to decide what counts as "inside" vs. an
/// approval-gated write "outside" the worker's sandbox.
/// `TaskConfig::parent_working_dir`, set to this same worktree a few lines
/// below in `spawn`, is NOT one of those consumers — nothing in
/// `subagent_handler.rs::get_agent_messages`
/// reads it back out for cwd purposes, so setting it alone (the prior state)
/// left the worker running in, and the write jail silently allowing writes
/// to, the primary checkout.
async fn point_session_at_worktree(
    session_manager: &SessionManager,
    session_id: &str,
    worktree: &Path,
) -> Result<(), String> {
    session_manager
        .update(session_id)
        .working_dir(worktree.to_path_buf())
        .apply()
        .await
        .map_err(|e| format!("Failed to point goal session {session_id} at its worktree: {e}"))
}

/// The neutral git identity the harness commits under when it, not a worker,
/// makes a commit: the non-git project's baseline
/// ([`ensure_headless_git_baseline`], written as local config) and the
/// teardown checkpoint (`orchestrator::checkpoint_uncommitted_changes_in`,
/// passed with `-c` on that one command).
pub(crate) const HARNESS_GIT_USER_NAME: &str = "permagent";
/// See [`HARNESS_GIT_USER_NAME`].
pub(crate) const HARNESS_GIT_USER_EMAIL: &str = "permagent@localhost";

/// Git options that keep the project's hooks out of a command the harness itself runs in
/// a goal's folder: with `core.hooksPath` in a tracked folder the hooks are files a worker
/// can edit, so they would run the worker's code outside its sandbox, and a hook that
/// fails or hangs would strand the work.
pub const NO_PROJECT_HOOKS: [&str; 2] = ["-c", "core.hooksPath=/dev/null"];

/// Harness loop, Lane V (V3): a headless Auto roadmap's project may have no
/// git history at all — a fresh eval workspace, or any brand-new non-git
/// directory a real dogfood project could equally start from.
/// [`resolve_internal_isolation`] refuses dispatch outright when that
/// happens (P1-5, above), which is correct for every other caller: the
/// project root not being a repo used to mean a worker's commits landed
/// straight in the user's real repo, unscanned. Only for a headless Auto
/// roadmap does creating the missing baseline become the caller's job rather
/// than a hard refusal — the caller (`orchestrator.rs`'s
/// `handle_create_roadmap`) checks the installed `HeadlessDispatchPolicy`
/// before ever calling this; this function itself has no opinion on who may
/// call it and performs no such check.
///
/// `git init`, a LOCAL-only identity (`git -C <root> config`, never
/// `--global` — this must never touch the user's own git identity, and must
/// never fail on a machine with no global `user.name`/`user.email`
/// configured, exactly the state a fresh headless sandbox is in), stage
/// everything, and commit once (`--allow-empty`, so a genuinely empty
/// directory still gets a valid baseline rather than a confusing "nothing to
/// commit" failure).
///
/// Returns the new HEAD commit id on success. Returns `None` when `root` is
/// already inside a git repository (nothing to do — never double-init) or
/// when the init/commit sequence itself failed for any reason (the caller
/// then falls through to `resolve_internal_isolation`'s ordinary, unchanged
/// refusal — this function is additive, never a replacement for that
/// safety invariant).
pub(crate) async fn ensure_headless_git_baseline(root: &Path, roadmap_id: &str) -> Option<String> {
    // Already a repo (or nested inside one) — nothing to do. Any OTHER
    // reason `git` failed here still lands on the unchanged refusal path
    // below via a `None` return; never double-init.
    if !git_text(root, &["rev-parse", "--is-inside-work-tree"])
        .await
        .is_empty()
    {
        return None;
    }

    let mut init = Command::new("git");
    init.arg("-C")
        .arg(root)
        .arg("init")
        .arg("--quiet")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    configure_subprocess(&mut init);
    if !init.status().await.map(|s| s.success()).unwrap_or(false) {
        return None;
    }

    for (key, value) in [
        ("user.name", HARNESS_GIT_USER_NAME),
        ("user.email", HARNESS_GIT_USER_EMAIL),
    ] {
        let mut cfg = Command::new("git");
        cfg.arg("-C")
            .arg(root)
            .arg("config")
            .arg(key)
            .arg(value)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        configure_subprocess(&mut cfg);
        if !cfg.status().await.map(|s| s.success()).unwrap_or(false) {
            return None;
        }
    }

    let mut add = Command::new("git");
    add.arg("-C")
        .arg(root)
        .arg("add")
        .arg("-A")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    configure_subprocess(&mut add);
    if !add.status().await.map(|s| s.success()).unwrap_or(false) {
        return None;
    }

    let mut commit = Command::new("git");
    commit
        .arg("-C")
        .arg(root)
        .arg("commit")
        .arg("--quiet")
        .arg("--allow-empty")
        .arg("-m")
        .arg(format!("permagent: baseline before roadmap {roadmap_id}"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    configure_subprocess(&mut commit);
    if !commit.status().await.map(|s| s.success()).unwrap_or(false) {
        return None;
    }

    let head = git_text(root, &["rev-parse", "HEAD"]).await;
    (!head.is_empty()).then_some(head)
}

/// Fix (#523): install per-worktree git hooks that record the worker's TRUE base
/// commit — the parent of its FIRST commit, re-captured if the worker rebases that
/// commit (e.g. onto a trunk that moved in the meantime). This is the only
/// anchor that is correct for N commits AND robust to a fast-forward/rebase after
/// dispatch; it cannot be computed at completion, because the history does not tell
/// the worker's commits from those a fast-forward or a rebase put below them.
///
/// The hooks live inside the worktree's private git dir, so `git worktree remove`
/// (#511) reaps them automatically. Beside them goes the config file that sets
/// `core.hooksPath` to their directory; only the worker's ephemeral env refers to
/// it ([`worker_git_env`]) — the user's repo config is never modified.
/// `post-commit` runs even under `--no-verify`. Returns the hooks directory, or
/// `None` if the hooks could not be installed (the verifier then records
/// Uncertain rather than diffing a possibly-stale base — we never silently fall
/// back to a weaker anchor).
pub(crate) async fn install_work_base_hooks(worktree: &Path) -> Option<PathBuf> {
    let git_dir = git_text(worktree, &["rev-parse", "--absolute-git-dir"]).await;
    if git_dir.is_empty() {
        tracing::error!(
            target: "permagentd::brain",
            worktree = %worktree.display(),
            "could not resolve git dir to install work-base hooks (#523) — \
             verification will be Uncertain for this goal"
        );
        return None;
    }
    let hooks_dir = work_base_hooks_dir(&git_dir);
    let work_base_file = hooks_dir.join("work_base");
    if let Err(e) = tokio::fs::create_dir_all(&hooks_dir).await {
        tracing::error!(
            target: "permagentd::brain",
            dir = %hooks_dir.display(),
            "failed to create work-base hooks dir (#523): {} — verification will be Uncertain",
            e
        );
        return None;
    }

    // Path is fully controlled by us; single-quote it (escaping any literal quote)
    // so a worktree path with spaces is safe inside the POSIX hook scripts.
    let wbf = work_base_file.to_string_lossy().replace('\'', "'\\''");
    let work_head_file = hooks_dir.join("work_head");
    let whf = work_head_file.to_string_lossy().replace('\'', "'\\''");
    // At commit time, record BOTH the worker's true base (parent of its FIRST
    // commit, write-once — #523) AND its true head (current HEAD, last-wins —
    // #531). Completion reviews the worktree's HEAD; the recorded head is the
    // witness that tells it when that HEAD has lost a commit of the worker
    // ([`work_missing_from_head`]).
    let post_commit = format!(
        "#!/bin/sh\n\
         # Permagent (#523/#531): record the worker's true base (parent of FIRST commit,\n\
         # write-once) and true head (current HEAD, last-wins) at commit time.\n\
         h=\"$(git rev-parse HEAD 2>/dev/null)\" && printf '%s\\n' \"$h\" > '{whf}'\n\
         f='{wbf}'\n\
         [ -f \"$f\" ] && exit 0\n\
         p=\"$(git rev-parse HEAD^ 2>/dev/null)\" && printf '%s\\n' \"$p\" > \"$f\"\n\
         exit 0\n"
    );
    // On rebase (worker integrated a concurrent push), the commits are reparented;
    // re-capture the parent of the earliest rewritten commit = the NEW base, and
    // the rebased tip = the NEW head. Git leaves out the commits it did not have to
    // rewrite, so that parent can be one of the worker's own commits: it is when it
    // lies on the first-parent chain of the old commits above the recorded base. The
    // recorded base then stays, and it also stays when git cannot answer: a base that
    // is too old shows too much, a base that is too new hides work.
    let post_rewrite = format!(
        "#!/bin/sh\n\
         # Permagent (#523/#531): after a rebase (concurrent-push integration) re-capture\n\
         # BOTH the base (parent of the earliest rewritten commit, unless it is a commit\n\
         # of the worker) and the head (the rebased tip = newest rewritten commit) from\n\
         # the rewrite MAP on stdin. The map ('old new' per commit, oldest first) is\n\
         # authoritative; reading `git rev-parse HEAD` here races the rebase's ref update\n\
         # and intermittently reads empty (#531).\n\
         [ \"$1\" = rebase ] || exit 0\n\
         map=\"$(cat)\"\n\
         [ -n \"$map\" ] || exit 0\n\
         first=\"$(printf '%s\\n' \"$map\" | head -n1 | awk '{{print $2}}')\"\n\
         last=\"$(printf '%s\\n' \"$map\" | tail -n1 | awk '{{print $2}}')\"\n\
         p=\"$(git rev-parse --verify --quiet \"${{first}}^\")\"\n\
         b=\"$(cat '{wbf}' 2>/dev/null)\"\n\
         if [ -n \"$b\" ]; then\n\
         own=\"$(printf '^%s\\n%s\\n' \"$b\" \"$map\" | awk '{{print $1}}' | git rev-list --first-parent --stdin 2>/dev/null)\" || p=\n\
         case \"$own\" in *\"$p\"*) p= ;; esac\n\
         fi\n\
         [ -n \"$p\" ] && printf '%s\\n' \"$p\" > '{wbf}'\n\
         [ -n \"$last\" ] && printf '%s\\n' \"$last\" > '{whf}'\n\
         exit 0\n"
    );

    for (name, body) in [("post-commit", post_commit), ("post-rewrite", post_rewrite)] {
        let path = hooks_dir.join(name);
        if let Err(e) = tokio::fs::write(&path, body).await {
            tracing::error!(
                target: "permagentd::brain",
                hook = %path.display(),
                "failed to write work-base hook (#523): {} — verification will be Uncertain",
                e
            );
            return None;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755));
        }
    }

    // Last, because its presence stands for a complete installation
    // ([`goal_worktree_hooks_dir`]). Git writes the file, so quoting is git's job.
    // The git dir also goes into the include's key ([`worker_git_env`]), and git
    // refuses a key with a newline: every git command of the worker would fail.
    let config = work_base_hooks_config(&hooks_dir);
    let configured = !git_dir.contains('\n')
        && git_try(
            worktree,
            &[
                "config",
                "-f",
                &config.to_string_lossy(),
                "core.hooksPath",
                &hooks_dir.to_string_lossy(),
            ],
        )
        .await
        .is_some();
    if !configured {
        tracing::error!(
            target: "permagentd::brain",
            config = %config.display(),
            "failed to write the work-base hooks config (#523) — verification will be Uncertain"
        );
        return None;
    }
    Some(hooks_dir)
}

/// The hooks directory the work-base capture lives in, inside a worktree's
/// private git dir (#523). Single source of truth for install and read-back;
/// [`worker_git_env`] takes its parent for the git dir.
fn work_base_hooks_dir(git_dir: &str) -> PathBuf {
    PathBuf::from(git_dir).join("permagent-base-hooks")
}

/// The git config file in `hooks_dir` that sets `core.hooksPath` to it.
fn work_base_hooks_config(hooks_dir: &Path) -> PathBuf {
    hooks_dir.join("gitconfig")
}

/// The work-base hooks of the goal worktree `working_dir` lies in, if
/// [`install_work_base_hooks`] completed there. The in-process worker's shell asks
/// before every command, so this reads `.git` itself and starts no git process.
pub(crate) fn goal_worktree_hooks_dir(working_dir: &Path) -> Option<PathBuf> {
    let root = crate::security::write_jail::goal_worktree_root(working_dir)?;
    let hooks_dir = work_base_hooks_dir(&checkout_git_dir(&root)?.to_string_lossy());
    work_base_hooks_config(&hooks_dir)
        .is_file()
        .then_some(hooks_dir)
}

/// The git dir of the checkout at `root`, spelled as `git rev-parse
/// --absolute-git-dir` prints it: git compares an include condition as text.
/// In a linked worktree `.git` is a file that names the git dir; in a main
/// checkout `.git` is the git dir.
fn checkout_git_dir(root: &Path) -> Option<PathBuf> {
    let dot_git = root.join(".git");
    if dot_git.is_dir() {
        return std::fs::canonicalize(dot_git).ok();
    }
    let text = read_dot_git_file(&dot_git)?;
    let git_dir = Path::new(text.strip_prefix("gitdir:")?.trim());
    if git_dir.is_absolute() {
        // Git wrote the real path. `canonicalize` may spell it differently
        // (`\\?\` on Windows).
        return Some(git_dir.to_path_buf());
    }
    std::fs::canonicalize(root.join(git_dir)).ok()
}

/// More than any `.git` file needs: it holds one path.
const DOT_GIT_FILE_MAX_BYTES: u64 = 8 * 1024;

/// The text of the `.git` file at `path`. The worker can put anything there, and
/// its next command waits for this read: so never wait for a FIFO, and never read
/// more than the limit.
fn read_dot_git_file(path: &Path) -> Option<String> {
    use std::io::Read as _;

    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut text = String::new();
    file.take(DOT_GIT_FILE_MAX_BYTES + 1)
        .read_to_string(&mut text)
        .ok()?;
    (text.len() as u64 <= DOT_GIT_FILE_MAX_BYTES).then_some(text)
}

/// Read the worker's true base SHA recorded by the work-base hooks (#523), if
/// present. Resolves the worktree's private git dir, so it works from the live
/// dispatch path and the restart-recovery path alike. `None` when the hook did
/// not fire (the verifier then records Uncertain rather than guessing a base).
async fn read_work_base(worktree: &Path) -> Option<String> {
    read_recorded_commit(worktree, "work_base").await
}

/// Read the worker's LAST commit as the work-base hooks recorded it (#531;
/// last-wins, re-captured on rebase). Mirrors [`read_work_base`]. `None` when the
/// hook did not fire. It bears witness to work the worker committed and is not the
/// commit to review: a reset or a checkout leaves it behind and a merge passes it,
/// and these hooks see none of them.
async fn read_work_head(worktree: &Path) -> Option<String> {
    read_recorded_commit(worktree, "work_head").await
}

/// The commit in the work-base hooks' file `name`. Only a full id counts: the
/// worker can write there, and the id ends up in a command shown to the owner.
async fn read_recorded_commit(worktree: &Path, name: &str) -> Option<String> {
    let git_dir = git_text(worktree, &["rev-parse", "--absolute-git-dir"]).await;
    if git_dir.is_empty() {
        return None;
    }
    let file = work_base_hooks_dir(&git_dir).join(name);
    let commit = tokio::fs::read_to_string(&file).await.ok()?;
    let commit = commit.trim();
    super::review_context::validate_full_sha(commit).ok()?;
    Some(commit.to_string())
}

async fn head_contains(worktree: &Path, commit: &str) -> bool {
    git_try(worktree, &["merge-base", "--is-ancestor", commit, "HEAD"])
        .await
        .is_some()
}

/// Whether the worktree's HEAD contains the worker's last recorded commit; `true`
/// without a record. For gates that credit HEAD with a check that passed earlier, or
/// with having no change: a reset is the worker's decision, but the check may have
/// run on the commit it dropped.
pub(crate) async fn head_contains_worker_commit(worktree: &Path) -> bool {
    match read_work_head(worktree).await {
        Some(recorded) => head_contains(worktree, &recorded).await,
        None => true,
    }
}

/// A commit of this run that the worktree's HEAD does not contain, so that nothing
/// scanned or tested it. On the run's own goal branch there is none: what a reset
/// drops there is the worker's decision. A HEAD elsewhere (detached, another
/// branch, an unfinished rebase) is no such decision. `None` without a record and
/// outside a goal worktree.
pub(crate) async fn work_missing_from_head(worktree: &Path) -> Option<String> {
    let recorded = read_work_head(worktree).await?;
    let run_id = super::worktree_env::goal_worktree_run_id(worktree)?;
    let own_branch = format!("refs/heads/{}", goal_branch_name(&run_id));
    if git_text(worktree, &["rev-parse", "--symbolic-full-name", "HEAD"]).await == own_branch {
        return None;
    }
    if !head_contains(worktree, &recorded).await {
        return Some(recorded);
    }
    // An unfinished rebase can have moved the record to the commits it already
    // applied. Then only the goal branch still names the others.
    git_line(
        worktree,
        &[
            "for-each-ref",
            "--no-merged=HEAD",
            "--format=%(objectname)",
            &own_branch,
        ],
    )
    .await
}

/// Detect git stderr messages caused by macOS iCloud Drive / FileProvider
/// evicting `.git/objects/pack/*.pack` or other repository files to the cloud.
fn is_cloud_hydration_error(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    lower.contains("mmap failed")
        || lower.contains("operation canceled")
        || lower.contains("dataless")
        || lower.contains("resource deadlock avoided")
}

/// Inspect `<repo>/.git` (and `.git/objects/pack`) for cloud-evicted entries:
/// `.icloud` placeholder files or Unix sparse/dataless files (`st_blocks == 0 && st_size > 0`).
fn find_cloud_evicted_git_entries(repo: &Path) -> Vec<PathBuf> {
    let git_dir = repo.join(".git");
    let mut evicted = Vec::new();
    let dirs_to_scan = [git_dir.clone(), git_dir.join("objects").join("pack")];

    for dir in dirs_to_scan {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name();
            if name.to_string_lossy().ends_with(".icloud") {
                evicted.push(path);
                continue;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if let Ok(meta) = entry.metadata() {
                    if meta.is_file() && meta.size() > 0 && meta.blocks() == 0 {
                        evicted.push(path);
                    }
                }
            }
        }
    }
    evicted
}

/// Request macOS iCloud hydration (`brctl download`) for a repository's `.git`
/// directory, then pause and poll until evicted files are downloaded locally.
/// Alerts the user on stderr and logs when waiting or if hydration times out.
async fn ensure_cloud_git_hydrated(repo: &Path, baseline: &str, force: bool) -> Result<(), String> {
    let evicted = find_cloud_evicted_git_entries(repo);
    if evicted.is_empty() && !force {
        return Ok(());
    }

    let timeout_secs: u64 = std::env::var("PERMAGENT_CLOUD_HYDRATION_TIMEOUT_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(90);

    let msg = format!(
        "[permagent] Cloud-synced repository '{}' has {} evicted .git file(s); \
         requesting iCloud download and waiting up to {}s for local hydration...",
        repo.display(),
        evicted.len().max(1),
        timeout_secs
    );
    tracing::warn!(target: "permagentd::brain", "{msg}");
    eprintln!("{msg}");

    // Trigger macOS iCloud download on `.git`, `.git/objects/pack`, and any
    // specific evicted entries. Best-effort: non-macOS systems skip `brctl`.
    let git_dir = repo.join(".git");
    let mut targets = vec![git_dir.clone(), git_dir.join("objects").join("pack")];
    targets.extend(evicted.iter().take(10).cloned());
    for target in &targets {
        if target.exists() {
            let mut brctl = Command::new("brctl");
            brctl
                .arg("download")
                .arg(target)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            configure_subprocess(&mut brctl);
            let _ = brctl.status().await;
        }
    }

    let started = std::time::Instant::now();
    let deadline = started + Duration::from_secs(timeout_secs);
    let mut last_alert = started;

    loop {
        let remaining = find_cloud_evicted_git_entries(repo);
        let baseline_ok = crate::steward::hygiene::git_checked(
            repo,
            &["cat-file", "-e", &format!("{baseline}^{{commit}}")],
        )
        .await
        .is_some();

        if remaining.is_empty() && baseline_ok {
            let elapsed = started.elapsed().as_secs();
            let done_msg = format!(
                "[permagent] Cloud-synced .git hydrated for '{}' after {}s; resuming worktree creation.",
                repo.display(),
                elapsed
            );
            tracing::info!(target: "permagentd::brain", "{done_msg}");
            eprintln!("{done_msg}");
            return Ok(());
        }

        if std::time::Instant::now() >= deadline {
            let sample: Vec<String> = remaining
                .iter()
                .take(3)
                .map(|p| p.display().to_string())
                .collect();
            let alert = format!(
                "ALERT: Cloud-synced repository '{}' is still waiting on iCloud hydration after {}s \
                 ({} evicted .git file(s){}). Right-click the folder in Finder → 'Keep Downloaded' \
                 (or run `brctl download \"{}/.git\"`) and retry.",
                repo.display(),
                timeout_secs,
                remaining.len(),
                if sample.is_empty() {
                    String::new()
                } else {
                    format!(": {}", sample.join(", "))
                },
                repo.display()
            );
            tracing::error!(target: "permagentd::brain", "{alert}");
            eprintln!("[permagent] {alert}");
            return Err(alert);
        }

        if last_alert.elapsed() >= Duration::from_secs(10) {
            let wait_msg = format!(
                "[permagent] Still waiting for iCloud to hydrate '{}' ({}s elapsed, {} evicted file(s) remaining)...",
                repo.display(),
                started.elapsed().as_secs(),
                remaining.len()
            );
            tracing::warn!(target: "permagentd::brain", "{wait_msg}");
            eprintln!("{wait_msg}");
            last_alert = std::time::Instant::now();
        }

        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

/// Directory holding every goal worktree, keyed by run id. Single source of
/// truth for both creation and reaping (#504).
///
/// Normally `<repo_parent>/.permagent-goal-worktrees`. When `repo` lives inside
/// a cloud-synced folder (e.g. macOS iCloud Drive), place the worktree base on
/// fast local disk (`~/.permagent/worktrees/.permagent-goal-worktrees`) while
/// preserving the `.permagent-goal-worktrees/<run_id>` path contract used by
/// `write_jail` and `session_manager`.
pub(crate) const GOAL_WORKTREES_DIR: &str = ".permagent-goal-worktrees";

fn goal_worktrees_dir(repo: &Path) -> PathBuf {
    if is_cloud_synced_path(repo) {
        let local_root = dirs::home_dir()
            .map(|h| h.join(".permagent").join("worktrees"))
            .unwrap_or_else(|| std::env::temp_dir().join("permagent-worktrees"));
        return local_root.join(GOAL_WORKTREES_DIR);
    }
    repo.parent().unwrap_or(repo).join(GOAL_WORKTREES_DIR)
}

// The #504 reap primitives live in `crate::steward::hygiene`, shared with the
// Steward's git-health lane; `ReapOutcome` is re-exported here so existing
// paths keep resolving.
pub use crate::steward::hygiene::ReapOutcome;
use crate::steward::hygiene::{git_checked, has_commits_on_no_ref, remove_worktree_dir};

/// Reap a single goal worktree once its goal is terminal (#504).
///
/// The worktree goes only when removing it loses nothing, for a Cancelled goal
/// as for a Complete one. Its branch outlives it and need not be on any remote;
/// a commit no ref holds, an uncommitted change or a directory git cannot read
/// keeps the worktree (a lingering dir beats deleting unreviewed work).
///
/// `allow_unpushed` skips those questions. It is `true` ONLY for a best-of-N
/// scratch candidate, whose work was judged and dropped.
pub async fn reap_goal_worktree(repo: &Path, run_id: &str, allow_unpushed: bool) -> ReapOutcome {
    let dest = goal_worktrees_dir(repo).join(run_id);
    if !dest.exists() {
        return ReapOutcome::Absent;
    }

    if !allow_unpushed {
        match would_lose_commits(&dest).await {
            Some(true) => {
                tracing::info!(
                    target: "permagentd::brain",
                    "reaper: keeping worktree {} — it has commits no branch, tag or remote holds",
                    dest.display()
                );
                return ReapOutcome::SkippedUnpushed;
            }
            None => {
                tracing::warn!(
                    target: "permagentd::brain",
                    "reaper: keeping worktree {} — git cannot read it, protecting potential unreviewed work",
                    dest.display()
                );
                return ReapOutcome::SkippedUnpushed;
            }
            Some(false) => {}
        }
        if may_have_uncommitted_changes(&dest).await {
            tracing::info!(
                target: "permagentd::brain",
                "reaper: keeping worktree {} — it has uncommitted changes",
                dest.display()
            );
            return ReapOutcome::SkippedUnpushed;
        }
    }

    let outcome = remove_worktree_dir(repo, &dest).await;
    // K1: the worktree's own environment (venv, scratch, log) goes with it;
    // the shared package caches stay.
    if matches!(
        outcome,
        ReapOutcome::RemovedTracked | ReapOutcome::RemovedOrphaned
    ) {
        super::worktree_env::remove_run_env(run_id).await;
    }
    outcome
}

/// Whether a commit would go with the worktree `dest`, because no branch, tag or
/// remote holds it: one below its `HEAD`, or the run's last one when `HEAD` has
/// left it ([`work_missing_from_head`]). `None` when git cannot tell.
async fn would_lose_commits(dest: &Path) -> Option<bool> {
    if has_commits_on_no_ref(dest, "HEAD").await? {
        return Some(true);
    }
    match work_missing_from_head(dest).await {
        Some(commit) => has_commits_on_no_ref(dest, &commit).await,
        None => Some(false),
    }
}

/// An uncommitted change exists only in the worktree, so when git cannot say
/// whether there is one, there may be.
async fn may_have_uncommitted_changes(dest: &Path) -> bool {
    super::orchestrator::has_uncommitted_changes(dest)
        .await
        .unwrap_or(true)
}

/// Commit-message reasons for [`checkpoint_before_forced_reap`].
pub(crate) const CANCELLED_REAP_CHECKPOINT_REASON: &str = "goal_cancelled_reap";
pub(crate) const COMPLETE_REAP_CHECKPOINT_REASON: &str = "goal_complete_reap";

/// A reap runs `git worktree remove --force`, which deletes uncommitted changes
/// with the directory — the branch keeps only what was committed. Checkpoint
/// them onto the goal branch first, through the same credential-scanned commit
/// the teardown and timeout paths use
/// (`orchestrator::checkpoint_uncommitted_changes_in`), so the branch keeps
/// the work. Never pushes.
///
/// Returns whether the reap may go ahead: `false` when changes are left that
/// were not committed, because the worktree is then their only copy. That is so
/// when the credential guard flagged them, when git failed, and when `HEAD` is
/// not on the goal's own branch: another branch is not the reaper's to change,
/// and a commit on a detached `HEAD` would be held by nothing. `true` also for a
/// directory without a `.git` of its own, where git would commit to a repository
/// above it; [`reap_goal_worktree`] decides about that one.
async fn checkpoint_before_forced_reap(dest: &Path, run_id: &str, reason: &str) -> bool {
    if !dest.join(".git").exists() {
        return true;
    }
    let head = git_checked(dest, &["symbolic-ref", "--quiet", "HEAD"]).await;
    if head != Some(format!("refs/heads/{}", goal_branch_name(run_id))) {
        let changed = may_have_uncommitted_changes(dest).await;
        if changed {
            tracing::warn!(
                target: "permagentd::brain",
                "reaper: keeping worktree {} — it has uncommitted changes and is not on its goal branch",
                dest.display()
            );
        }
        return !changed;
    }
    match super::orchestrator::checkpoint_uncommitted_changes_in(dest, reason).await {
        Ok(Some(commit)) => match commit.quarantined_reason {
            None => {
                tracing::info!(
                    target: "permagentd::brain",
                    "reaper: checkpointed {} uncommitted file(s) in {} onto its goal branch ({}) \
                     before removing it",
                    commit.files,
                    dest.display(),
                    commit.sha,
                );
                true
            }
            Some(reason) => {
                tracing::warn!(
                    target: "permagentd::brain",
                    "reaper: keeping worktree {} — its uncommitted changes were flagged by the \
                     credential guard and were not committed: {reason}",
                    dest.display()
                );
                false
            }
        },
        Ok(None) => true,
        Err(e) => {
            tracing::warn!(
                target: "permagentd::brain",
                "reaper: keeping worktree {} — its uncommitted changes could not be committed: {e}",
                dest.display()
            );
            false
        }
    }
}

/// Resolve a terminal goal's worktree from its project root + run id and reap it
/// (#504). Worktrees live at `<root_parent>/.permagent-goal-worktrees/<run_id>`,
/// mirroring [`create_goal_worktree`]. Fully self-contained and best-effort:
/// every failure is logged, nothing is returned — the caller (a goal-state
/// transition, a landing or a cancel) must never depend on the reap.
///
/// Uncommitted changes go onto the goal branch first, with `checkpoint` as the
/// reason in the commit message. With `None` nothing is committed and a worktree
/// that has changes stays: for a goal whose branch was reviewed but did not
/// land, because whoever merges it by hand would merge unreviewed changes.
pub async fn reap_terminal_goal_worktree(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    project_id: &str,
    run_id: &str,
    checkpoint: Option<&str>,
) {
    let root = match crate::projects::get_project(pool, project_id).await {
        Ok(Some(p)) => p.root_path,
        _ => None,
    };
    let Some(root) = root else {
        return;
    };
    let root = PathBuf::from(root);
    if let Some(reason) = checkpoint {
        let dest = goal_worktrees_dir(&root).join(run_id);
        if !checkpoint_before_forced_reap(&dest, run_id, reason).await {
            return;
        }
    }
    let outcome = reap_goal_worktree(&root, run_id, false).await;
    tracing::info!(
        target: "permagentd::brain",
        "reaper: goal worktree {} terminal reap → {:?} (checkpoint={:?})",
        run_id, outcome, checkpoint
    );
}

/// The common git dir of the project at `repo`, or `None` when git cannot read
/// the project: then it cannot tell what is in a goal worktree either.
async fn readable_common_dir(repo: &Path) -> Option<PathBuf> {
    git_checked(repo, &["rev-parse", "HEAD"]).await?;
    let args = ["rev-parse", "--path-format=absolute", "--git-common-dir"];
    std::fs::canonicalize(git_checked(repo, &args).await?).ok()
}

/// The git dir that the `.git` FILE of `worktree` names. It need not exist any
/// more.
pub(crate) fn git_dir_named_in(worktree: &Path) -> Option<PathBuf> {
    let text = read_dot_git_file(&worktree.join(".git"))?;
    Some(worktree.join(text.strip_prefix("gitdir:")?.trim()))
}

/// The admin folder that `worktree`'s `.git` file names, when it is one of the
/// project with the git dir `common_dir`. The folder need not exist any more,
/// nor the `worktrees` folder it was in.
fn admin_dir_in(worktree: &Path, common_dir: &Path) -> Option<PathBuf> {
    let admin = git_dir_named_in(worktree)?;
    let worktrees = admin.parent()?;
    let of_project = worktrees.file_name()? == "worktrees"
        && std::fs::canonicalize(worktrees.parent()?).ok()? == common_dir;
    of_project.then_some(admin)
}

/// Whether the `.git` file of `worktree` names a repository, and another one
/// than the project with the git dir `common_dir`.
fn is_of_another_repository(worktree: &Path, common_dir: &Path) -> bool {
    read_dot_git_file(&worktree.join(".git")).is_some_and(|text| text.starts_with("gitdir:"))
        && admin_dir_in(worktree, common_dir).is_none()
}

/// Why the sweep must keep the folder at `path`, or `None` when removing it
/// loses nothing. Its own `.git` decides first: git, asked inside the folder,
/// answers for whatever repository that names.
///
/// That git cannot read a folder is no proof that it is abandoned. It is when
/// its `.git` is gone, or the admin folder that held its `HEAD`.
async fn sweep_keep_reason(path: &Path, common_dir: &Path) -> Option<&'static str> {
    match std::fs::symlink_metadata(path.join(".git")) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Ok(dot_git) if dot_git.is_file() => {}
        _ => return Some("its `.git` is not the file of a worktree"),
    }
    let Some(admin) = admin_dir_in(path, common_dir) else {
        return Some("its `.git` does not name an admin folder of this project");
    };
    match would_lose_commits(path).await {
        Some(true) => Some("it has commits no branch, tag or remote holds"),
        Some(false) => may_have_uncommitted_changes(path)
            .await
            .then_some("it has uncommitted changes"),
        None => (!matches!(admin.try_exists(), Ok(false))).then_some("git cannot read it"),
    }
}

/// Boot-time sweep reclaiming orphaned goal worktrees left by crashed or prior
/// daemon lifecycles (#504). Each goal-worktree dir under `repo`'s worktrees dir
/// that is NOT in `active_run_ids` is reaped unless that would, or might, lose
/// work ([`sweep_keep_reason`]; nothing is committed here). The projects beside
/// `repo` keep their worktrees there too; those are left to their own sweep. When
/// git cannot read the project itself, every dir stays. Returns the number of
/// dirs reclaimed.
///
/// R1b: the match used to be `starts_with("cli-")`, which is the external-CLI
/// engine's run-id shape only. Internal-engine worktrees are named by session id
/// and so were never swept in either direction — never wrongly destroyed, but
/// never cleaned up either: two of them were still on disk eleven days after
/// their goals ended. The safety model is unchanged (the active-goal exclusion
/// and the lost-work guard below are what protect work, not the name), with
/// one addition for the newly-included names: a dir that is not a git worktree at
/// all is left alone, since nothing proves Permagent created it. `cli-` dirs keep
/// their unconditional treatment — that prefix is proof enough of provenance, and
/// #504's second leak form is a `cli-` dir git no longer tracks.
pub async fn sweep_orphaned_worktrees(repo: &Path, active_run_ids: &[String]) -> usize {
    sweep_orphaned_worktrees_older_than(repo, active_run_ids, ORPHAN_SWEEP_MIN_AGE).await
}

/// A goal worktree younger than this is never treated as an orphan. The sweep
/// reclaims what earlier process lifecycles left behind; a worktree this young
/// belongs to the current one. In a headless run the boot sweep starts a few
/// seconds after launch, which is when the first goal's worktree appears, a
/// moment before the goal records the worker session id the active list is
/// built from. 2026-11-08 (GS-2): the sweep deleted that fresh worktree and
/// the run failed with "not a git repository".
pub const ORPHAN_SWEEP_MIN_AGE: Duration = Duration::from_secs(15 * 60);

/// Whether `path` was created less than `min_age` ago (its birth time, or its
/// modification time where the filesystem has none). A time in the future
/// counts as young; unreadable metadata does not, leaving the other guards.
fn created_less_than_ago(path: &Path, min_age: Duration) -> bool {
    if min_age.is_zero() {
        return false;
    }
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    match meta.created().or_else(|_| meta.modified()) {
        Ok(born) => born.elapsed().map_or(true, |age| age < min_age),
        Err(_) => false,
    }
}

/// [`sweep_orphaned_worktrees`] with an explicit minimum age (zero: no grace).
pub(crate) async fn sweep_orphaned_worktrees_older_than(
    repo: &Path,
    active_run_ids: &[String],
    min_age: Duration,
) -> usize {
    let dir = goal_worktrees_dir(repo);
    let mut entries = match tokio::fs::read_dir(&dir).await {
        Ok(e) => e,
        Err(_) => return 0, // no worktrees dir — nothing to sweep
    };
    let Some(common_dir) = readable_common_dir(repo).await else {
        tracing::warn!(
            target: "permagentd::brain",
            "sweep: git cannot read the project {}, so its worktrees under {} stay",
            repo.display(),
            dir.display()
        );
        return 0;
    };

    let mut reclaimed = 0usize;
    while let Ok(Some(entry)) = entries.next_entry().await {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let name = match path.file_name().and_then(|n| n.to_str()) {
            Some(n) if n.starts_with("cli-") => n.to_string(),
            // Any other dir must carry a `.git` entry (every git worktree has
            // one) before the sweep will touch it.
            Some(n) if path.join(".git").exists() => n.to_string(),
            _ => continue,
        };
        if active_run_ids.iter().any(|id| id == &name) {
            continue; // belongs to a live (non-terminal) goal — never reap
        }
        if is_of_another_repository(&path, &common_dir) {
            tracing::debug!(
                target: "permagentd::brain",
                "sweep: skipping {} — it is not a worktree of {}",
                path.display(),
                repo.display()
            );
            continue;
        }
        if created_less_than_ago(&path, min_age) {
            tracing::info!(
                target: "permagentd::brain",
                "sweep: keeping {} — created less than {}s ago, too new to be an orphan",
                path.display(),
                min_age.as_secs()
            );
            continue;
        }
        if let Some(reason) = sweep_keep_reason(&path, &common_dir).await {
            tracing::info!(
                target: "permagentd::brain",
                "sweep: keeping orphaned-candidate {} — {reason}",
                path.display()
            );
            continue;
        }
        match remove_worktree_dir(repo, &path).await {
            ReapOutcome::RemovedTracked | ReapOutcome::RemovedOrphaned => reclaimed += 1,
            _ => {}
        }
    }

    if reclaimed > 0 {
        tracing::info!(
            target: "permagentd::brain",
            "sweep: reclaimed {} orphaned goal worktree(s) under {}",
            reclaimed,
            dir.display()
        );
    }
    reclaimed
}

/// Build the external-CLI command. The worker runs in its own process group
/// (`process_group(0)`, unix) so a cancel or timeout can SIGKILL the whole tree
/// — the CLI plus any tool subprocesses it spawns — not just the group leader.
/// `kill_on_drop` is the backstop that reaps the leader if the wait future is
/// dropped.
/// The PreToolUse policy script installed into every claude worker's worktree.
///
/// Deterministic enforcement of the two rules prose has already failed to
/// hold (each line cites the incident that earned it):
/// - heavy cargo invocations: a cold goal worktree has no target/ tree, so
///   `cargo build/check/test/clippy` runs for tens of minutes, can outlive the
///   session (the 3.85M-token wait, 2026-08-10) and can fill the disk (three
///   ENOSPC incidents that same weekend). The central gate compiles; workers
///   verify by reading.
/// - `git push`: the #522 rule — workers never push. The pushurl sentinel
///   already blocks the push itself; blocking the attempt here means the
///   worker LEARNS instead of burning a turn on a git error.
/// - host installs (K2, B0 forensics: `pip install --user mpmath` wrote into
///   the user's `~/Library/Python` and persists across runs): the common
///   literal forms, matching `security::write_jail`'s rules for in-process
///   workers; the activated environment's `PIP_REQUIRE_VIRTUALENV` and npm
///   prefix catch the rest.
///
/// Exit 2 blocks the call and the stderr message reaches the model. Grep on
/// the raw hook JSON keeps the script dependency-free (no jq): PreToolUse is
/// matcher-scoped to Bash, so the only `"command"` value present is Bash's.
const WORKER_POLICY_SCRIPT: &str = r#"#!/bin/sh
# Permagent worker policy (generated per-dispatch; see goal_engine.rs).
payload=$(cat)
case "$payload" in
*"cargo build"*|*"cargo check"*|*"cargo test"*|*"cargo clippy"*|*"cargo run"*)
    echo "Blocked by worker policy: heavy cargo invocations are not run in goal worktrees (cold target tree: slow, disk-hungry, and can outlive your session). Verify by reading the code; the central gate compiles after review." >&2
    exit 2
    ;;
*"git push"*)
    echo "Blocked by worker policy: workers never push. Commit locally; your commits stay on this goal's branch on this Mac, and the user decides what is published." >&2
    exit 2
    ;;
*"pip install --user"*|*"pip3 install --user"*|*"--break-system-packages"*|*"npm install -g "*|*"npm i -g "*|*"npm install --global"*|*"brew install "*)
    echo "Blocked by worker policy: this installs outside the worktree's environment and would change the user's machine. Install into the environment named in the ENVIRONMENT section of your task (plain pip install, or npm install --save-dev)." >&2
    exit 2
    ;;
esac
exit 0
"#;

/// Keep machine-specific CLI settings outside the working tree. Git removes a
/// linked worktree's administrative directory when it removes the worktree.
async fn worker_config_dir(worktree: &Path) -> Result<PathBuf, String> {
    let git_dir = git_line(worktree, &["rev-parse", "--absolute-git-dir"])
        .await
        .ok_or_else(|| "Could not locate the worker's Git directory".to_owned())?;
    let dir = Path::new(&git_dir).join("permagent-runtime");
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|e| format!("create {}: {e}", dir.display()))?;
    Ok(dir)
}

async fn write_worker_policy_settings(worktree: &Path) -> Result<String, String> {
    let dir = worker_config_dir(worktree).await?;

    let script_path = dir.join("worker-policy.sh");
    tokio::fs::write(&script_path, WORKER_POLICY_SCRIPT)
        .await
        .map_err(|e| format!("write {}: {e}", script_path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tokio::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755))
            .await
            .map_err(|e| format!("chmod {}: {e}", script_path.display()))?;
    }

    let settings = serde_json::json!({
        "hooks": {
            "PreToolUse": [{
                "matcher": "Bash",
                "hooks": [{ "type": "command", "command": shell_words::quote(&script_path.to_string_lossy()) }]
            }]
        }
    });
    let settings_path = dir.join("worker-settings.json");
    tokio::fs::write(
        &settings_path,
        serde_json::to_string_pretty(&settings).unwrap_or_default(),
    )
    .await
    .map_err(|e| format!("write {}: {e}", settings_path.display()))?;

    Ok(settings_path.to_string_lossy().into_owned())
}

/// The `--mcp-config` document declaring the read-only goal-context bridge, as
/// a pure function of the server path and the project id.
///
/// Pure so the ONE security-relevant property — the served project is pinned in
/// the command line, never left for the worker to choose — is testable without
/// spawning anything.
pub(crate) fn mcp_bridge_config(server_bin: &str, project_id: &str) -> serde_json::Value {
    serde_json::json!({
        "mcpServers": {
            "permagent": {
                "type": "stdio",
                "command": server_bin,
                "args": ["goal-context-mcp", "--project", project_id],
                "env": {}
            }
        }
    })
}

/// Write the bridge config into this worktree's Git directory and return its path.
///
/// The server binary is `current_exe()` — the dispatching daemon re-invoking
/// itself — rather than a name looked up on PATH: a bridge that resolves to
/// whatever `permagentd` a worker's PATH happens to find is a bridge into an
/// unknown build's database.
async fn write_mcp_bridge_config(worktree: &Path, project_id: &str) -> Result<String, String> {
    let server_bin = std::env::current_exe()
        .map_err(|e| format!("cannot resolve the bridge server binary: {e}"))?
        .to_string_lossy()
        .into_owned();
    let dir = worker_config_dir(worktree).await?;
    let path = dir.join("mcp-bridge.json");
    tokio::fs::write(
        &path,
        serde_json::to_string_pretty(&mcp_bridge_config(&server_bin, project_id))
            .unwrap_or_default(),
    )
    .await
    .map_err(|e| format!("write {}: {e}", path.display()))?;
    Ok(path.to_string_lossy().into_owned())
}

fn build_cli_command(
    bin: &str,
    args: &[String],
    working_dir: &Path,
    steerable: bool,
) -> Result<Command, String> {
    // The availability probe and launcher must use the same search contract.
    // Desktop/launchd processes commonly lack Homebrew and npm-global paths;
    // probing with SearchPaths but spawning through the inherited PATH made a
    // worker appear healthy and then fail at dispatch time.
    let search_paths = SearchPaths::builder().with_npm();
    let resolved = search_paths.resolve(bin).map_err(|error| {
        format!(
            "External worker binary `{bin}` was not found in Permagent's configured search paths: {error}"
        )
    })?;
    let augmented_path = search_paths.path().map_err(|error| {
        format!("Could not construct the external worker PATH for `{bin}`: {error}")
    })?;

    let mut cmd = Command::new(resolved);
    cmd.args(args)
        .current_dir(working_dir)
        .env("PATH", augmented_path)
        // Steerable (claude) workers keep stdin open for mid-run user
        // messages; everything else gets the old closed stdin so a
        // stdin-reading CLI (codex without a prompt arg) can never hang.
        .stdin(if steerable {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);
    configure_subprocess(&mut cmd);
    Ok(cmd)
}

/// Await a spawned external-CLI `child`, bounded by `timeout`. Exit 0 →
/// `Success` (with deterministic git evidence collected from `working_dir`
/// against `baseline`); nonzero → `Failed(stderr tail)`; timeout → `TimedOut`
/// (the whole process group is SIGKILLed via `pid`, with `kill_on_drop` reaping
/// the leader as the dropped wait future falls out of scope).
#[allow(clippy::too_many_arguments)]
async fn await_external_child(
    child: tokio::process::Child,
    pid: Option<u32>,
    bin: String,
    working_dir: PathBuf,
    baseline: String,
    timeout: Duration,
    output_tx: Option<mpsc::UnboundedSender<WorkerOutputEvent>>,
    steer: Option<std::sync::Arc<SteerHandle>>,
) -> GoalOutcome {
    await_external_child_watched(
        child,
        pid,
        bin,
        working_dir,
        baseline,
        timeout,
        output_tx,
        steer,
        WorkerWatchdog::default(),
        goal_push_enabled_by_env(),
    )
    .await
}

/// Completion/idle watchdog for an external-CLI worker (2026-11-26).
///
/// Root cause it guards: `claude -p --input-format stream-json` only exits
/// once stdin closes, and it (plus its MCP children) can linger after the
/// `result` event. Completion used to be detected only on process exit, so a
/// lingering worker pinned the goal in InProgress forever.
/// - `result_grace`: after a `result` event, how long the process may take to
///   exit on its own before its group is killed and the run counts as done.
/// - `idle`: no stdout for this long without a result. With commits past the
///   baseline the deliverable exists and the run is finalized; without any,
///   it fails honestly with a reason.
#[derive(Clone, Copy, Debug)]
pub(crate) struct WorkerWatchdog {
    pub result_grace: Duration,
    pub idle: Duration,
}

impl Default for WorkerWatchdog {
    fn default() -> Self {
        Self {
            result_grace: Duration::from_secs(20),
            idle: Duration::from_secs(600),
        }
    }
}

/// Marker error text for an idle-watchdog trip (see [`WorkerWatchdog`]).
const IDLE_WATCHDOG_MARKER: &str = "worker idle watchdog";

/// Commits on HEAD past `baseline` — the "deliverable exists" check.
async fn has_commits_past_baseline(working_dir: &Path, baseline: &str) -> bool {
    let out = tokio::process::Command::new("git")
        .args(["rev-list", "--count", &format!("{baseline}..HEAD")])
        .current_dir(working_dir)
        .stdin(Stdio::null())
        .output()
        .await;
    match out {
        Ok(o) if o.status.success() => {
            String::from_utf8_lossy(&o.stdout)
                .trim()
                .parse::<u64>()
                .unwrap_or(0)
                > 0
        }
        _ => false,
    }
}

#[allow(clippy::too_many_arguments)]
async fn await_external_child_watched(
    child: tokio::process::Child,
    pid: Option<u32>,
    bin: String,
    working_dir: PathBuf,
    baseline: String,
    timeout: Duration,
    output_tx: Option<mpsc::UnboundedSender<WorkerOutputEvent>>,
    steer: Option<std::sync::Arc<SteerHandle>>,
    watchdog: WorkerWatchdog,
    publish: bool,
) -> GoalOutcome {
    let collected = tokio::time::timeout(
        timeout,
        collect_child_output_watched(child, pid, output_tx, steer, watchdog),
    )
    .await;
    // Idle trip with a deliverable on the branch: finalize as done.
    let collected = match collected {
        Ok(Err(e))
            if e.to_string().contains(IDLE_WATCHDOG_MARKER)
                && has_commits_past_baseline(&working_dir, &baseline).await =>
        {
            Ok(Ok(std::process::Output {
                status: exit_status_success(),
                stdout: Vec::new(),
                stderr: Vec::new(),
            }))
        }
        other => other,
    };
    match collected {
        Ok(Ok(output)) => {
            if output.status.success() {
                // #508: deterministic credential guard. Scan the worker's
                // committed changes BEFORE declaring success; a credential-shaped
                // file blocks the goal (terminal, non-retriable) instead of
                // advancing it to Review. Fail-closed: an unverifiable file blocks.
                let review_note = match credential_scan_disposition(
                    scan_and_push(publish, &working_dir, &baseline).await,
                ) {
                    Ok(note) => note,
                    Err(reason) => return GoalOutcome::Blocked { reason },
                };
                let redacted_stdout = redact_secrets(&String::from_utf8_lossy(&output.stdout));
                let worker_summary = worker_closing_summary(&redacted_stdout, 4000);
                let worker_summary = match review_note {
                    Some(note) => format!("{worker_summary}{note}"),
                    None => worker_summary,
                };
                // dagK Q2: same buffered stdout `worker_closing_summary` just
                // scanned backward — scan it forward for the worker's own
                // FIRST plan-shaped turn instead of its last one.
                let worker_plan = worker_first_plan(&redacted_stdout, MIN_PLAN_CHARS, 4000);
                let mut evidence = collect_evidence(&working_dir, &baseline, worker_summary).await;
                evidence.worker_plan = worker_plan.map(String::into_boxed_str);
                GoalOutcome::Success(Some(evidence))
            } else {
                // W4: failure must not destroy the work. Whatever was committed
                // stays on the goal branch, so the retry (or a human) can build
                // on a partial attempt. It is published under the same rule as
                // a success.
                scan_and_push(publish, &working_dir, &baseline).await;
                let code = output
                    .status
                    .code()
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "signal".to_string());
                GoalOutcome::Failed(format!(
                    "`{}` exited with status {}: {}",
                    bin,
                    code,
                    tail(
                        &redact_secrets(&String::from_utf8_lossy(&output.stderr)),
                        2000
                    )
                ))
            }
        }
        Ok(Err(e)) => GoalOutcome::Failed(format!("Failed to run `{}`: {}", bin, e)),
        Err(_) => {
            // Group-kill so tool subprocesses die too (dropping the wait future
            // only reaps the leader via kill_on_drop).
            if let Some(p) = pid {
                kill_process_group(p);
            }
            // Same W4 preservation as the failure arm: a timed-out worker's
            // commits survive on the goal branch.
            scan_and_push(publish, &working_dir, &baseline).await;
            GoalOutcome::TimedOut {
                secs: timeout.as_secs(),
            }
        }
    }
}

/// The streaming equivalent of `Child::wait_with_output`: drain stdout and
/// stderr concurrently while waiting, retaining every byte for the existing
/// completion/evidence path. Only stdout produces progress events.
#[cfg(test)]
async fn collect_child_output(
    child: tokio::process::Child,
    output_tx: Option<mpsc::UnboundedSender<WorkerOutputEvent>>,
    steer: Option<std::sync::Arc<SteerHandle>>,
) -> std::io::Result<std::process::Output> {
    let pid = child.id();
    collect_child_output_watched(child, pid, output_tx, steer, WorkerWatchdog::default()).await
}

#[cfg(unix)]
fn exit_status_success() -> std::process::ExitStatus {
    std::os::unix::process::ExitStatusExt::from_raw(0)
}
#[cfg(not(unix))]
fn exit_status_success() -> std::process::ExitStatus {
    std::process::Command::new("cmd")
        .args(["/C", "exit 0"])
        .status()
        .expect("synthesize success status")
}

/// Whether one complete stdout line is the CLI's `result` event. (The old
/// check compared 16-byte windows against a 15-byte literal, so it never
/// matched and stdin was never closed: the 2026-11-26 never-finishing goals.)
fn is_result_event_line(line: &[u8]) -> bool {
    const NEEDLE: &[u8] = b"\"type\":\"result\"";
    line.windows(NEEDLE.len()).any(|w| w == NEEDLE)
}

/// Drain stdout/stderr while waiting, enforcing the [`WorkerWatchdog`]. The
/// worker's process group is killed on every exit path so MCP servers and
/// other tool children are never orphaned.
async fn collect_child_output_watched(
    mut child: tokio::process::Child,
    pid: Option<u32>,
    output_tx: Option<mpsc::UnboundedSender<WorkerOutputEvent>>,
    steer: Option<std::sync::Arc<SteerHandle>>,
    watchdog: WorkerWatchdog,
) -> std::io::Result<std::process::Output> {
    use std::sync::atomic::{AtomicU64, Ordering};
    let mut stdout = child.stdout.take().ok_or_else(|| {
        std::io::Error::other("external worker stdout was not configured as piped")
    })?;
    let mut stderr = child.stderr.take().ok_or_else(|| {
        std::io::Error::other("external worker stderr was not configured as piped")
    })?;

    let started = std::time::Instant::now();
    let result_at = std::sync::Arc::new(AtomicU64::new(0)); // ms since start + 1; 0 = none
    let last_out = std::sync::Arc::new(AtomicU64::new(0));
    let (result_at_w, last_out_w) = (result_at.clone(), last_out.clone());

    let read_stdout = tokio::spawn(async move {
        let mut accumulated = Vec::new();
        let mut buffer = [0_u8; 8192];
        let mut scanned_to = 0usize;
        loop {
            let read = stdout.read(&mut buffer).await?;
            if read == 0 {
                break;
            }
            accumulated.extend_from_slice(&buffer[..read]);
            last_out_w.store(started.elapsed().as_millis() as u64, Ordering::SeqCst);
            while let Some(nl) = accumulated[scanned_to..].iter().position(|b| *b == b'\n') {
                let line = &accumulated[scanned_to..scanned_to + nl];
                scanned_to += nl + 1;
                if is_result_event_line(line) {
                    result_at_w.store(started.elapsed().as_millis() as u64 + 1, Ordering::SeqCst);
                    if let Some(steer) = &steer {
                        steer.close_unless_steered().await;
                    }
                }
            }
            if let Some(tx) = &output_tx {
                let _ = tx.send(WorkerOutputEvent {
                    observed_at: chrono::Utc::now().to_rfc3339(),
                });
            }
        }
        Ok::<_, std::io::Error>(accumulated)
    });
    let read_stderr = tokio::spawn(async move {
        let mut accumulated = Vec::new();
        stderr.read_to_end(&mut accumulated).await?;
        Ok::<_, std::io::Error>(accumulated)
    });

    // Wait for exit, or trip the watchdog.
    let tick = Duration::from_millis(200)
        .min(watchdog.result_grace)
        .max(Duration::from_millis(10));
    let mut forced_done = false;
    let mut idle_trip = false;
    let status = loop {
        tokio::select! {
            status = child.wait() => break status?,
            _ = tokio::time::sleep(tick) => {
                let now = started.elapsed().as_millis() as u64;
                let r = result_at.load(Ordering::SeqCst);
                if r > 0 && now.saturating_sub(r - 1) >= watchdog.result_grace.as_millis() as u64 {
                    forced_done = true;
                } else if r == 0
                    && now.saturating_sub(last_out.load(Ordering::SeqCst)) >= watchdog.idle.as_millis() as u64
                {
                    idle_trip = true;
                }
                if forced_done || idle_trip {
                    if let Some(p) = pid { kill_process_group(p); }
                    let _ = child.kill().await;
                    break child.wait().await?;
                }
            }
        }
    };
    // Reap the whole tree on every path (MCP servers / background children).
    if let Some(p) = pid {
        kill_process_group(p);
    }
    // Grandchildren may have held the pipes open; bound the drain.
    let drain = |h: tokio::task::JoinHandle<std::io::Result<Vec<u8>>>| async move {
        let abort = h.abort_handle();
        match tokio::time::timeout(Duration::from_secs(2), h).await {
            Ok(Ok(r)) => r,
            _ => {
                abort.abort();
                Ok(Vec::new())
            }
        }
    };
    let stdout = drain(read_stdout).await?;
    let stderr = drain(read_stderr).await?;
    if idle_trip {
        return Err(std::io::Error::other(format!(
            "{IDLE_WATCHDOG_MARKER}: no output for {}s and no result event; worker killed",
            watchdog.idle.as_secs()
        )));
    }
    Ok(std::process::Output {
        status: if forced_done {
            exit_status_success()
        } else {
            status
        },
        stdout,
        stderr,
    })
}

/// Spawn the external CLI in `working_dir`, bounded by `timeout`, and await it.
/// Convenience wrapper over [`build_cli_command`] + [`await_external_child`]
/// for callers that don't need the kill handle (tests).
#[cfg(test)]
async fn run_external_cli(
    bin: &str,
    args: &[String],
    working_dir: &Path,
    baseline: &str,
    timeout: Duration,
) -> GoalOutcome {
    let mut cmd = match build_cli_command(bin, args, working_dir, false) {
        Ok(command) => command,
        Err(error) => return GoalOutcome::Failed(error),
    };
    match cmd.spawn() {
        Ok(child) => {
            let pid = child.id();
            await_external_child(
                child,
                pid,
                bin.to_string(),
                working_dir.to_path_buf(),
                baseline.to_string(),
                timeout,
                None,
                None,
            )
            .await
        }
        Err(e) => GoalOutcome::Failed(format!("Failed to run `{}`: {}", bin, e)),
    }
}

/// P0-3 — the only branch [`push_clean_work`] may publish for `run_id`. A
/// worker with shell access can move its own worktree's HEAD, so the branch it
/// is left on is verified against the run's goal branch rather than trusted:
/// taking it at face value let a worker name `main` and route its commits
/// around the review gate.
fn resolve_push_branch(run_id: &str, head_branch: &str) -> Result<String, String> {
    let expected = goal_branch_name(run_id);
    let branch = if head_branch.is_empty() {
        expected.clone()
    } else {
        head_branch.to_string()
    };
    if branch != expected || crate::steward::is_protected_branch(&branch) {
        return Err(format!(
            "refusing to push run {run_id}: worktree HEAD is on `{branch}`, not the run's goal branch `{expected}` — the goal branch is the only ref the completion path may publish"
        ));
    }
    Ok(branch)
}

/// Mark a goal's fresh worktree so that nothing of it is published, whatever the
/// switch says, when the user asked for that or its task requires it. Every
/// engine calls this before its worker starts.
pub(crate) async fn mark_goal_no_push(
    manager: &SessionManager,
    goal: Option<&str>,
    worktree: &Path,
) -> Result<(), String> {
    let Some(goal) = goal else {
        return Ok(());
    };
    let pool = manager.pool_clone().await.map_err(|e| e.to_string())?;
    if let Some(card) = crate::cards::get_card(&pool, goal).await? {
        let explicit_no_push = card
            .metadata_json
            .get("no_push")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if explicit_no_push
            || crate::security_autopatch::is_security_goal(&card.metadata_json)
            || crate::goal_attempts::passive_advisory_task(&pool, goal)
                .await
                .map_err(|e| e.to_string())?
                .is_some()
        {
            mark_no_push(worktree).await?;
        }
    }
    Ok(())
}

/// Write the no-push marker before a security worker starts.
pub(crate) async fn mark_no_push(worktree: &Path) -> Result<(), String> {
    let dir = git_text(worktree, &["rev-parse", "--absolute-git-dir"])
        .await
        .trim()
        .to_string();
    if dir.is_empty() {
        return Err("could not find the worktree's git directory to mark it unpublishable".into());
    }
    std::fs::write(
        Path::new(&dir).join(crate::security_autopatch::NO_PUSH_MARKER),
        b"security fix: never push\n",
    )
    .map_err(|e| format!("could not mark the security worktree unpublishable: {e}"))
}

async fn is_marked_no_push(worktree: &Path) -> bool {
    let dir = git_text(worktree, &["rev-parse", "--absolute-git-dir"]).await;
    let dir = dir.trim();
    !dir.is_empty()
        && Path::new(dir)
            .join(crate::security_autopatch::NO_PUSH_MARKER)
            .exists()
}

/// Whether the user turned on publishing goal branches. Off unless
/// `PERMAGENT_GOAL_AUTO_PUSH` says so: a push cannot be taken back, everyone who
/// can read the remote sees it, and it may start CI runs and preview deploys.
/// `PERMAGENT_NO_PUSH` wins over it.
pub(crate) fn goal_push_enabled_by_env() -> bool {
    goal_push_enabled_with(|key| std::env::var(key).ok())
}

fn goal_push_enabled_with(get: impl Fn(&str) -> Option<String>) -> bool {
    let is_on = |key: &str| {
        get(key).is_some_and(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
    };
    is_on("PERMAGENT_GOAL_AUTO_PUSH") && !is_on("PERMAGENT_NO_PUSH")
}

/// The switch turned off by name, for tests: what the machine says about it does
/// not count there.
#[cfg(test)]
pub(crate) fn goal_push_switched_off() -> bool {
    goal_push_enabled_with(|key| (key == "PERMAGENT_GOAL_AUTO_PUSH").then(|| "off".to_string()))
}

/// How every engine ends a run that may have left commits: scan them
/// ([`scan_committed_changes_graded`]) and, when the scan found nothing at all,
/// hand them to [`push_clean_work`]. Work with a finding stays here, also when
/// the finding only needs a review.
///
/// The commit is read once, for both. A process that outlived the worker may
/// commit in between, and nobody scanned that.
pub(crate) async fn scan_and_push(
    publish: bool,
    worktree: &Path,
    baseline: &str,
) -> CredentialScan {
    let Some(commit) = git_line(worktree, &["rev-parse", "HEAD"]).await else {
        return CredentialScan::Blocked(
            "Commit blocked by the credential guard: could not read the worktree's `HEAD`. The \
             guard fails closed."
                .to_string(),
        );
    };
    let scan = scan_commits_graded(worktree, baseline, &commit).await;
    if scan == CredentialScan::Clean {
        push_clean_work(publish, worktree, baseline, &commit).await;
    }
    scan
}

/// #522 — the one place a goal's work is pushed: the worker's commits up to
/// `commit`, which passed the credential scan ([`scan_and_push`]), to the run's
/// `goal/<run_id>` branch on `origin`. `publish` is the user's switch
/// ([`goal_push_enabled_by_env`]), off by default: the work then stays on that
/// branch in the project's own repository, which is all that review, landing and
/// a retry need.
///
/// NEVER to main: landing there is the approve step's job. Skipped when the
/// worker made no commits, and when the commits below the worker's are not on
/// `origin` yet: a push would publish those too, and nobody scanned them. A
/// push failure — unreachable remote, no remote at all — is logged loudly and
/// left for review-in-worktree; it never fails the goal and never bypasses the
/// scan. A worktree left on any branch other than the run's own (see
/// [`resolve_push_branch`]) is refused outright — no fallback name, no push.
///
/// Nothing goes along with those commits, whatever the user's git config says: no
/// tags and no submodule's commits. The project's hooks do not run
/// ([`NO_PROJECT_HOOKS`]). Git LFS uploads its files in one of them, so a branch
/// with LFS files goes without those, or the remote refuses it.
async fn push_clean_work(publish: bool, worktree: &Path, baseline: &str, commit: &str) {
    if !publish {
        tracing::info!(
            worktree = %worktree.display(),
            "publishing goal branches is off (PERMAGENT_GOAL_AUTO_PUSH); the work stays on its local branch"
        );
        return;
    }
    if is_marked_no_push(worktree).await {
        tracing::info!(
            worktree = %worktree.display(),
            "security fix worktree: completion path does not publish it"
        );
        return;
    }
    let range = format!("{baseline}..{commit}");
    let committed = git_text(worktree, &["rev-list", "--count", &range])
        .await
        .trim()
        .parse::<u64>()
        .unwrap_or(0);
    if committed == 0 {
        return; // nothing to publish (analysis/docs goal with no commits)
    }

    // Only the run's goal branch may be published, including for detached HEAD.
    let run_id = worktree
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("unnamed-run");
    let head = git_text(worktree, &["symbolic-ref", "--short", "HEAD"])
        .await
        .trim()
        .to_string();
    let branch = match resolve_push_branch(run_id, &head) {
        Ok(branch) => branch,
        Err(refusal) => {
            tracing::error!(
                worktree = %worktree.display(),
                commits = committed,
                "{refusal}"
            );
            return;
        }
    };

    // A push takes every commit below the worker's along, so those must be on
    // origin already. When git cannot say, assume they are not.
    let unpublished = git_text(
        worktree,
        &["rev-list", "--count", baseline, "--not", "--remotes=origin"],
    )
    .await
    .trim()
    .parse::<u64>()
    .ok();
    if unpublished != Some(0) {
        tracing::warn!(
            worktree = %worktree.display(),
            commits = committed,
            unpublished_below = ?unpublished,
            "not pushing the goal branch: it is built on commits that are not on origin, and a push would publish them too"
        );
        return;
    }
    let refspec = format!("{commit}:refs/heads/{branch}");

    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(worktree)
        .args(NO_PROJECT_HOOKS)
        .args(["push", "--no-follow-tags", "--recurse-submodules=no"])
        .args(["origin", &refspec])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    configure_subprocess(&mut cmd);
    match cmd.output().await {
        Ok(out) if out.status.success() => {
            tracing::info!(
                worktree = %worktree.display(),
                commits = committed,
                branch = %branch,
                "credential scan clean — pushed worker commits to the goal branch (#522)"
            );
        }
        Ok(out) => {
            tracing::warn!(
                worktree = %worktree.display(),
                commits = committed,
                error = %tail(&redact_secrets(&String::from_utf8_lossy(&out.stderr)), 500),
                "post-scan push failed — work stays reviewable in the worktree, unpushed (#522)"
            );
        }
        Err(e) => {
            tracing::warn!(
                worktree = %worktree.display(),
                error = %e,
                "post-scan push could not run — work stays reviewable in the worktree, unpushed (#522)"
            );
        }
    }
}

/// [`scan_committed_changes_graded`] as one answer, for tests: why the changes are
/// not clean, or `None` when they are.
#[cfg(test)]
async fn scan_committed_changes(worktree: &Path, baseline: &str) -> Option<String> {
    match scan_committed_changes_graded(worktree, baseline).await {
        CredentialScan::Clean => None,
        CredentialScan::Blocked(reason) => Some(reason),
        CredentialScan::Review(hits) => Some(format!(
            "Commit blocked by the credential guard (content_secret_assignment): {}",
            hits.join("; ")
        )),
    }
}

/// Outcome of the credential guard, graded by confidence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CredentialScan {
    /// Nothing credential-shaped.
    Clean,
    /// Only low-confidence generic-assignment hits on lines the change ADDED.
    /// Each entry names the file, the added line and the rule. Not terminal: the
    /// goal goes to review with these listed for the reviewer.
    Review(Vec<String>),
    /// A high-confidence hit (filename, PEM block, key id, token prefix, ...) or
    /// a fail-closed error. Terminal.
    Blocked(String),
}

/// The added lines of one file's diff (`git show --unified=0`) as
/// `(line number in the new file, text)`.
fn added_lines(diff: &str) -> Vec<(usize, &str)> {
    let mut out = Vec::new();
    // How many parents the hunk compares with; 0 outside of one.
    let mut parents = 0usize;
    let mut next = 0usize;
    for line in diff.lines() {
        if line.starts_with("diff ") {
            parents = 0;
        } else if line.starts_with("@@") {
            parents = line.bytes().take_while(|byte| *byte == b'@').count() - 1;
            next = line
                .split_whitespace()
                .find_map(|part| part.strip_prefix('+'))
                .and_then(|new| new.split(',').next())
                .and_then(|n| n.parse().ok())
                .unwrap_or(0);
        } else if let Some((marks, text)) = line.split_at_checked(parents) {
            // Each parent has a mark: `+` where it lacks the line, a space where
            // it has it. Any other mark is no line of the new file.
            if parents > 0 && marks.bytes().all(|mark| matches!(mark, b'+' | b' ')) {
                if !marks.contains(' ') {
                    out.push((next, text));
                }
                next += 1;
            }
        }
    }
    out
}

/// #508 — deterministic credential guard over the worker's *committed* changes
/// (`baseline..HEAD`), run after a clean exit and before the goal is allowed to
/// advance. Every path in every commit of that range is checked from its
/// committed blob, never the working tree, and any enumeration or blob-read
/// failure blocks the goal.
///
/// Whole blobs get only the high-confidence rules; the generic `<name> = <value>`
/// rule runs on the lines the range ADDED only, and its hits are reviewable, not
/// terminal.
///
/// Deletions are excluded so a legitimately removed file cannot trip the
/// fail-closed path, as are submodule gitlinks, which carry no blob. Every blob
/// is scanned in full; binary data is inspected as lossy UTF-8 because an
/// incomplete inspection must never be reported clean.
pub(crate) async fn scan_committed_changes_graded(
    worktree: &Path,
    baseline: &str,
) -> CredentialScan {
    scan_commits_graded(worktree, baseline, "HEAD").await
}

/// [`scan_committed_changes_graded`] of the commits up to `head`.
async fn scan_commits_graded(worktree: &Path, baseline: &str, head: &str) -> CredentialScan {
    let range = format!("{baseline}..{head}");
    let mut review = Vec::new();
    if let Some(reason) = scan_committed_range(worktree, &range, &mut review).await {
        return CredentialScan::Blocked(reason);
    }
    if review.is_empty() {
        CredentialScan::Clean
    } else {
        CredentialScan::Review(review)
    }
}

async fn scan_committed_range(
    worktree: &Path,
    range: &str,
    review: &mut Vec<String>,
) -> Option<String> {
    let Some(changes) = git_try(
        worktree,
        &[
            "-c",
            "core.quotepath=false",
            "log",
            // Of a merge too: the files it has unlike both of its parents.
            "-c",
            "--format=%x00%H",
            "--name-only",
            "--diff-filter=ACMRT",
            range,
        ],
    )
    .await
    else {
        return Some(format!(
            "Commit blocked by the credential guard: could not enumerate committed changes in \
             `{range}`. The guard fails closed."
        ));
    };

    // `%x00` marks the sha line. Git puts no blank line between one commit's
    // last path and the next commit's sha, and a path can itself be 40 hex
    // characters — matching on shape would read such a file as a commit and
    // never scan it. A path can never contain NUL.
    let mut sha = None;
    let mut scanned = HashSet::new();
    for line in changes.lines().filter(|line| !line.is_empty()) {
        if let Some(commit) = line.strip_prefix('\0') {
            sha = Some(commit);
            continue;
        }
        let Some(sha) = sha else {
            return Some(format!(
                "Commit blocked by the credential guard: could not parse committed path `{line}` \
                 in `{range}`. The guard fails closed."
            ));
        };
        if line.starts_with('"') {
            return Some(format!(
                "Commit blocked by the credential guard: git returned quoted path `{line}`, which \
                 cannot be resolved reliably. The guard fails closed."
            ));
        }
        let path = line;
        if !scanned.insert((sha, path)) {
            continue;
        }
        if let Some(finding) = crate::steward::secret_scan::scan_path(path) {
            return Some(block_message(path, &finding));
        }
        let object = format!("{sha}:{path}");
        let Some(blob) = git_try(worktree, &["show", &object]).await else {
            // A submodule entry has no blob for `git show` to resolve and no
            // content to leak. Confirm it really is a gitlink — an unreadable
            // ordinary file must still block.
            if git_try(worktree, &["ls-tree", sha, "--", path])
                .await
                .is_some_and(|entry| entry.split_whitespace().nth(1) == Some("commit"))
            {
                continue;
            }
            return Some(format!(
                "Commit blocked by the credential guard: could not read committed blob `{path}` \
                 at `{}` to verify it contains no secrets. The guard fails closed.",
                sha.get(..8).unwrap_or(sha)
            ));
        };
        if let Some(finding) = crate::steward::secret_scan::scan_content_high_confidence(&blob) {
            return Some(block_message(path, &finding));
        }
        // The generic assignment rule looks only at what this commit ADDED, so a
        // pre-existing line in a touched file can never trip it.
        let Some(diff) = git_try(
            worktree,
            &[
                "show",
                "--format=",
                "--unified=0",
                // A merge as one diff against all its parents.
                "-c",
                sha,
                "--",
                path,
            ],
        )
        .await
        else {
            return Some(format!(
                "Commit blocked by the credential guard: could not read the diff of `{path}` at \
                 `{}`. The guard fails closed.",
                sha.get(..8).unwrap_or(sha)
            ));
        };
        for (line_no, text) in added_lines(&diff) {
            if let Some(finding) = crate::steward::secret_scan::scan_assignment_line(text) {
                review.push(format!(
                    "`{path}` line {line_no} (ADDED in commit {}) matched rule {}: {}",
                    sha.get(..8).unwrap_or(sha),
                    finding.rule,
                    finding.detail
                ));
            }
        }
    }
    None
}

/// Split a graded scan for a completion arm: `Err(reason)` is terminal, `Ok(None)`
/// is clean, `Ok(Some(note))` goes to review with the note on the summary.
pub(crate) fn credential_scan_disposition(scan: CredentialScan) -> Result<Option<String>, String> {
    match scan {
        CredentialScan::Clean => Ok(None),
        CredentialScan::Review(hits) => Ok(Some(credential_review_note(&hits))),
        CredentialScan::Blocked(reason) => Err(reason),
    }
}

/// The note appended to a worker summary when the guard found only reviewable
/// assignment hits, so the reviewer sees exactly what to check.
fn credential_review_note(hits: &[String]) -> String {
    format!(
        "\n\n[credential guard: review needed — {} added line(s) look like a credential \
         assignment; not blocked, the work was NOT pushed. Confirm none is a real secret: {}]",
        hits.len(),
        hits.join("; ")
    )
}

/// Render the human-readable block message for a credential finding.
fn block_message(path: &str, finding: &crate::steward::secret_scan::SecretFinding) -> String {
    format!(
        "Commit blocked by the credential guard ({}): `{}` {}. Credentials must never be \
         committed — move the secret to a secrets manager / environment variable and add the file \
         to `.gitignore`, then re-run the goal.",
        finding.rule, path, finding.detail
    )
}

/// `summary` with the note that names a commit HEAD lacks
/// ([`work_missing_from_head`]). In front, because readers cut a long summary at its
/// end, and only once, because a teardown checkpoint collects the evidence again.
fn with_missing_work_note(summary: String, missing: &str) -> String {
    let note = format!(
        "[commit check: review needed — commit {missing} of this goal was neither scanned nor \
         tested: the worktree was left off the goal's branch, at a commit that does not contain \
         it]"
    );
    if summary.contains(&note) {
        summary
    } else {
        format!("{note}\n\n{summary}")
    }
}

/// Collect deterministic verification evidence from the worker's worktree
/// against `baseline`, after a clean exit. Every git call is failure-tolerant:
/// a non-repo dir or a git error degrades the affected field (empty / `None`),
/// never the outcome — a missing diffstat must not turn a success into a
/// failure. Push detection asks whether any remote ref already contains HEAD
/// (a push from any worktree updates the `refs/remotes/` that all worktrees of
/// the repository share).
pub(crate) async fn collect_evidence(
    worktree: &Path,
    baseline: &str,
    worker_summary: String,
) -> GoalEvidence {
    let range = format!("{}..HEAD", baseline);

    // HEAD, not the last commit the hooks recorded: the scan, the checks, the push
    // and the landing all act on HEAD, and the hooks see neither a reset nor a merge
    // after that commit. R47 (A44): the FULL sha, so head_commit comparisons bind
    // byte-for-byte.
    let head_commit = git_line(worktree, &["rev-parse", "HEAD"]).await;
    // Fix (#523): the worker's true base, recorded by the in-worktree git hook at
    // its first commit (re-captured on rebase). It lives in the worktree's private
    // git dir, so we read it while the worktree still exists (before the #511
    // reaper) and persist the durable SHA on the card. Self-resolved from the
    // git dir so every caller (dispatch + restart recovery) gets it for free.
    // Withheld when HEAD lacks work of the run: the verifier grades a head without
    // a base Uncertain, while any grade of HEAD alone would hide that work. A later
    // first-commit checkpoint may supply its observed parent at teardown; this
    // collection never infers it.
    let (work_base_commit, worker_summary) = match work_missing_from_head(worktree).await {
        None => (read_work_base(worktree).await, worker_summary),
        Some(missing) => {
            tracing::warn!(
                target: "permagentd::brain",
                worktree = %worktree.display(),
                head = head_commit.as_deref().unwrap_or("(unknown)"),
                missing = %missing,
                "the worktree was left off its goal branch and HEAD lacks a commit of the \
                 run — verification will be Uncertain for this goal"
            );
            (None, with_missing_work_note(worker_summary, &missing))
        }
    };
    let commits = git_text(worktree, &["log", "--format=%h %s", &range])
        .await
        .lines()
        .map(|l| l.to_string())
        .filter(|l| !l.trim().is_empty())
        .collect::<Vec<_>>();
    // Fix A (#505): the diff/diffstat are the LOAD-BEARING evidence fields. Use
    // the checked `git_try` so a git FAILURE (e.g. unreachable baseline) is loud
    // and recorded as `diff_errored`, never silently degraded to an empty diff
    // that reads as "0 files changed → no work".
    let diffstat_raw = git_try(worktree, &["diff", "--stat", &range]).await;
    let shortstat_raw = git_try(worktree, &["diff", "--shortstat", &range]).await;
    let diff_errored = diffstat_raw.is_none() || shortstat_raw.is_none();
    let diffstat = tail(&diffstat_raw.unwrap_or_default(), 4000);
    let (files_changed, insertions, deletions) =
        parse_shortstat(&shortstat_raw.unwrap_or_default());
    // Without a commit of its own, HEAD is the baseline: that a remote has it
    // says nothing about this goal's work.
    let push_target = if commits.is_empty() {
        None
    } else {
        git_text(worktree, &["branch", "-r", "--contains", "HEAD"])
            .await
            .lines()
            .map(|l| l.trim().to_string())
            .find(|l| !l.is_empty())
    };

    GoalEvidence {
        worktree_path: worktree.to_string_lossy().to_string(),
        baseline_commit: baseline.to_string(),
        head_commit,
        work_base_commit,
        commits,
        diffstat,
        files_changed,
        insertions,
        deletions,
        push_target,
        worker_summary,
        // Set by the caller after this returns (each engine's own capture
        // source is only available at its own call site) — see the field's
        // doc comment on why this is never populated here.
        worker_plan: None,
        diff_errored,
    }
}

/// Run `git <args>` in `dir`. `Some(trimmed stdout)` on success; `None` on ANY
/// failure (could-not-run or non-zero exit), logged LOUDLY (Fix A, #505) so a
/// silent baseline-unreachable failure cannot masquerade as "no work".
async fn git_try(dir: &Path, args: &[&str]) -> Option<String> {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(dir)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    configure_subprocess(&mut cmd);
    match cmd.output().await {
        Ok(o) if o.status.success() => Some(String::from_utf8_lossy(&o.stdout).trim().to_string()),
        Ok(o) => {
            tracing::warn!(
                target: "permagentd::brain",
                dir = %dir.display(),
                args = ?args,
                "evidence git command exited {:?}: {}",
                o.status.code(),
                String::from_utf8_lossy(&o.stderr).trim()
            );
            None
        }
        Err(e) => {
            tracing::warn!(
                target: "permagentd::brain",
                dir = %dir.display(),
                args = ?args,
                "evidence git command could not run: {}",
                e
            );
            None
        }
    }
}

/// Run `git <args>` in `dir`, returning trimmed stdout (empty on any failure).
/// Non-load-bearing convenience over [`git_try`] for fields where an empty
/// value is an acceptable degradation (head sha, commit list, push target).
async fn git_text(dir: &Path, args: &[&str]) -> String {
    git_try(dir, args).await.unwrap_or_default()
}

/// Like [`git_text`] but yields `None` for empty/failed output (single values).
async fn git_line(dir: &Path, args: &[&str]) -> Option<String> {
    let s = git_text(dir, args).await;
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

/// Parse `git diff --shortstat` ("N files changed, X insertions(+), Y deletions(-)")
/// into `(files, insertions, deletions)`. Any absent term is 0.
fn parse_shortstat(s: &str) -> (u32, u32, u32) {
    let num_before = |kw: &str| -> u32 {
        s.split(',')
            .find(|seg| seg.contains(kw))
            .and_then(|seg| {
                seg.split_whitespace()
                    .next()
                    .and_then(|n| n.parse::<u32>().ok())
            })
            .unwrap_or(0)
    };
    (
        num_before("file"),
        num_before("insertion"),
        num_before("deletion"),
    )
}

/// Roughly the last `max` bytes of `s`, aligned to char boundaries and prefixed
/// with `…` when cut. Slice-free (clippy::string_slice).
/// The worker's own closing statement, extracted from its stdout.
///
/// `claude --output-format stream-json` emits NDJSON, so a raw tail of stdout
/// is a slice of machine transcript — half a JSON object, tool-call plumbing,
/// cache-token accounting. That string is what reached the Decision Inbox as
/// "the worker's summary", so a human asked to approve finished work was shown
/// protocol noise instead of a sentence. It also fed the LLM verdict, which
/// then judged real work as having "no evidence provided".
///
/// The stream's final `{"type":"result","result":"…"}` line carries the actual
/// closing statement. Engines that print plain prose (`codex exec`) have no
/// such line and fall through to the tail unchanged, so this is safe for any
/// external CLI.
fn worker_closing_summary(stdout: &str, max: usize) -> String {
    for line in stdout.lines().rev() {
        let line = line.trim();
        if !line.starts_with('{') {
            continue;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if value.get("type").and_then(serde_json::Value::as_str) != Some("result") {
            continue;
        }
        if let Some(text) = value.get("result").and_then(serde_json::Value::as_str) {
            let text = text.trim();
            if !text.is_empty() {
                return tail(text, max);
            }
        }
    }
    tail(stdout, max)
}

fn tail(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut kept_bytes = 0;
    let mut kept: Vec<char> = Vec::new();
    for ch in s.chars().rev() {
        kept_bytes += ch.len_utf8();
        if kept_bytes > max {
            break;
        }
        kept.push(ch);
    }
    let tail: String = kept.into_iter().rev().collect();
    format!("…{}", tail)
}

/// dagK Q2 (Worker's plan): the worker's own stated approach, extracted from
/// the SAME buffered NDJSON `stdout` [`worker_closing_summary`] scans — but
/// forward instead of backward, and stopping at the first turn that qualifies
/// instead of the last line overall.
///
/// Walks assistant turns in order (`{"type":"assistant",…}` lines). Within
/// each turn's `message.content` array, collects `text` blocks in order and
/// stops at the first `tool_use` — so a turn that opens with a sentence and
/// immediately calls a tool still contributes that leading sentence, but
/// nothing the tool call itself or a later turn's narration would add. A turn
/// that comes back empty (pure `tool_use`, or too short to read as a plan
/// rather than a bare acknowledgement like "Got it, starting now.") is
/// skipped until the first tool call. Later prose may be a result, so it
/// must never be relabelled as an initial plan.
///
/// Returns `None` when nothing ever qualifies. This is not a fallback-to-tail
/// function like `worker_closing_summary`: a closing summary always exists in
/// SOME form (worst case, the raw tail), but a plan that was never stated is
/// honestly absent — the UI is expected to render nothing in that case rather
/// than a guess (see `GoalEvidence::worker_plan`'s doc comment).
///
/// `stdout` must already be [`redact_secrets`]-cleaned, matching
/// `worker_closing_summary`'s contract — this function does not redact again.
fn worker_first_plan(stdout: &str, min_chars: usize, max: usize) -> Option<String> {
    for line in stdout.lines() {
        let line = line.trim();
        if !line.starts_with('{') {
            continue;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if value.get("type").and_then(serde_json::Value::as_str) != Some("assistant") {
            continue;
        }
        let Some(content) = value
            .pointer("/message/content")
            .and_then(serde_json::Value::as_array)
        else {
            continue;
        };
        let mut buf = String::new();
        for item in content {
            match item.get("type").and_then(serde_json::Value::as_str) {
                Some("text") => {
                    if let Some(t) = item.get("text").and_then(serde_json::Value::as_str) {
                        buf.push_str(t);
                    }
                }
                Some("tool_use") => break,
                _ => {}
            }
        }
        let trimmed = buf.trim();
        if trimmed.chars().count() >= min_chars {
            return Some(tail(trimmed, max));
        }
        if content
            .iter()
            .any(|item| item.get("type").and_then(serde_json::Value::as_str) == Some("tool_use"))
        {
            return None;
        }
    }
    None
}

/// dagK Q2: the internal (in-process subagent) engine's counterpart to
/// [`worker_first_plan`] — same heuristic ("prose before the first tool call,
/// long enough not to be a bare acknowledgement"), applied to a live
/// [`Message`] from the agent's own reply stream rather than to buffered
/// NDJSON. `InternalSubagentEngine::spawn`'s `on_message` hook calls this on
/// every assistant turn until one qualifies, exactly mirroring
/// `worker_first_plan`'s per-line loop.
///
/// Unlike the external path, the source text here was never pre-redacted (it
/// never passed through a subprocess's stdout), so this applies
/// [`redact_secrets`] itself before tail-capping.
fn worker_plan_from_message(msg: &Message, min_chars: usize) -> Option<String> {
    if msg.role != rmcp::model::Role::Assistant {
        return None;
    }
    let mut buf = String::new();
    for content in &msg.content {
        match content {
            MessageContent::Text(t) => buf.push_str(&t.text),
            MessageContent::ToolRequest(_) => break,
            _ => {}
        }
    }
    let trimmed = buf.trim();
    if trimmed.chars().count() >= min_chars {
        Some(tail(&redact_secrets(trimmed), 4000))
    } else {
        None
    }
}

/// Heuristic secret redaction for worker output that gets PERSISTED on the goal
/// card (#455). Worker stdout/stderr is stored verbatim in
/// `dispatch_evidence.worker_summary` and in failure reasons; a publish/seed step
/// that sources `.env.local` (e.g. a DB reseed) can echo a connection string or
/// token into that stream and leak prod credentials into the card. This masks the
/// obvious secret SHAPES — it is best-effort, NOT a proof of absence: an
/// unrecognized bare secret can still slip through, so capture-less is preferable
/// where feasible (the larger publish-step capture is handled that way in #457).
/// Applied uniformly at all three capture points (worker_summary + the two stderr
/// tails). Always redact BEFORE [`tail`] so truncation can't leave a secret
/// fragment that no longer matches a pattern.
pub(crate) fn redact_secrets(s: &str) -> String {
    static RULES: Lazy<Vec<(Regex, &'static str)>> = Lazy::new(|| {
        vec![
            // KEY=VALUE assignments whose key names a secret (case-insensitive).
            // Keeps the key, masks the value. `*_URL=` is deliberately included —
            // over-redacting a plain URL beats leaking a credentialed one.
            (
                Regex::new(
                    r"(?i)\b([A-Za-z_][A-Za-z0-9_]*(?:_URL|_KEY|_TOKEN|_SECRET|PASSWORD))\s*=\s*\S+",
                )
                .unwrap(),
                "${1}=[REDACTED]",
            ),
            // Credentialed connection strings (scheme://...): whole URL masked.
            // `mongodb+srv` before `mongodb` so the longer scheme wins.
            (
                Regex::new(r"(?i)\b(?:postgresql|postgres|mysql|mongodb\+srv|mongodb|redis)://\S+")
                    .unwrap(),
                "[REDACTED-CONNECTION-STRING]",
            ),
            // Provider API tokens, JWTs, AWS access-key ids.
            (
                Regex::new(r"\bsk-[A-Za-z0-9_-]{16,}").unwrap(),
                "[REDACTED-TOKEN]",
            ),
            (
                Regex::new(r"\beyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+").unwrap(),
                "[REDACTED-JWT]",
            ),
            (
                Regex::new(r"\bAKIA[0-9A-Z]{16}\b").unwrap(),
                "[REDACTED-AWS-KEY]",
            ),
        ]
    });
    let mut out = s.to_string();
    for (re, repl) in RULES.iter() {
        out = re.replace_all(&out, *repl).into_owned();
    }
    out
}

// ── R1: stalled-after-gate-grant watchdog (G8 review, harness loop Lane E3
// 2026-09-10) ─────────────────────────────────────────────────────────────
//
// E1's "retry in place" (Round E) answers a headless spend gate by minting a
// `pending` `cost_reservations` row directly under the SAME `invocation_id`
// the failed call used (`SessionManager::grant_reservation_after_gate_
// approval`), instead of requeuing the goal to a fresh session — G8's own
// risk note flagged that this depends on SOMETHING resuming the gated
// session's turn loop, which "still `break`s the turn after a `NeedsGate`
// failure regardless of what the auto-answer returns" and was "never
// exercised end-to-end". Without a backstop, a goal can sit `in_progress`,
// holding a reservation nobody ever spends, until the outer wall-clock cap —
// worse than the pre-E1 wasteful-but-forward-moving requeue storm for this
// one shape.
//
// A reservation a real retry actually consumed would have moved out of
// `pending` (to `settled`/`released`) by the time anyone looks — one still
// `pending` well past its own grant is exactly the "nothing ever spent it"
// signal, entirely DB-derivable with no dependency on the in-memory
// `AgentManager` this module has no handle on.

/// Config for [`run_stalled_gate_grant_watchdog`]. `stall_after_secs` is the
/// minimum age a still-`pending` gate-granted reservation must reach before
/// its goal is considered stalled.
#[derive(Debug, Clone, Copy)]
pub struct StalledGateGrantConfig {
    pub stall_after_secs: i64,
}

impl Default for StalledGateGrantConfig {
    fn default() -> Self {
        // Default 3 minutes, per the spec this watchdog closes.
        Self {
            stall_after_secs: 180,
        }
    }
}

/// Metadata key stamped once a stall has been escalated — the fire-once
/// bound: a later sweep skips a goal already carrying this key.
pub const STALLED_AFTER_GATE_GRANT_KEY: &str = "stalled_after_gate_grant";
/// Metadata key stamped the first time a resume poke was attempted for a
/// goal's current stall.
const STALLED_GATE_GRANT_POKED_AT_KEY: &str = "stalled_gate_grant_poked_at";

/// What the watchdog did for one stalled goal, for callers/tests to observe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StalledGateGrantAction {
    /// First time this goal was seen stalled: the session was re-poked once.
    Poked { card_id: String, session_id: String },
    /// Either the resume poke itself failed, no resume mechanism is
    /// installed at all, or the goal was already poked once before and is
    /// STILL stalled — escalated honestly rather than poking a second time.
    Escalated {
        card_id: String,
        session_id: String,
        reason: String,
    },
}

/// One in_progress goal found holding a `pending` gate-granted reservation
/// old enough to count as stalled.
struct StalledCandidate {
    card_id: String,
    session_id: String,
    reservation_id: String,
    pending_for_secs: i64,
    already_poked: bool,
}

/// Find in_progress goals whose dispatched session holds a `cost_reservations`
/// row still `pending` after `stall_after_secs`. Excludes goals already
/// carrying [`STALLED_AFTER_GATE_GRANT_KEY`] — the bound is "escalate once
/// per stall", not "escalate every sweep".
async fn find_stalled_candidates(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    now: chrono::DateTime<chrono::Utc>,
    stall_after_secs: i64,
) -> Result<Vec<StalledCandidate>, String> {
    use sqlx::Row;

    let rows = sqlx::query(
        "SELECT c.id, c.metadata_json FROM cards c
         JOIN board_columns bc ON c.column_id = bc.id
         WHERE c.card_type = 'goal'
           AND bc.state_binding = 'in_progress'
           AND c.archived_at IS NULL",
    )
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;

    let mut out = Vec::new();
    for row in rows {
        let card_id: String = row.try_get("id").map_err(|e| e.to_string())?;
        let metadata_raw: String = row.try_get("metadata_json").map_err(|e| e.to_string())?;
        let metadata: serde_json::Value =
            serde_json::from_str(&metadata_raw).unwrap_or(serde_json::Value::Null);
        if metadata
            .get(STALLED_AFTER_GATE_GRANT_KEY)
            .and_then(|v| v.as_bool())
            == Some(true)
        {
            continue;
        }
        let Some(session_id) = metadata
            .get("worker_session_id")
            .and_then(|v| v.as_str())
            .map(str::to_string)
        else {
            continue;
        };
        let already_poked = metadata.get(STALLED_GATE_GRANT_POKED_AT_KEY).is_some();

        let reservation = sqlx::query(
            "SELECT reservation_id, created_at FROM cost_reservations
             WHERE session_id = ? AND state = 'pending'
             ORDER BY created_at ASC LIMIT 1",
        )
        .bind(&session_id)
        .fetch_optional(pool)
        .await
        .map_err(|e| e.to_string())?;
        let Some(reservation) = reservation else {
            continue;
        };
        let reservation_id: String = reservation
            .try_get("reservation_id")
            .map_err(|e| e.to_string())?;
        let created_at_raw: String = reservation
            .try_get("created_at")
            .map_err(|e| e.to_string())?;
        let Ok(created_at) = chrono::DateTime::parse_from_rfc3339(&created_at_raw) else {
            continue;
        };
        let pending_for_secs = (now - created_at.with_timezone(&chrono::Utc)).num_seconds();
        if pending_for_secs < stall_after_secs {
            continue;
        }
        out.push(StalledCandidate {
            card_id,
            session_id,
            reservation_id,
            pending_for_secs,
            already_poked,
        });
    }
    Ok(out)
}

/// Stamp the durable, fire-once marker and raise an honest, human-visible
/// `unblock` decision — mirrors `decisions_effects::ensure_needs_merge_
/// decision`'s idempotent shape (an existing open `unblock` decision for
/// this goal is left alone rather than duplicated).
async fn escalate_stalled_gate_grant(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card_id: &str,
    reason: &str,
) -> Result<(), String> {
    let mut patch = serde_json::Map::new();
    patch.insert(
        STALLED_AFTER_GATE_GRANT_KEY.to_string(),
        serde_json::json!(true),
    );
    patch.insert(
        "stalled_gate_grant_reason".to_string(),
        serde_json::json!(reason),
    );
    crate::cards::merge_card_metadata(pool, card_id, serde_json::Value::Object(patch), false)
        .await?;

    if crate::decisions::find_open_decision_for_goal(pool, card_id, "unblock")
        .await?
        .is_some()
    {
        return Ok(());
    }

    let project_id = crate::cards::get_card(pool, card_id)
        .await?
        .map(|c| c.project_id)
        .unwrap_or_default();

    crate::decisions::create_decision(
        pool,
        crate::decisions::NewDecision {
            kind: "unblock".to_string(),
            goal_id: Some(card_id.to_string()),
            project_id: Some(project_id),
            headline: Some(
                "Goal stalled after a headless gate auto-answer — no provider call followed"
                    .to_string(),
            ),
            detail: Some(format!(
                "This goal's headless run hit a spend gate, the gate was auto-answered, and a \
                 reservation was granted directly for the SAME retry — but {reason}. The turn \
                 loop never resumed, so the goal has been sitting in progress doing nothing."
            )),
            payload: serde_json::to_value(crate::decisions::UnblockPayload {
                reason: crate::decisions::UnblockReason::Stuck,
                spent: None,
                cap: None,
                cause: Some(crate::decisions::UnblockCause::Stalled),
                salvage: None,
            })
            .map_err(|error| error.to_string())?,
            ..Default::default()
        },
    )
    .await?;
    Ok(())
}

/// Injected resume hook — same shape as `decisions_effects::PostLandingHook`/
/// `orchestrator::GoalDispatchFuture` elsewhere in this codebase: this
/// module is DB/process-boundary code with no handle on the live in-process
/// agent turn loop that would actually need poking (that lives in
/// `agents::agent`/`reply_parts`). The watchdog is fully usable and testable
/// without one; a caller wires the real resume mechanism in by installing
/// this hook. `Err` means the poke could not be delivered — treated exactly
/// like "failing that" in the module doc comment above: escalate instead of
/// leaving the goal to be poked again.
pub type ResumeStalledSessionFn = dyn Fn(String) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send>>
    + Send
    + Sync;

/// Run one sweep of the stalled-after-gate-grant watchdog. `now` is a
/// parameter — never read internally via `Utc::now()` — so a fake-clock test
/// can drive the exact stall boundary without a real sleep. Bounded: a goal
/// is poked at most once ([`STALLED_GATE_GRANT_POKED_AT_KEY`]) and escalated
/// at most once ([`STALLED_AFTER_GATE_GRANT_KEY`]); a repeated sweep over an
/// already-escalated goal is a no-op.
pub async fn run_stalled_gate_grant_watchdog(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    now: chrono::DateTime<chrono::Utc>,
    config: &StalledGateGrantConfig,
    resume_hook: Option<&ResumeStalledSessionFn>,
) -> Result<Vec<StalledGateGrantAction>, String> {
    let candidates = find_stalled_candidates(pool, now, config.stall_after_secs).await?;
    let mut actions = Vec::new();
    for candidate in candidates {
        if !candidate.already_poked {
            if let Some(hook) = resume_hook {
                match hook(candidate.session_id.clone()).await {
                    Ok(()) => {
                        let mut patch = serde_json::Map::new();
                        patch.insert(
                            STALLED_GATE_GRANT_POKED_AT_KEY.to_string(),
                            serde_json::json!(now.to_rfc3339()),
                        );
                        crate::cards::merge_card_metadata(
                            pool,
                            &candidate.card_id,
                            serde_json::Value::Object(patch),
                            false,
                        )
                        .await?;
                        actions.push(StalledGateGrantAction::Poked {
                            card_id: candidate.card_id,
                            session_id: candidate.session_id,
                        });
                        continue;
                    }
                    Err(poke_error) => {
                        let reason = format!(
                            "reservation '{}' has been pending {}s (>= {}s) and the resume \
                             poke failed: {poke_error}",
                            candidate.reservation_id,
                            candidate.pending_for_secs,
                            config.stall_after_secs
                        );
                        escalate_stalled_gate_grant(pool, &candidate.card_id, &reason).await?;
                        actions.push(StalledGateGrantAction::Escalated {
                            card_id: candidate.card_id,
                            session_id: candidate.session_id,
                            reason,
                        });
                        continue;
                    }
                }
            }
        }

        // Either already poked once on a prior sweep and STILL stalled
        // (never poke twice), or no resume mechanism is installed in this
        // process at all — escalate honestly rather than doing nothing.
        let reason = if candidate.already_poked {
            format!(
                "reservation '{}' has been pending {}s (>= {}s) after an earlier resume poke \
                 — still stalled",
                candidate.reservation_id, candidate.pending_for_secs, config.stall_after_secs
            )
        } else {
            format!(
                "reservation '{}' has been pending {}s (>= {}s) and no resume mechanism is \
                 installed in this process",
                candidate.reservation_id, candidate.pending_for_secs, config.stall_after_secs
            )
        };
        escalate_stalled_gate_grant(pool, &candidate.card_id, &reason).await?;
        actions.push(StalledGateGrantAction::Escalated {
            card_id: candidate.card_id,
            session_id: candidate.session_id,
            reason,
        });
    }
    Ok(actions)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn internal_worker_start_signal_is_reusable_and_cancellation_wins() {
        let start_signal = CancellationToken::new();
        let cancellation = CancellationToken::new();
        let wait_cancellation = cancellation.clone();
        let first_signal = start_signal.clone();
        let waiting = tokio::spawn(async move {
            wait_for_dispatch_start(Some(first_signal), &wait_cancellation).await
        });
        let second_signal = start_signal.clone();
        let second_cancellation = cancellation.clone();
        let partner_waiting = tokio::spawn(async move {
            wait_for_dispatch_start(Some(second_signal), &second_cancellation).await
        });

        tokio::task::yield_now().await;
        assert!(
            !waiting.is_finished() && !partner_waiting.is_finished(),
            "primary and best-of workers must wait before dispatch binding"
        );
        // CancellationToken is a level-triggered latch: this waiter and a
        // best-of partner started after release both proceed.
        start_signal.cancel();
        assert!(waiting.await.unwrap().is_ok());
        assert!(partner_waiting.await.unwrap().is_ok());
        assert!(
            wait_for_dispatch_start(Some(start_signal.clone()), &cancellation)
                .await
                .is_ok()
        );

        let start_signal = CancellationToken::new();
        let cancellation = CancellationToken::new();
        let wait_cancellation = cancellation.clone();
        let waiter_signal = start_signal.clone();
        let waiting = tokio::spawn(async move {
            wait_for_dispatch_start(Some(waiter_signal), &wait_cancellation).await
        });
        cancellation.cancel();
        assert_eq!(
            waiting.await.unwrap().unwrap_err(),
            "dispatch_cancelled_before_worker_start"
        );
        start_signal.cancel();
    }

    /// Lane N: a best-of partner's task is the first attempt's brief and seed
    /// and budget identity, and shares nothing of its run: no progress
    /// channel, so the engine opens its own session and cuts its own worktree.
    #[test]
    fn n1_a_partner_task_is_the_same_brief_without_the_progress_channel() {
        let (tx, _rx) = mpsc::unbounded_channel();
        let task = GoalTask {
            start_permit: None,
            card_title: "Fix the bug".to_string(),
            instructions: "the one brief".to_string(),
            working_dir: PathBuf::from("/repo"),
            baseline_commit: Some("abc123".to_string()),
            timeout: Duration::from_secs(90),
            output_tx: Some(tx),
            parent_session_id: Some("parent".to_string()),
            goal_id: Some("goal-1".to_string()),
            budget_task_id: Some("task-1".to_string()),
            billing_class: None,
            provider: Some("p".to_string()),
            model: Some("m".to_string()),
            cli_identity: None,
            project_id: Some("proj".to_string()),
            code_map: None,
        };
        let copy = task.independent_copy().unwrap();
        assert_eq!(copy.instructions, task.instructions);
        assert_eq!(copy.baseline_commit, task.baseline_commit);
        assert_eq!(copy.working_dir, task.working_dir);
        assert_eq!(copy.goal_id, task.goal_id);
        assert_eq!(copy.budget_task_id, task.budget_task_id);
        assert_eq!(copy.timeout, task.timeout);
        assert_eq!(copy.parent_session_id, task.parent_session_id);
        assert!(copy.output_tx.is_none());
        assert!(task.output_tx.is_some());
    }

    // ── E2b: per-attempt wall budget ────────────────────────────────────

    /// Ample remaining budget (well over 1.2x the last attempt) → proceed.
    #[test]
    fn wall_budget_permits_another_attempt_when_remaining_is_ample() {
        assert!(wall_budget_permits_another_attempt(
            Duration::from_secs(600),
            Duration::from_secs(60),
        ));
    }

    /// Remaining budget short of the 20%-margined last-attempt duration →
    /// refuse. 500s last attempt needs >= 600s remaining; 550s is short.
    #[test]
    fn wall_budget_refuses_another_attempt_when_remaining_is_short() {
        assert!(!wall_budget_permits_another_attempt(
            Duration::from_secs(550),
            Duration::from_secs(500),
        ));
    }

    /// Boundary: remaining EXACTLY 1.2x the last attempt still permits
    /// (`>=`, not `>`).
    #[test]
    fn wall_budget_boundary_at_exactly_the_1_2x_margin_permits() {
        assert!(wall_budget_permits_another_attempt(
            Duration::from_secs(120),
            Duration::from_secs(100),
        ));
    }

    /// One second short of the boundary refuses.
    #[test]
    fn wall_budget_boundary_one_second_short_refuses() {
        assert!(!wall_budget_permits_another_attempt(
            Duration::from_secs(119),
            Duration::from_secs(100),
        ));
    }

    /// A zero-length "last attempt" (no prior attempt ever ran) never
    /// refuses — there is nothing to extrapolate a budget shortfall from.
    #[test]
    fn wall_budget_with_no_prior_attempt_duration_always_permits() {
        assert!(wall_budget_permits_another_attempt(
            Duration::from_secs(1),
            Duration::from_secs(0),
        ));
    }

    /// The refused outcome names both the remaining/needed wall time AND
    /// what was left in the tree (E1's `landed_on_trunk` /
    /// `left_in_working_tree` vocabulary), per the brief's "the outcome
    /// names what was left in the tree" pin.
    #[test]
    fn wall_budget_exhausted_outcome_names_what_was_left_in_the_tree() {
        let outcome = wall_budget_exhausted_outcome(
            Duration::from_secs(10),
            Duration::from_secs(500),
            Some("left_in_working_tree".to_string()),
        );
        assert!(outcome.reason.contains("wall budget exhausted"));
        assert!(outcome.reason.contains("10s"));
        assert!(outcome.reason.contains("500s"));
        assert!(outcome.reason.contains("left_in_working_tree"));
        assert_eq!(
            outcome.partial_state.as_deref(),
            Some("left_in_working_tree")
        );
    }

    /// Same shape, `landed_on_trunk` — the outcome must never claim work
    /// was lost when it actually reached trunk.
    #[test]
    fn wall_budget_exhausted_outcome_names_a_landed_partial_state() {
        let outcome = wall_budget_exhausted_outcome(
            Duration::from_secs(5),
            Duration::from_secs(400),
            Some("landed_on_trunk".to_string()),
        );
        assert!(outcome.reason.contains("landed_on_trunk"));
        assert_eq!(outcome.partial_state.as_deref(), Some("landed_on_trunk"));
    }

    /// No prior attempt this run ever produced anything — the outcome says
    /// so honestly instead of fabricating a partial state.
    #[test]
    fn wall_budget_exhausted_outcome_with_no_prior_attempt_names_no_partial_state() {
        let outcome =
            wall_budget_exhausted_outcome(Duration::from_secs(1), Duration::from_secs(100), None);
        assert!(outcome.partial_state.is_none());
        assert!(outcome
            .reason
            .contains("no prior attempt this run produced committed work"));
    }

    /// The dispatched project is PINNED in the server's argv. Everything about
    /// the bridge's isolation rests on this: the worker holds the config file
    /// in its own worktree and can read it, so if the project were a runtime
    /// choice rather than a launch argument, "scoped to this project" would be
    /// a suggestion.
    #[test]
    fn the_bridge_config_pins_the_project_in_the_server_argv() {
        let cfg = mcp_bridge_config("/opt/permagentd", "proj-123");
        let server = &cfg["mcpServers"]["permagent"];
        assert_eq!(server["type"], "stdio");
        assert_eq!(server["command"], "/opt/permagentd");
        let args: Vec<&str> = server["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a.as_str().unwrap())
            .collect();
        assert_eq!(args, ["goal-context-mcp", "--project", "proj-123"]);
    }

    /// The bridge configuration stays out of the worker's deliverable even when
    /// the CLI stages every file in the working tree.
    #[tokio::test]
    async fn the_bridge_config_is_kept_out_of_the_workers_patch() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(git(tmp.path(), &["init", "-q"]).status.success());
        let path = write_mcp_bridge_config(tmp.path(), "proj-abc")
            .await
            .unwrap();
        assert!(Path::new(&path).is_absolute());
        assert!(git(tmp.path(), &["add", "-A"]).status.success());
        assert!(git(tmp.path(), &["ls-files"]).stdout.is_empty());
        let written: serde_json::Value =
            serde_json::from_str(&tokio::fs::read_to_string(&path).await.unwrap()).unwrap();
        assert_eq!(
            written["mcpServers"]["permagent"]["args"][2],
            serde_json::json!("proj-abc")
        );
    }

    /// The worker policy hook must block exactly the incident classes it was
    /// written for — and nothing else. Exercised through a real sh, the same
    /// way the claude CLI runs it.
    #[tokio::test]
    async fn worker_policy_blocks_cargo_and_push_but_not_normal_work() {
        let tmp = tempfile::Builder::new()
            .prefix("worker's config ")
            .tempdir()
            .unwrap();
        assert!(git(tmp.path(), &["init", "-q"]).status.success());
        let settings_path = write_worker_policy_settings(tmp.path()).await.unwrap();

        // The settings file names the script with a Bash matcher.
        let settings: serde_json::Value =
            serde_json::from_str(&tokio::fs::read_to_string(&settings_path).await.unwrap())
                .unwrap();
        assert_eq!(settings["hooks"]["PreToolUse"][0]["matcher"], "Bash");
        let script = settings["hooks"]["PreToolUse"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap()
            .to_string();

        let run = |payload: &'static str| {
            let script = script.clone();
            async move {
                let mut child = tokio::process::Command::new("sh")
                    .arg("-c")
                    .arg(&script)
                    .stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::piped())
                    .spawn()
                    .unwrap();
                use tokio::io::AsyncWriteExt;
                child
                    .stdin
                    .take()
                    .unwrap()
                    .write_all(payload.as_bytes())
                    .await
                    .unwrap();
                let out = child.wait_with_output().await.unwrap();
                (
                    out.status.code(),
                    String::from_utf8_lossy(&out.stderr).to_string(),
                )
            }
        };

        let (code, msg) =
            run(r#"{"tool_name":"Bash","tool_input":{"command":"cargo check -p permagent"}}"#)
                .await;
        assert_eq!(code, Some(2), "cargo check must be blocked");
        assert!(
            msg.contains("central gate compiles"),
            "the denial teaches: {msg}"
        );

        let (code, msg) =
            run(r#"{"tool_name":"Bash","tool_input":{"command":"git push origin HEAD"}}"#).await;
        assert_eq!(code, Some(2), "git push must be blocked");
        assert!(msg.contains("never push"), "{msg}");

        // Ordinary work sails through — a guard that blocks the job is worse
        // than no guard.
        for ok in [
            r#"{"tool_name":"Bash","tool_input":{"command":"git add -A && git commit -m x"}}"#,
            r#"{"tool_name":"Bash","tool_input":{"command":"grep -rn cargo_toml src/"}}"#,
            r#"{"tool_name":"Bash","tool_input":{"command":"python3 -m unittest discover"}}"#,
        ] {
            let (code, _) = run(ok).await;
            assert_eq!(code, Some(0), "must not block: {ok}");
        }
    }

    /// A real `claude --output-format stream-json` tail: the closing statement
    /// exists, but it is the last line of an NDJSON transcript. Taking a raw
    /// tail handed the Decision Inbox tool-call plumbing and token accounting
    /// as "the worker's summary".
    #[test]
    fn worker_summary_is_the_result_line_not_the_json_transcript() {
        let stdout = concat!(
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash","input":{"command":"git commit -q -m x"}}]},"usage":{"cache_read_input_tokens":40043}}"#,
            "\n",
            r#"{"type":"user","message":{"content":[{"tool_use_id":"t1","type":"tool_result","content":"a719579 docs: add README.md"}]}}"#,
            "\n",
            r#"{"type":"result","subtype":"success","total_cost_usd":0.35,"result":"Committed a719579 — README.md with all eight sections. Not pushed, per worktree policy."}"#,
            "\n",
        );

        let summary = worker_closing_summary(stdout, 4000);

        assert_eq!(
            summary,
            "Committed a719579 — README.md with all eight sections. Not pushed, per worktree policy."
        );
        assert!(
            !summary.contains("cache_read_input_tokens") && !summary.contains("tool_use"),
            "the transcript must not survive into the summary: {summary}"
        );
    }

    /// `codex exec` prints prose, not NDJSON. With no result line to find, the
    /// tail is still the best available summary — the extraction must not
    /// blank it out.
    #[test]
    fn worker_summary_falls_back_to_the_tail_for_plain_prose_engines() {
        let stdout = "Created PROOF.txt containing OK.\nCommitted locally as fd39d17.\n";
        assert_eq!(worker_closing_summary(stdout, 4000), stdout);
    }

    /// A result line with an empty payload is not a summary — keep looking
    /// rather than reporting nothing.
    #[test]
    fn worker_summary_ignores_an_empty_result_payload() {
        let stdout = concat!(
            r#"{"type":"result","result":"   "}"#,
            "\n",
            "trailing prose the worker printed\n",
        );
        assert!(worker_closing_summary(stdout, 4000).contains("trailing prose"));
    }

    // ── dagK Q2: worker's plan (worker_first_plan / worker_plan_from_message) ─

    /// The common case: the worker's first turn states an approach, then
    /// immediately calls a tool in the SAME turn. The leading sentence is the
    /// plan; the tool call must not appear in it.
    #[test]
    fn worker_first_plan_captures_the_leading_prose_before_the_first_tool_call() {
        let stdout = concat!(
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"I'll fix the null-pointer crash by adding a guard clause in the parser, then add a regression test that reproduces it."},{"type":"tool_use","name":"Read","input":{"file_path":"parser.rs"}}]}}"#,
            "\n",
            r#"{"type":"result","result":"Added the guard clause and a regression test."}"#,
            "\n",
        );
        let plan = worker_first_plan(stdout, MIN_PLAN_CHARS, 4000);
        assert_eq!(
            plan.as_deref(),
            Some(
                "I'll fix the null-pointer crash by adding a guard clause in the parser, then add a regression test that reproduces it."
            )
        );
    }

    /// A bare acknowledgement is not a plan — scanning must continue to a
    /// later turn rather than latch onto the first thing the worker said.
    #[test]
    fn worker_first_plan_does_not_mislabel_later_prose_as_a_plan() {
        let stdout = concat!(
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Got it, starting now."}]}}"#,
            "\n",
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Read","input":{"file_path":"parser.rs"}}]}}"#,
            "\n",
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"The crash is a null dereference in parse_header; I'll add a guard clause and a regression test for it."}]}}"#,
            "\n",
        );
        let plan = worker_first_plan(stdout, MIN_PLAN_CHARS, 4000);
        assert_eq!(
            plan, None,
            "prose after work starts is not the initial plan"
        );
    }

    /// A worker that jumps straight into tool calls with no stated approach
    /// anywhere in the transcript has no plan — `None`, never a guess.
    #[test]
    fn worker_first_plan_returns_none_when_the_worker_never_stated_a_plan() {
        let stdout = concat!(
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash","input":{"command":"grep -rn TODO ."}}]}}"#,
            "\n",
            r#"{"type":"user","message":{"content":[{"tool_use_id":"t1","type":"tool_result","content":"no matches"}]}}"#,
            "\n",
            r#"{"type":"result","result":"Done, nothing to fix."}"#,
            "\n",
        );
        assert_eq!(worker_first_plan(stdout, MIN_PLAN_CHARS, 4000), None);
    }

    /// `codex exec`-style plain prose has no NDJSON assistant lines at all —
    /// must degrade to `None`, not panic or misparse the prose as JSON.
    #[test]
    fn worker_first_plan_returns_none_for_plain_prose_engines_with_no_ndjson() {
        let stdout = "Created PROOF.txt containing OK.\nCommitted locally as fd39d17.\n";
        assert_eq!(worker_first_plan(stdout, MIN_PLAN_CHARS, 4000), None);
    }

    /// The internal engine's live-`Message` counterpart: a text block followed
    /// by a tool request in the same turn — the text is the plan.
    #[test]
    fn worker_plan_from_message_captures_leading_text_before_tool_request() {
        let msg = Message::assistant()
            .with_text("I'll reproduce the flaky test locally first, then fix the underlying race.")
            .with_tool_request("t1", Ok(rmcp::model::CallToolRequestParams::new("Bash")));
        assert_eq!(
            worker_plan_from_message(&msg, MIN_PLAN_CHARS).as_deref(),
            Some("I'll reproduce the flaky test locally first, then fix the underlying race.")
        );
    }

    /// Only an assistant turn can be a plan — a user-role message (e.g. a
    /// relayed tool result) must never be read as one.
    #[test]
    fn worker_plan_from_message_ignores_non_assistant_roles() {
        let msg = Message::user().with_text(
            "I'll reproduce the flaky test locally first, then fix the underlying race.",
        );
        assert_eq!(worker_plan_from_message(&msg, MIN_PLAN_CHARS), None);
    }

    /// 2026-09-28 (goal `01a0e95a`): a worker that ran out of turns mid-edit
    /// was reported as a bare runtime failure and checkpointed as
    /// `provider_error`. Only the reply loop's own turn-cap notice, as the
    /// run's last message, makes a failed run a turn-cap stop.
    #[test]
    fn a_failed_run_ending_on_the_turn_cap_notice_reports_the_turn_cap() {
        let cap = Message::assistant().with_text(crate::agents::agent::MAX_TURNS_REACHED_TEXT);
        assert_eq!(turn_stop_failure(&cap), Some(TURN_CAP_FAILURE));
        let stalled = Message::assistant().with_text(crate::agents::agent::MAX_TURNS_STALLED_TEXT);
        assert_eq!(turn_stop_failure(&stalled), Some(STALLED_FAILURE));
        // H4 (2026-11-06): a turn-limit stop holding a finished change is
        // neither a cap nor a stall.
        let finished =
            Message::assistant().with_text(crate::agents::agent::TURN_LIMIT_FINISHED_TEXT);
        assert_eq!(turn_stop_failure(&finished), None);
        assert!(!crate::agents::agent::TURN_LIMIT_FINISHED_TEXT
            .starts_with("I've reached the maximum number of actions"));
        assert_eq!(
            turn_stop_failure(
                &Message::user().with_text(crate::agents::agent::MAX_TURNS_REACHED_TEXT)
            ),
            None
        );
        assert_eq!(
            turn_stop_failure(&Message::assistant().with_text("I need to keep going on this.")),
            None
        );

        assert_eq!(
            internal_run_failure_text(
                "Subagent runtime failed".to_string(),
                Some(TURN_CAP_FAILURE)
            ),
            TURN_CAP_FAILURE
        );
        assert_eq!(
            internal_run_failure_text("Subagent runtime failed".to_string(), Some(STALLED_FAILURE)),
            STALLED_FAILURE
        );
        assert_eq!(
            internal_run_failure_text("subagent failed: rate_limit (429)".to_string(), None),
            "subagent failed: rate_limit (429)",
            "any other failure keeps its own text"
        );
    }

    /// Same bare-acknowledgement filter as the external path.
    #[test]
    fn worker_plan_from_message_rejects_a_short_acknowledgement() {
        let msg = Message::assistant().with_text("On it.");
        assert_eq!(worker_plan_from_message(&msg, MIN_PLAN_CHARS), None);
    }

    /// #455 applies to the internal engine's plan capture too: unlike the
    /// external path (pre-redacted before it ever reaches `worker_first_plan`),
    /// this text comes straight from a live `Message`, so the function itself
    /// must redact.
    #[test]
    fn worker_plan_from_message_redacts_secrets() {
        let msg = Message::assistant().with_text(
            "I'll reuse the existing DATABASE_URL=postgres://admin:hunter2@db.prod.example.com/app connection to reproduce this.",
        );
        let plan = worker_plan_from_message(&msg, MIN_PLAN_CHARS).unwrap();
        assert!(!plan.contains("hunter2"), "secret must not survive: {plan}");
    }

    /// #455: persisted worker output must not leak prod credentials. A stdout/
    /// stderr tail carrying a `postgres://` connection string and a `*_KEY=`
    /// assignment (the shapes a `.env.local`-sourcing seed step emits) comes back
    /// masked, while non-secret context is preserved.
    #[test]
    fn redact_secrets_masks_connection_strings_and_keys() {
        let raw = "Reseeding threads...\n\
                   DATABASE_URL=postgres://admin:hunter2@db.prod.example.com:5432/app\n\
                   Connecting to mongodb+srv://u:p@cluster.mongodb.net/threads\n\
                   export SUPABASE_KEY=sk-LIVEabcdef0123456789XYZ\n\
                   token eyJhbGciOi.eyJzdWIiOi.s3cr3tSig\n\
                   Seeded 412 threads. Done.";
        let out = redact_secrets(raw);

        // Secret material is gone.
        assert!(!out.contains("hunter2"), "db password leaked: {out}");
        assert!(!out.contains("postgres://"), "postgres URL leaked: {out}");
        assert!(
            !out.contains("mongodb+srv://"),
            "mongo connection string leaked: {out}"
        );
        assert!(
            !out.contains("sk-LIVEabcdef0123456789XYZ"),
            "api token leaked: {out}"
        );
        assert!(
            !out.contains("eyJhbGciOi.eyJzdWIiOi.s3cr3tSig"),
            "jwt leaked: {out}"
        );
        // Masks present + non-secret context preserved.
        assert!(
            out.contains("[REDACTED"),
            "expected redaction markers: {out}"
        );
        assert!(
            out.contains("SUPABASE_KEY=[REDACTED]"),
            "key not masked: {out}"
        );
        assert!(
            out.contains("Reseeding threads") && out.contains("Seeded 412 threads. Done."),
            "non-secret context not preserved: {out}"
        );
    }

    #[tokio::test]
    async fn prompt_token_substitution_replaces_only_the_token() {
        // Even a lazy SQLx pool needs a runtime; keep its storage isolated.
        let temp = tempfile::tempdir().unwrap();
        let engine = ExternalCliEngine {
            bin: "claude".to_string(),
            args: vec![
                "-p".to_string(),
                PROMPT_TOKEN.to_string(),
                "--dangerously-skip-permissions".to_string(),
            ],
            persona_override: None,
            session_manager: Arc::new(SessionManager::new(temp.path().to_path_buf())),
        };
        let prompt = engine.build_prompt("Implement the thing");
        let resolved: Vec<String> = engine
            .args
            .iter()
            .map(|a| {
                if a == PROMPT_TOKEN {
                    prompt.clone()
                } else {
                    a.clone()
                }
            })
            .collect();
        // #522: every worker prompt carries the commit-only brief.
        assert_eq!(resolved[0], "-p");
        assert_eq!(
            resolved[1],
            format!("Implement the thing{}", COMMIT_ONLY_BRIEF)
        );
        assert_eq!(resolved[2], "--dangerously-skip-permissions");
    }

    fn bare_task(working_dir: PathBuf) -> GoalTask {
        GoalTask {
            start_permit: None,
            card_title: "Fix flaky test".to_string(),
            instructions: "Goal: fix it".to_string(),
            working_dir,
            baseline_commit: None,
            timeout: Duration::from_secs(5),
            output_tx: None,
            parent_session_id: None,
            goal_id: None,
            budget_task_id: None,
            billing_class: Some(crate::config::agent_identity::WorkerBillingClass::Subscription),
            provider: Some("anthropic".to_string()),
            model: None,
            cli_identity: Some("claude".to_string()),
            project_id: None,
            code_map: None,
        }
    }

    /// The engine itself refuses a turned-off tool before it prepares anything
    /// (no baseline, worktree or process is needed to see it), and starts
    /// refusing as soon as the switch flips, whatever selection chose it.
    #[tokio::test]
    async fn the_external_engine_refuses_a_turned_off_tool_before_preparing_anything() {
        let temp = tempfile::tempdir().unwrap();
        let engine = ExternalCliEngine {
            // A program path that would fail if anything tried to run it.
            bin: "/nonexistent/bin/claude".to_string(),
            args: vec![],
            persona_override: None,
            session_manager: Arc::new(SessionManager::new(temp.path().to_path_buf())),
        };
        let refused =
            crate::config::worker_probe::with_disabled_workers_async(&["claude_code"], async {
                engine
                    .spawn(bare_task(temp.path().to_path_buf()))
                    .await
                    .err()
            })
            .await
            .expect("a turned-off tool is refused");
        assert!(refused.contains("turned off"), "{refused}");
        // Switched back on, the same call gets as far as the missing baseline.
        let on = crate::config::worker_probe::with_disabled_workers_async(&[], async {
            engine
                .spawn(bare_task(temp.path().to_path_buf()))
                .await
                .err()
        })
        .await
        .expect("fails for another reason");
        assert!(!on.contains("turned off"), "{on}");
    }

    #[tokio::test]
    async fn build_prompt_prepends_persona_block() {
        // Even a lazy SQLx pool needs a runtime; keep its storage isolated.
        let temp = tempfile::tempdir().unwrap();
        let engine = ExternalCliEngine {
            bin: "claude".to_string(),
            args: vec![],
            persona_override: Some((
                "You are Claude Code.".to_string(),
                "Claude Code".to_string(),
            )),
            session_manager: Arc::new(SessionManager::new(temp.path().to_path_buf())),
        };
        let prompt = engine.build_prompt("Do the work");
        // #522: the commit-only brief is appended after the persona + goal.
        assert_eq!(
            prompt,
            format!("You are Claude Code.\n\nDo the work{}", COMMIT_ONLY_BRIEF)
        );
    }

    #[test]
    fn dependency_preflight_reports_isolated_setup_before_code_work() {
        let dir = tempfile::tempdir().unwrap();
        assert!(dependency_setup_brief(dir.path()).is_empty());
        std::fs::write(
            dir.path().join("package.json"),
            r#"{"packageManager":"npm@10.0.0"}"#,
        )
        .unwrap();
        std::fs::write(dir.path().join("package-lock.json"), "{}").unwrap();
        let brief = dependency_setup_brief(dir.path());
        if which::which("npm").is_ok() {
            assert!(brief.contains("`npm ci`"));
            assert!(brief.contains("node_modules is absent"));
            std::fs::create_dir(dir.path().join("node_modules")).unwrap();
            assert!(dependency_setup_brief(dir.path()).contains("node_modules is present"));
        } else {
            assert!(brief.contains("environment blocker"));
        }
    }

    #[test]
    fn assembled_passive_prompt_preserves_host_completion_and_ordinary_workers_commit() {
        let instructions =
            "The host checkpoints the changes locally and runs the configured checks.";
        let worktree = Path::new("/work/fixture");
        for lean in [false, true] {
            let render = |passive| {
                internal_worker_prompt(
                    instructions,
                    worktree,
                    "GENERAL INSTALL INSTRUCTIONS",
                    "GENERAL MAP",
                    lean,
                    Some("1"),
                    passive,
                )
            };
            let passive = render(true);
            assert!(passive.ends_with(instructions) && passive.contains("/work/fixture"));
            assert!(!passive.contains("commit") && !passive.contains("push"));
            assert!(!passive.contains("GENERAL") && !passive.contains("Read anywhere"));
            let ordinary = render(false);
            assert!(ordinary.contains(COMMIT_ONLY_BRIEF));
            assert!(ordinary.contains("GENERAL INSTALL INSTRUCTIONS"));
            assert!(ordinary.contains(WORKER_CONCISE_INSTRUCTION));
        }
    }

    /// Lane Y9: the internal worker's prompt must NAME its worktree as the
    /// only writable root, so the boundary the write jail enforces is stated
    /// before it is hit. Pins the path interpolation and the "only" wording —
    /// a brief that says "this worktree" without saying WHICH is exactly what
    /// the workers that edited the trunk by absolute path already had.
    #[test]
    fn default_worker_task_body_is_unchanged() {
        let task = "You are working in a checkout of x.\n<issue>\nbug\n</issue>\n";
        let map = "\n\nCodebase map, built at dispatch from your worktree (commit abc).";
        assert_eq!(
            worker_task_body(task, map, false),
            format!("{}{}{}", task, map, COMMIT_ONLY_BRIEF)
        );
    }

    /// Lean profile, brief: no map block; the task text verbatim (its own
    /// guideline lines included) and the commit/no-push note kept.
    #[test]
    fn lean_worker_task_body_drops_the_map_and_keeps_the_task_verbatim() {
        let task = "You are working in a checkout of the pylint-dev/pylint repository.\n\
                    <issue>\n`--recursive=y` ignores `ignore-paths`\n</issue>\n\n\
                    Guidelines:\n- The project's full test environment may not be installed \
                    here, so its test suite may not run locally.\n";
        let map = "\n\nCodebase map, built at dispatch from your worktree (commit abc). Orient \
                   from it instead of exploring.\nStart here:\n- examples/pyproject.toml";
        let body = worker_task_body(task, map, true);
        assert!(body.starts_with(task), "{body}");
        assert_eq!(
            body,
            format!("{task}{COMMIT_ONLY_BRIEF}{LEAN_RESPOND_BRIEF}")
        );
        assert!(body.contains("Every response MUST contain"));
        assert!(!body.contains("Codebase map"));
        assert!(!body.contains("Orient from it"));
        assert!(body.contains("do NOT push"));
        let scoped = scoped_worker_prompt(&body, Path::new("/w/t"), "\n\nENVIRONMENT: x", None);
        assert!(scoped.contains("EXECUTION DIRECTORY / WRITABLE ROOT: /w/t"));
        assert!(scoped.contains("ENVIRONMENT: x"));
        assert!(scoped.contains(task));
    }

    #[test]
    fn concise_worker_prompt_preserves_initial_and_repair_evidence_for_both_profiles() {
        let worktree = Path::new("/isolated/worker");
        let environment = "\n\nENVIRONMENT: python ready; bootstrap.log retained";
        for task in [
            "Initial task: preserve UTF-8 evidence λ\n<issue>reproduce the failure</issue>\n",
            "Repair task: supported finding F1\nREPRO: failing command\nPrior candidate and test evidence remain mandatory.\n",
        ] {
            for lean in [false, true] {
                let body = worker_task_body(task, "\n\nCodebase map: src/example.rs", lean);
                let original = format!(
                    "{}{}\n\n{}",
                    worktree_scope_brief(worktree),
                    environment,
                    body
                );
                for disabled in [None, Some(""), Some("0"), Some("true"), Some(" 1")] {
                    assert_eq!(
                        scoped_worker_prompt(&body, worktree, environment, disabled),
                        original,
                        "absent/invalid opt-in must preserve the entire original prompt"
                    );
                }
                let treated = scoped_worker_prompt(&body, worktree, environment, Some("1"));
                assert_eq!(treated, format!("{original}\n\n{WORKER_CONCISE_INSTRUCTION}"));
                assert_eq!(treated.matches(WORKER_CONCISE_INSTRUCTION).count(), 1);
            }
        }
    }

    #[test]
    fn concise_worker_prompt_does_not_repeat_parent_instruction_on_child_render() {
        let parent = scoped_worker_prompt(
            "Complete the task and required checks.",
            Path::new("/parent/worker"),
            "\n\nENVIRONMENT: ready",
            Some("1"),
        );
        // A child can append its own map/commit section to a parent's brief.
        // Do not rewrite that existing content or append a second instruction.
        let child_body = worker_task_body(&parent, "\n\nChild map", false);
        let untreated_child =
            scoped_worker_prompt(&child_body, Path::new("/child/worker"), "", None);
        let treated_child =
            scoped_worker_prompt(&child_body, Path::new("/child/worker"), "", Some("1"));
        assert_eq!(treated_child, untreated_child);
        assert_eq!(treated_child.matches(WORKER_CONCISE_INSTRUCTION).count(), 1);
    }

    #[test]
    fn worktree_scope_brief_names_the_worktree_as_the_only_writable_root() {
        let brief = worktree_scope_brief(Path::new("/repos/.permagent-goal-worktrees/run-1"));
        assert!(
            brief.contains("/repos/.permagent-goal-worktrees/run-1"),
            "{brief}"
        );
        assert!(brief.contains("ONLY directory"), "{brief}");
        assert!(
            brief.contains("never write outside it"),
            "the brief must be a prohibition, not a preference: {brief}"
        );
    }

    #[test]
    fn worker_execution_scope_precedes_and_preserves_original_contract_paths() {
        let worktree = tempfile::tempdir().unwrap();
        let original = "Project root: /repos/CityCircle\nOriginal task contract: \"Working directory: /repos/CityCircle; viewport_position: above_fold|below_fold\"";
        let report = super::super::worktree_env::EnvironmentReport {
            state: super::super::worktree_env::ReportState::NothingDetected,
            projects: Vec::new(),
            toolchain_only: Vec::new(),
            scratch_dir: PathBuf::from("/state/worker-env/runs/r/scratch"),
            log_path: PathBuf::from("/state/worker-env/runs/r/bootstrap.log"),
            ready_marker: PathBuf::from("/state/worker-env/runs/r/env-ready"),
            timeout: Duration::from_secs(300),
        };
        let environment = worker_environment_block(&report, worktree.path());
        let prompt = scoped_worker_prompt(original, worktree.path(), &environment, None);
        assert!(prompt.starts_with("EXECUTION DIRECTORY / WRITABLE ROOT:"));
        // K3: the ENVIRONMENT section sits between the scope brief and the
        // task (so before the codebase map the task carries at its end).
        let env_at = prompt.find("ENVIRONMENT (prepared by the host").unwrap();
        assert!(prompt.find("ONLY directory").unwrap() < env_at);
        assert!(env_at < prompt.find("Project root: /repos/CityCircle").unwrap());
        assert!(prompt.contains("/state/worker-env/runs/r/scratch"));
        assert!(prompt.contains(&worktree.path().display().to_string()));
        assert!(
            prompt.ends_with(original),
            "the original contract must be unchanged"
        );
        assert!(prompt.find("ONLY directory").unwrap() < prompt.find("/repos/CityCircle").unwrap());
        assert!(prompt.contains("source-reference context, not your execution directory"));
        assert!(
            prompt.contains("dependency setup, tests and commits against this execution directory")
        );
    }

    fn env_nothing_prepared_report() -> super::super::worktree_env::EnvironmentReport {
        super::super::worktree_env::EnvironmentReport {
            state: super::super::worktree_env::ReportState::Skipped("unit test".into()),
            projects: Vec::new(),
            toolchain_only: Vec::new(),
            scratch_dir: PathBuf::from("/state/worker-env/runs/r/scratch"),
            log_path: PathBuf::from("/state/worker-env/runs/r/bootstrap.log"),
            ready_marker: PathBuf::from("/state/worker-env/runs/r/env-ready"),
            timeout: Duration::from_secs(300),
        }
    }

    /// b0 sphinx: every brief of a Python fix said "run `npm ci`" because the
    /// repository carries a karma `package.json`.
    #[test]
    fn env_the_npm_preflight_is_absent_for_a_python_goal() {
        let worktree = tempfile::tempdir().unwrap();
        std::fs::write(
            worktree.path().join("package.json"),
            r#"{"scripts":{"test":"karma start"}}"#,
        )
        .unwrap();
        std::fs::write(worktree.path().join("package-lock.json"), "{}").unwrap();
        let report = env_nothing_prepared_report();

        let python_goal = likely_files_from(
            &[],
            "Goal: fix dedent\nDescription: Edit sphinx/directives/code.py so that ...\n\
             Files the previous attempt read (most-read first): package.json (1), karma.conf.js (1)",
        );
        assert_eq!(python_goal, vec!["sphinx/directives/code.py".to_string()]);
        let block = worker_environment_block_for(&report, worktree.path(), &python_goal);
        assert!(!block.contains("DEPENDENCY PREFLIGHT"), "{block}");
        assert!(!block.contains("npm ci"), "{block}");

        // A JS goal, or one whose files are not known yet, keeps it.
        let js_goal = vec!["web/app.js".to_string()];
        let block = worker_environment_block_for(&report, worktree.path(), &js_goal);
        assert!(block.contains("DEPENDENCY PREFLIGHT"), "{block}");
        let unknown = worker_environment_block_for(&report, worktree.path(), &[]);
        assert_eq!(unknown, worker_environment_block(&report, worktree.path()));
        assert!(unknown.contains("DEPENDENCY PREFLIGHT"), "{unknown}");
    }

    /// b1 django-11964: a Python project that also ships a `package.json`,
    /// with the goal's files not yet known, is not told to `npm install`.
    #[test]
    fn env_no_npm_preflight_for_a_mixed_repo_when_the_goal_files_are_unknown() {
        let worktree = tempfile::tempdir().unwrap();
        std::fs::write(
            worktree.path().join("package.json"),
            r#"{"scripts":{"test":"grunt"}}"#,
        )
        .unwrap();
        std::fs::write(
            worktree.path().join("setup.py"),
            "from setuptools import setup\n",
        )
        .unwrap();
        let report = env_nothing_prepared_report();
        let unknown = worker_environment_block_for(&report, worktree.path(), &[]);
        assert!(!unknown.contains("DEPENDENCY PREFLIGHT"), "{unknown}");
        let js_goal = vec!["js_tests/admin/core.test.js".to_string()];
        let block = worker_environment_block_for(&report, worktree.path(), &js_goal);
        assert!(block.contains("DEPENDENCY PREFLIGHT"), "{block}");
    }

    #[test]
    fn lockfiles_are_review_excluded_but_not_generated_artefacts() {
        for path in [
            "package-lock.json",
            "web/yarn.lock",
            "poetry.lock",
            "Cargo.lock",
            "\"pnpm-lock.yaml\"",
        ] {
            assert!(is_lockfile_path(path), "{path}");
            assert!(is_review_excluded_artefact_path(path), "{path}");
            assert!(!is_generated_artefact_path(path), "{path}");
        }
        for path in ["node_modules/left-pad/index.js", "Django.egg-info/PKG-INFO"] {
            assert!(is_review_excluded_artefact_path(path), "{path}");
        }
        for path in [
            "src/package.py",
            "lock.json",
            "docs/yarn.md",
            "django/db/models/enums.py",
        ] {
            assert!(!is_review_excluded_artefact_path(path), "{path}");
        }
    }

    #[test]
    fn run_wall_arithmetic_and_check_time_box() {
        assert_eq!(
            remaining_run_wall_at(1740, 1_000, 1_600),
            Duration::from_secs(1140)
        );
        assert_eq!(remaining_run_wall_at(1740, 1_000, 9_000), Duration::ZERO);
        // A start stamp in the future counts as no time spent.
        assert_eq!(
            remaining_run_wall_at(100, 2_000, 1_000),
            Duration::from_secs(100)
        );

        let reserve = Duration::from_secs(150);
        assert!(!wall_below_reserve(None, reserve));
        assert!(!wall_below_reserve(Some(Duration::from_secs(151)), reserve));
        assert!(wall_below_reserve(Some(Duration::from_secs(149)), reserve));

        let s = Duration::from_secs;
        // min(configured, remaining − reserve)
        assert_eq!(
            check_time_box(Some(s(600)), Some(s(400)), reserve),
            Some(s(250))
        );
        assert_eq!(
            check_time_box(Some(s(60)), Some(s(400)), reserve),
            Some(s(60))
        );
        assert_eq!(check_time_box(Some(s(600)), None, reserve), Some(s(600)));
        assert_eq!(check_time_box(None, None, reserve), None);
        assert_eq!(check_time_box(None, Some(s(400)), reserve), Some(s(250)));
        assert_eq!(
            check_time_box(Some(s(600)), Some(s(100)), reserve),
            Some(Duration::ZERO)
        );
    }

    fn env_report_with_project(
        ecosystem: super::super::worktree_env::Ecosystem,
        outcome: super::super::worktree_env::ProjectOutcome,
    ) -> super::super::worktree_env::EnvironmentReport {
        let mut report = env_nothing_prepared_report();
        report.state = super::super::worktree_env::ReportState::Ran;
        report
            .projects
            .push(super::super::worktree_env::ProjectReport {
                ecosystem,
                rel: ".".into(),
                runtime: None,
                install_summary: String::new(),
                test_command: None,
                environment_path: None,
                activated: false,
                outcome,
                notes: Vec::new(),
                warnings: Vec::new(),
                commands_run: Vec::new(),
            });
        report
    }

    /// U4 (b3 sphinx-10323): a Node command whose bootstrap failed is not
    /// handed to the worker; one line says which was dropped and why. The
    /// same command with a prepared environment is left alone.
    #[test]
    fn u4_a_command_of_a_failed_bootstrap_is_dropped_with_one_line() {
        use super::super::worktree_env::{Ecosystem, ProjectOutcome};
        let worktree = tempfile::tempdir().unwrap();
        let instructions = "Acceptance criteria:\n- run `npm run test`";
        let failed = env_report_with_project(
            Ecosystem::Node,
            ProjectOutcome::Failed {
                step: "install".into(),
                command: "npm ci".into(),
                log_tail: String::new(),
            },
        );
        let block = acceptance_commands_block(instructions, worktree.path(), None, &failed);
        assert!(
            block.contains("Acceptance commands dropped by the host"),
            "{block}"
        );
        assert!(
            block.contains("the Node environment bootstrap failed"),
            "{block}"
        );
        assert!(!block.contains("UN-RUNNABLE"), "{block}");
        assert_eq!(
            block.matches("dropped by the host").count(),
            1,
            "one line: {block}"
        );
        // The brief's own dropped line is not announced a second time.
        let with_brief_line = format!(
            "{instructions}\nAcceptance commands dropped by the host (x): the Node environment \
             bootstrap failed, so `npm run test` cannot run here.\n"
        );
        let again = acceptance_commands_block(&with_brief_line, worktree.path(), None, &failed);
        assert_eq!(again.matches("dropped by the host").count(), 1, "{again}");
        // A prepared Node environment: nothing is dropped.
        let ready = env_report_with_project(Ecosystem::Node, ProjectOutcome::Prepared);
        let block = acceptance_commands_block(instructions, worktree.path(), None, &ready);
        assert!(!block.contains("dropped by the host"), "{block}");
    }

    /// U2: prior work that is a checkpoint commit on a goal branch is
    /// committed work; the refusal never says no attempt produced any.
    #[test]
    fn u2_a_committed_partial_state_is_not_reported_as_no_committed_work() {
        let outcome = wall_budget_exhausted_outcome(
            Duration::from_secs(732),
            Duration::from_secs(656),
            Some(
                "committed_on_goal_branch (goal/20260929_2 @ 65d0a24, checkpoint_with_diff)".into(),
            ),
        );
        assert!(outcome.reason.contains("committed_on_goal_branch"));
        assert!(
            !outcome.reason.contains("no prior attempt"),
            "{}",
            outcome.reason
        );
    }

    /// M5: a command the task names whose program is not on this worktree's
    /// PATH is marked un-runnable (never promised), and nothing is said about
    /// a command that runs as written.
    #[test]
    fn env_task_commands_are_checked_against_the_worktree_path() {
        let worktree = tempfile::tempdir().unwrap();
        let report = env_nothing_prepared_report();
        let instructions = "Acceptance criteria:\n- `env-m5-no-such-runner tests/x.py` exits 0\n\
                            - `sh -c true` exits 0";
        let block = acceptance_commands_block(instructions, worktree.path(), None, &report);
        assert!(block.contains("UN-RUNNABLE"), "{block}");
        assert!(block.contains("env-m5-no-such-runner"), "{block}");
        assert!(
            block.contains("not something you must make pass"),
            "{block}"
        );
        assert!(
            !block.contains("`sh -c true`"),
            "a runnable command is not mentioned: {block}"
        );
        assert_eq!(
            acceptance_commands_block("No commands here.", worktree.path(), None, &report),
            ""
        );
    }

    #[tokio::test]
    async fn external_cli_rejects_acp_adapters_instead_of_misreporting_support() {
        // Even a lazy SQLx pool needs a runtime; keep its storage isolated.
        let temp = tempfile::tempdir().unwrap();
        let engine = ExternalCliEngine {
            bin: "claude-agent-acp".to_string(),
            args: vec![PROMPT_TOKEN.to_string()],
            persona_override: None,
            session_manager: Arc::new(SessionManager::new(temp.path().to_path_buf())),
        };
        let error = engine
            .validate_adapter()
            .expect_err("ACP cannot run through the plain CLI protocol");
        assert!(error.contains("provider-backed ACP worker engine"));
    }

    fn billing_gate_task(root: &Path, billing_class: &str) -> GoalTask {
        GoalTask {
            start_permit: None,
            card_title: "billing gate".to_string(),
            instructions: "do not run".to_string(),
            working_dir: root.to_path_buf(),
            baseline_commit: Some("HEAD".to_string()),
            timeout: Duration::from_secs(30),
            output_tx: None,
            parent_session_id: None,
            goal_id: Some("goal-billing-gate".to_string()),
            budget_task_id: Some("task-billing-gate".to_string()),
            billing_class: crate::config::agent_identity::WorkerBillingClass::parse(billing_class)
                .ok(),
            provider: Some("configured-provider".to_string()),
            model: Some("configured-model".to_string()),
            cli_identity: Some("configured-cli".to_string()),
            project_id: None,
            code_map: None,
        }
    }

    #[tokio::test]
    async fn paid_external_cli_is_denied_before_worktree_or_process_effects() {
        let temp = tempfile::tempdir().unwrap();
        let engine = ExternalCliEngine {
            bin: "configured-cli".to_string(),
            args: vec!["{prompt}".to_string()],
            persona_override: None,
            session_manager: Arc::new(SessionManager::new(temp.path().to_path_buf())),
        };
        let error = match engine
            .spawn(billing_gate_task(temp.path(), "paid_api"))
            .await
        {
            Err(error) => error,
            Ok(_) => panic!("generic paid CLI must be denied"),
        };
        assert!(error.contains("paid_api"), "{error}");
        assert!(error.contains("finite cost bound"), "{error}");
        assert!(
            !temp.path().join(".permagent-goal-worktrees").exists(),
            "billing denial must precede worktree creation"
        );
    }

    #[tokio::test]
    async fn unknown_external_cli_billing_is_denied_before_worktree_or_process_effects() {
        let temp = tempfile::tempdir().unwrap();
        let engine = ExternalCliEngine {
            bin: "configured-cli".to_string(),
            args: vec!["{prompt}".to_string()],
            persona_override: None,
            session_manager: Arc::new(SessionManager::new(temp.path().to_path_buf())),
        };
        let error = match engine
            .spawn(billing_gate_task(temp.path(), "vendor_name"))
            .await
        {
            Err(error) => error,
            Ok(_) => panic!("unknown billing must fail closed"),
        };
        assert!(error.contains("unknown billing class"), "{error}");
        assert!(
            !temp.path().join(".permagent-goal-worktrees").exists(),
            "billing denial must precede worktree creation"
        );
    }

    #[tokio::test]
    async fn omitted_external_cli_billing_is_denied_before_worktree_or_process_effects() {
        let temp = tempfile::tempdir().unwrap();
        let engine = ExternalCliEngine {
            bin: "configured-cli".to_string(),
            args: vec!["{prompt}".to_string()],
            persona_override: None,
            session_manager: Arc::new(SessionManager::new(temp.path().to_path_buf())),
        };
        let mut task = billing_gate_task(temp.path(), "subscription");
        task.billing_class = None;
        let error = match engine.spawn(task).await {
            Err(error) => error,
            Ok(_) => panic!("omitted billing must fail closed"),
        };
        assert!(error.contains("unknown billing class"), "{error}");
        assert!(!temp.path().join(".permagent-goal-worktrees").exists());
    }

    /// External workers use the same durable session table as internal
    /// subagents. The id remains resolvable after reopening the store, and the
    /// goal's worker-session projection can therefore recover its spend.
    #[tokio::test]
    async fn external_worker_session_is_durable_parented_and_goal_attributed() {
        let temp = tempfile::tempdir().unwrap();
        let manager = Arc::new(SessionManager::new(temp.path().to_path_buf()));
        let parent = manager
            .create_session(
                temp.path().to_path_buf(),
                "parent".to_string(),
                SessionType::User,
                GooseMode::Auto,
            )
            .await
            .unwrap();
        let task = GoalTask {
            start_permit: None,
            card_title: "Implement accounting".to_string(),
            instructions: "do the work".to_string(),
            working_dir: temp.path().to_path_buf(),
            baseline_commit: None,
            timeout: Duration::from_secs(30),
            output_tx: None,
            parent_session_id: Some(parent.id.clone()),
            goal_id: Some("card-42".to_string()),
            budget_task_id: Some("task-parent".to_string()),
            billing_class: Some(crate::config::agent_identity::WorkerBillingClass::Subscription),
            provider: Some("openai".to_string()),
            model: Some("gpt-5-codex".to_string()),
            cli_identity: Some("codex".to_string()),
            project_id: None,
            code_map: None,
        };
        let engine = ExternalCliEngine {
            bin: "codex".to_string(),
            args: vec![],
            persona_override: None,
            session_manager: manager.clone(),
        };

        let worker_id = engine.create_worker_session(&task).await.unwrap();
        // 4a1b5ba3 moved identity inheritance out of `create_worker_session`
        // into `prepare`, right after it; mirror that sequence here.
        inherit_worker_metadata(
            &manager,
            &worker_id,
            task.budget_task_id.as_deref(),
            task.goal_id.as_deref(),
        )
        .await
        .unwrap();
        assert!(!worker_id.starts_with("cli-"));
        let worker = manager.get_session(&worker_id, false).await.unwrap();
        assert_eq!(worker.session_type, SessionType::SubAgent);
        assert_eq!(
            worker.parent_session_id.as_deref(),
            Some(parent.id.as_str())
        );
        assert_eq!(
            worker_identity_env(
                &worker_id,
                task.goal_id.as_deref(),
                task.budget_task_id.as_deref(),
            ),
            vec![
                (
                    crate::session::WORKER_SESSION_ID_ENV.to_string(),
                    worker_id.clone()
                ),
                (
                    crate::session::GOAL_ID_ENV.to_string(),
                    "card-42".to_string()
                ),
                (
                    crate::session::BUDGET_TASK_ID_ENV.to_string(),
                    "task-parent".to_string()
                ),
            ]
        );

        manager
            .update(&worker_id)
            .accumulate_tokens(37, 30, 7)
            .apply()
            .await
            .unwrap();

        // Reopen through a fresh manager to exercise the restart path rather
        // than relying on an in-memory Session value.
        let reopened = SessionManager::new(temp.path().to_path_buf());
        let reopened_worker = reopened.get_session(&worker_id, false).await.unwrap();
        assert_eq!(
            crate::session::budget_task_id(&reopened_worker.extension_data).as_deref(),
            Some("task-parent")
        );
        assert_eq!(
            crate::session::goal_id(&reopened_worker.extension_data).as_deref(),
            Some("card-42")
        );
        assert_eq!(reopened_worker.accumulated_total_tokens, Some(37));
        let pool = reopened.pool_clone().await.unwrap();
        let metadata = serde_json::json!({"worker_session_ids": [worker_id]});
        assert_eq!(
            crate::goal_transition::goal_spent_tokens(&pool, &metadata)
                .await
                .unwrap(),
            37
        );
    }

    #[test]
    fn external_cli_launch_uses_the_same_augmented_path_as_its_probe() {
        let cmd = build_cli_command("sh", &[], Path::new("."), false)
            .expect("the standard shell resolves through SearchPaths");
        assert!(
            Path::new(cmd.as_std().get_program()).is_absolute(),
            "the launcher must pin the executable resolved by SearchPaths"
        );
        let path = cmd
            .as_std()
            .get_envs()
            .find(|(key, _)| *key == "PATH")
            .and_then(|(_, value)| value)
            .expect("the augmented PATH is exported to worker subprocesses")
            .to_string_lossy();
        assert!(
            path.contains("/.local/bin") || path.contains("/usr/local/bin"),
            "expected Permagent search roots in worker PATH, got {path}"
        );
    }

    // ---- completion watchdog (2026-11-26): fake worker scripts, never a real CLI ----

    #[test]
    fn result_event_line_is_detected() {
        assert!(is_result_event_line(
            br#"{"type":"result","subtype":"success"}"#
        ));
        assert!(!is_result_event_line(br#"{"type":"assistant"}"#));
    }

    #[cfg(unix)]
    fn watched_repo() -> (tempfile::TempDir, String) {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        for args in [
            vec!["init", "-q"],
            vec![
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "base",
            ],
        ] {
            assert!(std::process::Command::new("git")
                .args(&args)
                .current_dir(d)
                .status()
                .unwrap()
                .success());
        }
        let head = String::from_utf8(
            std::process::Command::new("git")
                .args(["rev-parse", "HEAD"])
                .current_dir(d)
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap()
        .trim()
        .to_string();
        (tmp, head)
    }

    #[cfg(unix)]
    async fn run_fake(
        script: &str,
        dir: &Path,
        baseline: &str,
        timeout: Duration,
        wd: WorkerWatchdog,
    ) -> GoalOutcome {
        let mut cmd = build_cli_command(
            "/bin/sh",
            &["-c".to_string(), script.to_string()],
            dir,
            false,
        )
        .expect("resolve sh");
        let child = cmd.spawn().expect("spawn fake worker");
        let pid = child.id();
        await_external_child_watched(
            child,
            pid,
            "fake".into(),
            dir.to_path_buf(),
            baseline.into(),
            timeout,
            None,
            None,
            wd,
            goal_push_switched_off(),
        )
        .await
    }

    #[cfg(unix)]
    fn pid_alive_in(file: &Path) -> bool {
        let pid: u32 = std::fs::read_to_string(file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        external_process_is_alive(pid)
    }

    const FAST: WorkerWatchdog = WorkerWatchdog {
        result_grace: Duration::from_millis(500),
        idle: Duration::from_secs(2),
    };

    /// (a) does the work, emits `result`, then lingers with a background child.
    #[cfg(unix)]
    #[tokio::test]
    async fn watchdog_finalizes_lingering_worker_and_leaves_no_orphans() {
        let (tmp, base) = watched_repo();
        let pidfile = tmp.path().join("bg.pid");
        let script = format!(
            "echo hi > hello.txt; git add hello.txt; git -c user.name=t -c user.email=t@t commit -qm w; \
             printf '{{\"type\":\"result\"}}\\n'; sleep 300 & echo $! > {}; sleep 300",
            pidfile.display()
        );
        let t0 = std::time::Instant::now();
        let outcome = run_fake(&script, tmp.path(), &base, Duration::from_secs(60), FAST).await;
        assert!(
            matches!(outcome, GoalOutcome::Success(_)),
            "got {outcome:?}"
        );
        assert!(
            t0.elapsed() < Duration::from_secs(15),
            "must not wait for the lingering sleep"
        );
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!pid_alive_in(&pidfile), "background child was orphaned");
    }

    /// (b) does the work and exits.
    #[cfg(unix)]
    #[tokio::test]
    async fn watchdog_clean_exit_is_success() {
        let (tmp, base) = watched_repo();
        let script = "printf '{\"type\":\"result\"}\\n'";
        let outcome = run_fake(script, tmp.path(), &base, Duration::from_secs(30), FAST).await;
        assert!(
            matches!(outcome, GoalOutcome::Success(_)),
            "got {outcome:?}"
        );
    }

    /// (c) hangs without working: honest failure, process tree reaped.
    #[cfg(unix)]
    #[tokio::test]
    async fn watchdog_idle_without_deliverable_fails_honestly() {
        let (tmp, base) = watched_repo();
        let pidfile = tmp.path().join("bg.pid");
        let script = format!("sleep 300 & echo $! > {}; sleep 300", pidfile.display());
        let outcome = run_fake(&script, tmp.path(), &base, Duration::from_secs(60), FAST).await;
        match outcome {
            GoalOutcome::Failed(m) => assert!(m.contains("idle watchdog"), "msg: {m}"),
            other => panic!("expected Failed, got {other:?}"),
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!pid_alive_in(&pidfile), "background child was orphaned");
    }

    /// Committed work but never emitted `result` and went silent: finalize.
    #[cfg(unix)]
    #[tokio::test]
    async fn watchdog_idle_with_commit_finalizes() {
        let (tmp, base) = watched_repo();
        let script = "echo hi > a.txt; git add a.txt; git -c user.name=t -c user.email=t@t commit -qm w; sleep 300";
        let outcome = run_fake(script, tmp.path(), &base, Duration::from_secs(60), FAST).await;
        assert!(
            matches!(outcome, GoalOutcome::Success(_)),
            "got {outcome:?}"
        );
    }

    /// Hard timeout still ends in TimedOut.
    #[cfg(unix)]
    #[tokio::test]
    async fn watchdog_hard_timeout_still_applies() {
        let (tmp, base) = watched_repo();
        let wd = WorkerWatchdog {
            result_grace: Duration::from_secs(30),
            idle: Duration::from_secs(30),
        };
        let outcome = run_fake("sleep 300", tmp.path(), &base, Duration::from_secs(1), wd).await;
        assert!(
            matches!(outcome, GoalOutcome::TimedOut { secs: 1 }),
            "got {outcome:?}"
        );
    }

    #[tokio::test]
    async fn external_cli_times_out_and_reports_timeout() {
        // `sleep 5` bounded by a 1s timeout must yield TimedOut, killing the proc.
        let outcome = run_external_cli(
            "sleep",
            &["5".to_string()],
            Path::new("."),
            "HEAD",
            Duration::from_secs(1),
        )
        .await;
        assert!(
            matches!(outcome, GoalOutcome::TimedOut { secs: 1 }),
            "expected TimedOut, got {:?}",
            outcome
        );
    }

    /// The receipt timestamp must describe the first stdout bytes, not process
    /// completion. Keep collecting the complete stream after emitting it.
    #[cfg(unix)]
    #[tokio::test]
    async fn streaming_output_reports_first_bytes_before_child_exit() {
        let mut cmd = build_cli_command(
            "/bin/sh",
            &[
                "-c".to_string(),
                "printf first; sleep 2; printf second".to_string(),
            ],
            Path::new("."),
            false,
        )
        .expect("resolve fake streaming worker shell");
        let child = cmd.spawn().expect("spawn fake streaming worker");
        let (output_tx, mut output_rx) = mpsc::unbounded_channel();
        let collector = tokio::spawn(collect_child_output(child, Some(output_tx), None));

        let event = tokio::time::timeout(Duration::from_secs(1), output_rx.recv())
            .await
            .expect("first stdout event must arrive promptly")
            .expect("stdout event channel closed unexpectedly");
        let first_output_at = chrono::DateTime::parse_from_rfc3339(&event.observed_at)
            .expect("event timestamp is RFC3339");
        let mut receipt =
            crate::agents::platform_extensions::execution_receipt::ExecutionReceipt::new(
                "worker",
                "session",
                serde_json::Value::Null,
                "lifecycle",
                chrono::Utc::now().to_rfc3339(),
                1,
            );
        receipt.observe_output(event.observed_at.clone(), chrono::Utc::now().to_rfc3339());
        assert_eq!(
            receipt.first_output_at.as_deref(),
            Some(event.observed_at.as_str())
        );
        assert!(
            !collector.is_finished(),
            "first_output_at must be stamped while the child is still running"
        );

        let output = collector.await.unwrap().unwrap();
        let exited_at = chrono::Utc::now();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"firstsecond");
        assert!(
            exited_at
                .signed_duration_since(first_output_at)
                .num_milliseconds()
                >= 1_000,
            "first_output_at was stamped too close to child exit"
        );
    }

    /// #490: a cancel must actually stop the worker. Spawn a long sleep in its
    /// own process group, group-kill it by pid, and confirm it is reaped fast
    /// (not left running for its full duration).
    #[cfg(unix)]
    #[tokio::test]
    async fn kill_process_group_reaps_the_worker() {
        let mut cmd = build_cli_command("sleep", &["30".to_string()], Path::new("."), false)
            .expect("resolve sleep");
        let mut child = cmd.spawn().expect("spawn sleep");
        let pid = child.id().expect("child has a pid");

        kill_process_group(pid);

        let status = tokio::time::timeout(Duration::from_secs(5), child.wait())
            .await
            .expect("killed worker must exit well before its 30s sleep")
            .expect("wait succeeds");
        assert!(!status.success(), "SIGKILLed process is not a clean exit");
    }

    #[tokio::test]
    async fn external_cli_nonzero_exit_is_failure() {
        let outcome = run_external_cli(
            "sh",
            &["-c".to_string(), "exit 3".to_string()],
            Path::new("."),
            "HEAD",
            Duration::from_secs(10),
        )
        .await;
        match outcome {
            GoalOutcome::Failed(msg) => assert!(msg.contains("status 3"), "msg: {}", msg),
            other => panic!("expected Failed, got {:?}", other),
        }
    }

    #[tokio::test]
    async fn external_cli_zero_exit_is_success() {
        let outcome =
            run_external_cli("true", &[], Path::new("."), "HEAD", Duration::from_secs(10)).await;
        assert!(
            matches!(outcome, GoalOutcome::Success(_)),
            "expected Success, got {:?}",
            outcome
        );
    }

    #[test]
    fn durable_external_pid_probe_distinguishes_live_and_absent_processes() {
        assert!(external_process_is_alive(std::process::id()));
        assert!(!external_process_is_alive(0));
        assert!(!external_process_is_alive(u32::MAX));
    }

    #[test]
    fn parse_shortstat_extracts_counts() {
        assert_eq!(
            parse_shortstat(" 3 files changed, 1159 insertions(+), 4 deletions(-)"),
            (3, 1159, 4)
        );
        assert_eq!(
            parse_shortstat(" 1 file changed, 2 insertions(+)"),
            (1, 2, 0)
        );
        assert_eq!(parse_shortstat(""), (0, 0, 0));
    }

    /// End-to-end evidence capture: a worker that commits in its worktree must
    /// surface its commit SHA, diffstat counts, and a not-pushed marker.
    #[tokio::test]
    async fn collect_evidence_captures_commit_and_diffstat() {
        let tmp = tempfile::TempDir::new().unwrap();
        let repo = tmp.path().join("proj");
        std::fs::create_dir(&repo).unwrap();
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .output()
                .unwrap()
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "t@t.t"]);
        git(&["config", "user.name", "t"]);
        std::fs::write(repo.join("a.txt"), "one\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "base"]);
        let baseline = String::from_utf8(git(&["rev-parse", "HEAD"]).stdout)
            .unwrap()
            .trim()
            .to_string();
        // Worker does its work.
        std::fs::write(repo.join("a.txt"), "one\ntwo\n").unwrap();
        std::fs::write(repo.join("b.txt"), "new\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "did the work"]);

        let ev = collect_evidence(&repo, &baseline, "summary".to_string()).await;
        assert_eq!(ev.baseline_commit, baseline);
        assert_eq!(ev.commits.len(), 1, "one commit above baseline");
        assert!(ev.commits[0].contains("did the work"));
        assert!(ev.head_commit.is_some());
        assert_eq!(ev.files_changed, 2);
        assert_eq!(ev.insertions, 2);
        assert!(ev.push_target.is_none(), "no remote → not pushed");
        assert_eq!(ev.worker_summary, "summary");
        assert!(!ev.diff_errored, "a successful diff is not errored");
    }

    /// Fix A (#505): when the diff git command itself FAILS (here: the dir is not
    /// a git repo, so `git diff baseline..HEAD` errors), the evidence is marked
    /// `diff_errored` — distinguishing a git ERROR from a genuine empty diff, so
    /// `files_changed == 0` is never silently trusted as "no work".
    #[tokio::test]
    async fn collect_evidence_flags_git_failure_as_errored() {
        let tmp = tempfile::TempDir::new().unwrap();
        // A plain directory — not a git repo. Every `git -C` call here fails.
        let ev = collect_evidence(tmp.path(), "deadbeef", "summary".to_string()).await;
        assert!(
            ev.diff_errored,
            "a failed diff git command must surface as ERRORED, not a clean zero-diff"
        );
        assert_eq!(
            ev.files_changed, 0,
            "no count is recoverable from a failure"
        );
    }

    /// Fix (#523), the mechanism test: the in-worktree hooks capture the worker's
    /// TRUE base — the parent of its FIRST commit — and re-capture it when the
    /// worker rebases (the concurrent-push case). Proves correctness across
    /// fast-forward-before-commit AND rebase-after-commit, the exact cases a
    /// dispatch-time or `head^` anchor gets wrong.
    #[tokio::test]
    async fn work_base_hook_captures_true_base_across_ff_and_rebase() {
        let tmp = tempfile::TempDir::new().unwrap();
        let repo = tmp.path().join("proj");
        std::fs::create_dir(&repo).unwrap();

        // Plain git (no hook): the foreign commits exist BEFORE the worktree's
        // hooks are installed — in reality they arrive via fetch/fast-forward, not
        // a local `git commit`, so `post-commit` never fires for them.
        let plain = |args: &[&str]| worker_git_ok(&repo, &[], args);
        let rev = |r: &str| plain(&["rev-parse", r]);

        plain(&["init", "-q", "-b", "work"]);
        plain(&["config", "user.email", "t@t.t"]);
        plain(&["config", "user.name", "t"]);
        std::fs::write(repo.join("a.txt"), "base\n").unwrap();
        plain(&["add", "-A"]);
        plain(&["commit", "-q", "-m", "B0"]);
        // A foreign commit the worker fast-forwards onto before doing any work.
        std::fs::write(repo.join("other.txt"), "other goal\n").unwrap();
        plain(&["add", "-A"]);
        plain(&["commit", "-q", "-m", "O1-foreign"]);
        let o1 = rev("HEAD");

        // Now the worktree exists and the hooks are installed; the worker's git is
        // routed at them exactly as the dispatch env does.
        let hooks_dir = install_work_base_hooks(&repo).await.expect("hooks install");
        let work_base_file = hooks_dir.join("work_base");
        let pairs = worker_git_env(Some(&hooks_dir));
        let git = |args: &[&str]| worker_git_ok(&repo, &pairs, args);

        // The worker's FIRST commit — post-commit records its parent (= O1).
        std::fs::write(repo.join("work.txt"), "the work\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "W1"]);
        let captured = std::fs::read_to_string(&work_base_file).unwrap();
        assert_eq!(
            captured.trim(),
            o1,
            "base must be the parent of the worker's first commit (post-FF), not the dispatch baseline"
        );
        let w1 = rev("HEAD");
        git(&["commit", "-q", "--amend", "-m", "W1 amended"]);
        let amended = rev("HEAD");
        assert_ne!(amended, w1);
        assert_eq!(
            std::fs::read_to_string(&work_base_file).unwrap().trim(),
            o1,
            "amending the first commit must not move the base"
        );

        // A concurrent push lands as a foreign O2 on top of O1 (again via plain
        // git — it is not the worker's commit), and the worker rebases its work
        // onto it before re-pushing. post-rewrite must re-capture O2.
        plain(&["branch", "side", &o1]);
        plain(&["checkout", "-q", "side"]);
        std::fs::write(repo.join("other2.txt"), "second other goal\n").unwrap();
        plain(&["add", "-A"]);
        plain(&["commit", "-q", "-m", "O2-foreign"]);
        let o2 = rev("HEAD");
        plain(&["checkout", "-q", "work"]);
        git(&["rebase", "-q", "side"]);
        assert_ne!(rev("HEAD"), amended);
        let captured2 = std::fs::read_to_string(&work_base_file).unwrap();
        assert_eq!(
            captured2.trim(),
            o2,
            "after a rebase (concurrent-push integration) the base must re-capture to the new parent O2"
        );
    }

    /// Fix (#531), the head-side mechanism test: the in-worktree hook records the
    /// worker's TRUE head — the tip at its LAST commit (last-wins), re-captured on
    /// rebase. This is the head analogue of the #523 base fix. A record that stays
    /// behind would not show that the worktree's HEAD lacks the worker's last commit.
    #[tokio::test]
    async fn work_head_hook_captures_tip_across_multi_commit_and_rebase() {
        let tmp = tempfile::TempDir::new().unwrap();
        let repo = tmp.path().join("proj");
        std::fs::create_dir(&repo).unwrap();

        let plain = |args: &[&str]| worker_git_ok(&repo, &[], args);
        let rev = |r: &str| plain(&["rev-parse", r]);

        plain(&["init", "-q", "-b", "work"]);
        plain(&["config", "user.email", "t@t.t"]);
        plain(&["config", "user.name", "t"]);
        std::fs::write(repo.join("a.txt"), "base\n").unwrap();
        plain(&["add", "-A"]);
        plain(&["commit", "-q", "-m", "B0"]);
        let b0 = rev("HEAD");

        let hooks_dir = install_work_base_hooks(&repo).await.expect("hooks install");
        let work_head_file = hooks_dir.join("work_head");
        let pairs = worker_git_env(Some(&hooks_dir));
        let git = |args: &[&str]| worker_git_ok(&repo, &pairs, args);

        // First worker commit W1 — head records W1.
        std::fs::write(repo.join("w1.txt"), "one\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "W1"]);
        let w1 = rev("HEAD");
        assert_eq!(
            std::fs::read_to_string(&work_head_file).unwrap().trim(),
            w1,
            "head must record the first commit"
        );

        // Second worker commit W2 — the record is LAST-WINS and moves to the tip.
        std::fs::write(repo.join("w2.txt"), "two\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "W2"]);
        let w2 = rev("HEAD");
        assert_ne!(w1, w2, "W2 is a distinct, newer commit than W1");
        assert_eq!(
            std::fs::read_to_string(&work_head_file).unwrap().trim(),
            w2,
            "head must re-capture (last-wins) to the worker's TIP, not stay at the ancestor W1"
        );

        git(&["commit", "-q", "--amend", "-m", "W2 amended"]);
        let amended = rev("HEAD");
        assert_ne!(w2, amended);
        assert_eq!(
            std::fs::read_to_string(&work_head_file).unwrap().trim(),
            amended,
            "amending the tip must move the head with it"
        );

        // A concurrent push lands a foreign O on the side; the worker rebases its
        // two commits onto it. post-rewrite must re-capture head to the rebased tip.
        plain(&["branch", "side", &b0]);
        plain(&["checkout", "-q", "side"]);
        std::fs::write(repo.join("other.txt"), "concurrent\n").unwrap();
        plain(&["add", "-A"]);
        plain(&["commit", "-q", "-m", "O-foreign"]);
        plain(&["checkout", "-q", "work"]);
        git(&["rebase", "-q", "side"]);
        let rebased_tip = rev("HEAD");
        assert_ne!(amended, rebased_tip);
        assert_eq!(
            std::fs::read_to_string(&work_head_file).unwrap().trim(),
            rebased_tip,
            "after a rebase the head must re-capture to the new rebased tip"
        );
    }

    /// The worker's env also reaches the repositories its test suite works in.
    /// Commits there are not the goal's work: they leave the record alone, before
    /// and after the worker's first commit, and run that repository's own hooks.
    #[tokio::test]
    async fn work_base_hooks_ignore_commits_in_other_repositories() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, baseline) = init_repo_with_remote(tmp.path());
        let wt = create_goal_worktree(&repo, &baseline, "cli-other-repos")
            .await
            .unwrap();
        let hooks_dir = install_work_base_hooks(&wt).await.expect("hooks install");
        let pairs = worker_git_env(Some(&hooks_dir));
        let commit = |dir: &Path, message: &str| {
            let out = worker_git(
                dir,
                &pairs,
                &["commit", "-q", "--allow-empty", "-m", message],
            );
            assert!(out.status.success(), "{out:?}");
        };

        let suite = tmp.path().join("suite");
        std::fs::create_dir(&suite).unwrap();
        let (other, _) = init_repo_with_remote(&suite);
        let own_hook = other.join(".git").join("hooks").join("post-commit");
        std::fs::create_dir_all(own_hook.parent().unwrap()).unwrap();
        std::fs::write(&own_hook, "#!/bin/sh\necho ran >> own-hook.log\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&own_hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        commit(&other, "suite, before");
        assert_eq!(read_work_base(&wt).await, None);
        assert_eq!(read_work_head(&wt).await, None);

        commit(&wt, "the work");
        let head = git_text(&wt, &["rev-parse", "HEAD"]).await;
        commit(&other, "suite, after");
        assert_eq!(read_work_base(&wt).await, Some(baseline));
        assert_eq!(read_work_head(&wt).await, Some(head));

        let log = std::fs::read_to_string(other.join("own-hook.log")).unwrap_or_default();
        assert_eq!(log.lines().count(), 2, "the repository's own hook must run");
    }

    /// A goal worktree with the hooks in place, and the worker in it.
    struct HookedWorktree {
        repo: PathBuf,
        dir: PathBuf,
        baseline: String,
        hooks_dir: PathBuf,
        _tmp: tempfile::TempDir,
    }

    impl HookedWorktree {
        async fn new(run_id: &str) -> Self {
            let tmp = tempfile::TempDir::new().unwrap();
            let (repo, baseline) = init_repo_with_remote(tmp.path());
            let dir = create_goal_worktree(&repo, &baseline, run_id)
                .await
                .unwrap();
            let hooks_dir = install_work_base_hooks(&dir).await.expect("hooks install");
            Self {
                repo,
                dir,
                baseline,
                hooks_dir,
                _tmp: tmp,
            }
        }

        /// A git command of the worker, which must succeed. Returns its output.
        fn git(&self, args: &[&str]) -> String {
            worker_git_ok(&self.dir, &worker_git_env(Some(&self.hooks_dir)), args)
        }

        fn head(&self) -> String {
            self.git(&["rev-parse", "HEAD"])
        }

        /// The worker commits a new `file`. Returns the commit.
        fn commit(&self, file: &str) -> String {
            std::fs::write(self.dir.join(file), file).unwrap();
            self.git(&["add", file]);
            self.git(&["commit", "-q", "-m", file]);
            self.head()
        }

        /// Base and head in the files the hooks write. The evidence would hide a
        /// missing head, it names the worktree's.
        fn recorded(&self) -> (String, String) {
            let read = |name: &str| {
                let text = std::fs::read_to_string(self.hooks_dir.join(name)).unwrap();
                text.trim().to_string()
            };
            (read("work_base"), read("work_head"))
        }

        async fn evidence(&self) -> GoalEvidence {
            collect_evidence(&self.dir, &self.baseline, "Done.".to_string()).await
        }
    }

    /// The evidence names the commit that the scan, the checks and the landing act
    /// on, also when the worker's last step is one the hooks do not see. A reset on
    /// the goal branch is the worker's decision, so nothing is missing after it.
    #[tokio::test]
    async fn evidence_names_the_live_commit_after_a_fast_forward_or_a_reset() {
        let worker = HookedWorktree::new("cli-live-head").await;
        let first = worker.commit("w1.txt");
        git(&worker.repo, &["checkout", "-q", "-b", "side", &first]);
        commit_in_worktree(&worker.repo, "other.txt");
        worker.git(&["merge", "-q", "--ff-only", "side"]);
        let merged = worker.head();
        assert_ne!(merged, first);
        assert_eq!(worker.recorded(), (worker.baseline.clone(), first));
        let evidence = worker.evidence().await;
        assert_eq!(evidence.head_commit.as_ref(), Some(&merged));
        assert_eq!(evidence.work_base_commit.as_ref(), Some(&worker.baseline));

        let dropped = worker.commit("w2.txt");
        worker.git(&["reset", "-q", "--hard", &merged]);
        assert_eq!(worker.recorded(), (worker.baseline.clone(), dropped));
        let evidence = worker.evidence().await;
        assert_eq!(evidence.head_commit.as_ref(), Some(&merged));
        assert_eq!(evidence.work_base_commit.as_ref(), Some(&worker.baseline));
        assert_eq!(evidence.worker_summary, "Done.");
    }

    /// HEAD was left off the goal branch and lacks a commit of the worker: the
    /// evidence has a head without a base, which the verifier grades Uncertain, and
    /// its summary names the commit.
    #[tokio::test]
    async fn evidence_withholds_the_base_when_head_off_the_goal_branch_lacks_work() {
        let worker = HookedWorktree::new("cli-off-branch").await;
        let first = worker.commit("w1.txt");
        let second = worker.commit("w2.txt");

        worker.git(&["checkout", "-q", "--detach"]);
        let evidence = worker.evidence().await;
        assert_eq!(evidence.head_commit.as_ref(), Some(&second));
        assert_eq!(evidence.work_base_commit.as_ref(), Some(&worker.baseline));
        assert_eq!(evidence.worker_summary, "Done.", "HEAD has all the work");

        let elsewhere: [&[&str]; 2] = [
            &["checkout", "-q", "--detach", first.as_str()],
            &["checkout", "-q", "-b", "elsewhere", first.as_str()],
        ];
        for checkout in elsewhere {
            worker.git(checkout);
            let evidence = worker.evidence().await;
            assert_eq!(evidence.head_commit.as_ref(), Some(&first));
            assert_eq!(evidence.work_base_commit, None);
            let summary = evidence.worker_summary;
            assert!(summary.contains("review needed"), "{summary}");
            assert!(summary.contains(&second), "{summary}");
            assert!(summary.ends_with("Done."), "{summary}");
        }
    }

    /// A rebase that stops at a conflict has applied the commits before it, and the
    /// hooks can have recorded those. The others are on the goal branch alone.
    #[tokio::test]
    async fn evidence_withholds_the_base_during_an_unfinished_rebase() {
        let worker = HookedWorktree::new("cli-unfinished-rebase").await;
        worker.commit("w1.txt");
        let second = worker.commit("clash.txt");
        commit_in_worktree(&worker.repo, "clash.txt");
        let pairs = worker_git_env(Some(&worker.hooks_dir));
        let out = worker_git(&worker.dir, &pairs, &["rebase", "-q", "main"]);
        assert!(!out.status.success(), "it must conflict: {out:?}");

        let evidence = worker.evidence().await;
        assert_eq!(evidence.head_commit, Some(worker.head()));
        assert_eq!(evidence.work_base_commit, None);
        let summary = evidence.worker_summary;
        assert!(summary.contains(&second), "{summary}");
    }

    /// Git lists only the commits a rebase rewrote. The parent of the first one is no
    /// new base when it is a commit of the worker, or when git cannot tell.
    #[tokio::test]
    async fn work_base_stays_when_a_rebase_keeps_the_workers_first_commit() {
        // Swaps the first two commits in the list of an interactive rebase.
        const SWAP: &str = "sequence.editor=f() { \
            sed -e '1{h;d;}' -e 2G \"$1\" > \"$1.new\" && mv \"$1.new\" \"$1\"; }; f";

        let worker = HookedWorktree::new("cli-base-stays").await;
        let first = worker.commit("w1.txt");
        let second = worker.commit("w2.txt");
        let rebase = |editor: &str, onto: &str| {
            let before = worker.head();
            worker.git(&["-c", editor, "rebase", "-q", "-i", "--autosquash", onto]);
            assert_ne!(worker.head(), before);
            assert_eq!(worker.recorded().1, worker.head());
            let range = format!("{}..HEAD", worker.baseline);
            let subjects = worker.git(&["log", "--reverse", "--format=%s", &range]);
            (subjects.replace('\n', " "), worker.recorded().0)
        };
        let base = worker.baseline.clone();

        std::fs::write(worker.dir.join("w2.txt"), "better").unwrap();
        worker.git(&["commit", "-q", "-a", &format!("--fixup={second}")]);
        let squashed = rebase("sequence.editor=:", &first);
        assert_eq!(squashed, ("w1.txt w2.txt".to_string(), base.clone()));

        worker.commit("w3.txt");
        let last_two = rebase(SWAP, &first);
        assert_eq!(last_two, ("w1.txt w3.txt w2.txt".to_string(), base.clone()));
        let first_two = rebase(SWAP, &base);
        assert_eq!(
            first_two,
            ("w3.txt w1.txt w2.txt".to_string(), base.clone())
        );

        let unknown = "1".repeat(40);
        std::fs::write(worker.hooks_dir.join("work_base"), &unknown).unwrap();
        assert_eq!(rebase(SWAP, &base).1, unknown);
    }

    /// The base follows the worker's first commit onto a newer main. It lies there too
    /// when main already has that commit, so that the rebase drops it.
    #[tokio::test]
    async fn work_base_moves_when_a_rebase_moves_or_drops_the_workers_first_commit() {
        for main_has_the_first in [false, true] {
            let worker = HookedWorktree::new("cli-base-moves").await;
            let first = worker.commit("w1.txt");
            let second = worker.commit("w2.txt");
            commit_in_worktree(&worker.repo, "other.txt");
            if main_has_the_first {
                worker_git_ok(&worker.repo, &[], &["cherry-pick", &first]);
            }
            let main = worker.git(&["rev-parse", "main"]);
            assert_ne!(main, worker.baseline);

            worker.git(&["rebase", "-q", "main"]);
            assert_ne!(worker.head(), second);
            let own = worker.git(&["rev-list", "--count", "main..HEAD"]);
            assert_eq!(own, if main_has_the_first { "1" } else { "2" });
            assert_eq!(worker.recorded(), (main, worker.head()));
        }
    }

    /// #508: the credential guard scans the worker's committed changes. A clean
    /// changeset passes; a committed `.env` (or secret content) is blocked with a
    /// reason naming the file. A removed file must not trip the fail-closed path.
    #[tokio::test]
    async fn scan_committed_changes_blocks_secrets_and_passes_clean() {
        let tmp = tempfile::TempDir::new().unwrap();
        let repo = tmp.path().join("proj");
        std::fs::create_dir(&repo).unwrap();
        let g = |args: &[&str]| {
            std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .output()
                .unwrap()
        };
        g(&["init", "-q"]);
        g(&["config", "user.email", "t@t.t"]);
        g(&["config", "user.name", "t"]);
        std::fs::write(repo.join("a.txt"), "one\n").unwrap();
        g(&["add", "."]);
        g(&["commit", "-q", "-m", "base"]);
        let baseline = String::from_utf8(g(&["rev-parse", "HEAD"]).stdout)
            .unwrap()
            .trim()
            .to_string();

        // Clean change → no block.
        std::fs::write(repo.join("a.txt"), "one\ntwo\n").unwrap();
        g(&["add", "."]);
        g(&["commit", "-q", "-m", "clean work"]);
        assert!(scan_committed_changes(&repo, &baseline).await.is_none());

        // Commit a dotenv file → blocked, message names the file.
        std::fs::write(repo.join(".env"), "API_KEY=Sup3rS3cretValue123\n").unwrap();
        g(&["add", "-f", ".env"]); // -f: repos often gitignore .env
        g(&["commit", "-q", "-m", "oops secret"]);
        let reason = scan_committed_changes(&repo, &baseline)
            .await
            .expect("committed .env must be blocked");
        assert!(reason.contains(".env"), "reason names the file: {reason}");
        assert!(reason.contains("credential guard"), "reason: {reason}");

        // Delete-after-commit bypass: the blob is gone at HEAD but remains in
        // the pushed chain, so scanning from the original baseline must block.
        g(&["rm", "-q", ".env"]);
        g(&["commit", "-q", "-m", "remove secret"]);
        let reason = scan_committed_changes(&repo, &baseline)
            .await
            .expect("deleted secret blob in the pushed chain must be blocked");
        assert!(reason.contains(".env"), "reason names the file: {reason}");

        // The deletion commit alone (new baseline) is clean.
        let after_del = String::from_utf8(g(&["rev-parse", "HEAD~1"]).stdout)
            .unwrap()
            .trim()
            .to_string();
        assert!(scan_committed_changes(&repo, &after_del).await.is_none());
    }

    /// #508: committed blob content is scanned even when a later commit leaves
    /// the working tree and net tree diff clean.
    #[tokio::test]
    async fn scan_committed_changes_blocks_secret_removed_from_working_tree() {
        let tmp = tempfile::TempDir::new().unwrap();
        let repo = tmp.path().join("proj");
        std::fs::create_dir(&repo).unwrap();
        let g = |args: &[&str]| {
            std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .output()
                .unwrap()
        };
        g(&["init", "-q"]);
        g(&["config", "user.email", "t@t.t"]);
        g(&["config", "user.name", "t"]);
        std::fs::write(repo.join("config.txt"), "clean\n").unwrap();
        g(&["add", "."]);
        g(&["commit", "-q", "-m", "base"]);
        let baseline = String::from_utf8(g(&["rev-parse", "HEAD"]).stdout)
            .unwrap()
            .trim()
            .to_string();

        std::fs::write(
            repo.join("config.txt"),
            "-----BEGIN RSA PRIVATE KEY-----\nsecret\n-----END RSA PRIVATE KEY-----\n",
        )
        .unwrap();
        g(&["add", "."]);
        g(&["commit", "-q", "-m", "commit secret"]);
        std::fs::write(repo.join("config.txt"), "clean\n").unwrap();
        g(&["add", "."]);
        g(&["commit", "-q", "-m", "clean working tree"]);

        let reason = scan_committed_changes(&repo, &baseline)
            .await
            .expect("historical committed secret blob must be blocked");
        assert!(
            reason.contains("config.txt"),
            "reason names the file: {reason}"
        );
    }

    /// AF1-AF4 fixture: a repo with `forms.py` holding a pre-existing
    /// expression assignment, and its baseline sha.
    fn af_repo() -> (tempfile::TempDir, std::path::PathBuf, String) {
        let tmp = tempfile::TempDir::new().unwrap();
        let repo = tmp.path().join("proj");
        std::fs::create_dir(&repo).unwrap();
        af_git(&repo, &["init", "-q"]);
        af_git(&repo, &["config", "user.email", "t@t.t"]);
        af_git(&repo, &["config", "user.name", "t"]);
        std::fs::write(
            repo.join("forms.py"),
            "def save(self):\n    password = self.cleaned_data[\"new_password1\"]\n",
        )
        .unwrap();
        af_git(&repo, &["add", "."]);
        af_git(&repo, &["commit", "-q", "-m", "base"]);
        let baseline = String::from_utf8(af_git(&repo, &["rev-parse", "HEAD"]).stdout)
            .unwrap()
            .trim()
            .to_string();
        (tmp, repo, baseline)
    }

    fn af_git(repo: &std::path::Path, args: &[&str]) -> std::process::Output {
        std::process::Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .output()
            .unwrap()
    }

    fn af_commit_append(repo: &std::path::Path, file: &str, text: &str) {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(repo.join(file))
            .unwrap();
        f.write_all(text.as_bytes()).unwrap();
        af_git(repo, &["add", "."]);
        af_git(repo, &["commit", "-q", "-m", "change"]);
    }

    #[tokio::test]
    async fn af_preexisting_assignment_line_is_not_flagged() {
        let (_tmp, repo, baseline) = af_repo();
        af_commit_append(&repo, "forms.py", "    return password\n");
        assert_eq!(
            scan_committed_changes_graded(&repo, &baseline).await,
            CredentialScan::Clean
        );
        assert!(scan_committed_changes(&repo, &baseline).await.is_none());
    }

    /// Merge `theirs` into HEAD, with `forms.py` resolved to `resolved`.
    fn af_merge(repo: &std::path::Path, resolved: &str) {
        af_git(
            repo,
            &["merge", "-q", "-s", "ours", "--no-commit", "theirs"],
        );
        std::fs::write(repo.join("forms.py"), resolved).unwrap();
        af_git(repo, &["add", "."]);
        af_git(repo, &["commit", "-q", "-m", "merge"]);
        let parents = af_git(repo, &["show", "-s", "--format=%P", "HEAD"]).stdout;
        let parents = String::from_utf8(parents).unwrap();
        assert_eq!(parents.split_whitespace().count(), 2, "{parents}");
    }

    /// What a worker types in while it resolves a merge is in no other commit.
    #[tokio::test]
    async fn af_lines_that_only_a_merge_adds_are_scanned() {
        let secret = "    password = \"kX9mQ2vLp7RzTn4Wb8Hc\"\n";
        for (resolved, is_clean) in [("    pass\n", true), (secret, false)] {
            let (_tmp, repo, baseline) = af_repo();
            af_git(&repo, &["checkout", "-q", "-b", "theirs"]);
            af_commit_append(&repo, "forms.py", "    a = 1\n");
            af_git(&repo, &["checkout", "-q", "-b", "ours", &baseline]);
            af_commit_append(&repo, "forms.py", "    b = 2\n");
            let ours = std::fs::read_to_string(repo.join("forms.py")).unwrap();
            af_merge(&repo, &format!("{ours}{resolved}"));

            let scan = scan_committed_changes_graded(&repo, &baseline).await;
            assert_eq!(scan == CredentialScan::Clean, is_clean, "{scan:?}");
            if let CredentialScan::Review(hits) = &scan {
                assert_eq!(hits.len(), 1, "{hits:?}");
                assert!(hits[0].contains("`forms.py` line 4"), "{hits:?}");
            }
        }
    }

    /// The other side of the merge had the line already, before the run began.
    #[tokio::test]
    async fn af_a_line_that_a_merge_brings_back_is_not_flagged() {
        let (_tmp, repo, _) = af_repo();
        let without = std::fs::read_to_string(repo.join("forms.py")).unwrap();
        af_commit_append(
            &repo,
            "forms.py",
            "    password = \"kX9mQ2vLp7RzTn4Wb8Hc\"\n",
        );
        let with = std::fs::read_to_string(repo.join("forms.py")).unwrap();
        let baseline = af_git(&repo, &["rev-parse", "HEAD"]).stdout;
        let baseline = String::from_utf8(baseline).unwrap().trim().to_string();
        af_git(&repo, &["checkout", "-q", "-b", "theirs"]);
        af_commit_append(&repo, "forms.py", "    a = 1\n");
        af_git(&repo, &["checkout", "-q", "-b", "ours", &baseline]);
        std::fs::write(repo.join("forms.py"), &without).unwrap();
        af_commit_append(&repo, "forms.py", "    b = 2\n");
        af_merge(&repo, &format!("{with}    b = 2\n"));

        assert_eq!(
            scan_committed_changes_graded(&repo, &baseline).await,
            CredentialScan::Clean
        );
    }

    #[tokio::test]
    async fn af_added_expression_assignment_is_clean() {
        let (_tmp, repo, baseline) = af_repo();
        af_commit_append(&repo, "forms.py", "    password = config.password_value\n");
        assert_eq!(
            scan_committed_changes_graded(&repo, &baseline).await,
            CredentialScan::Clean
        );
    }

    #[tokio::test]
    async fn af_added_literal_assignment_goes_to_review_naming_file_line_rule() {
        let (_tmp, repo, baseline) = af_repo();
        af_commit_append(
            &repo,
            "forms.py",
            "    password = \"kX9mQ2vLp7RzTn4Wb8Hc\"\n",
        );
        let CredentialScan::Review(hits) = scan_committed_changes_graded(&repo, &baseline).await
        else {
            panic!("assignment-only hit must go to review, not block");
        };
        assert_eq!(hits.len(), 1, "hits: {hits:?}");
        assert!(hits[0].contains("forms.py"), "names the file: {}", hits[0]);
        assert!(hits[0].contains("line 3"), "names the line: {}", hits[0]);
        assert!(hits[0].contains("ADDED"), "says added: {}", hits[0]);
        assert!(
            hits[0].contains("content_secret_assignment"),
            "names the rule: {}",
            hits[0]
        );
        assert!(
            !hits[0].contains("kX9mQ2vLp7RzTn4Wb8Hc"),
            "never echoes the value"
        );
        // The strict entry point still refuses, for callers that cannot route a note.
        assert!(scan_committed_changes(&repo, &baseline).await.is_some());
        // A review disposition carries the hits as a note; it is not terminal.
        let note = credential_scan_disposition(CredentialScan::Review(hits))
            .expect("review is not terminal")
            .expect("review carries a note");
        assert!(note.contains("forms.py") && note.contains("review needed"));
    }

    #[tokio::test]
    async fn af_pem_block_stays_blocked() {
        let (_tmp, repo, baseline) = af_repo();
        af_commit_append(
            &repo,
            "forms.py",
            "-----BEGIN RSA PRIVATE KEY-----\nabc\n-----END RSA PRIVATE KEY-----\n",
        );
        let scan = scan_committed_changes_graded(&repo, &baseline).await;
        assert!(matches!(scan, CredentialScan::Blocked(_)), "got {scan:?}");
        assert!(credential_scan_disposition(scan).is_err());
    }

    #[test]
    fn af_added_lines_tracks_new_file_line_numbers() {
        let diff = "diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1,0 +2,2 @@\n+a\n+b\n@@ -9 +11 @@\n-old\n+c\n";
        assert_eq!(added_lines(diff), vec![(2, "a"), (3, "b"), (11, "c")]);

        // Of a merge: one parent lacks SECRET, the other `b = 2`, both NEW.
        let merge = "diff --combined f\n--- a/f\n+++ b/f\n@@@ -3,1 -3,2 +3,3 @@@ def f()\n\
                     + SECRET\n -a = 1\n +b = 2\n++NEW\n";
        assert_eq!(added_lines(merge), vec![(5, "NEW")]);
    }

    /// Defect 2 (worktree isolation): with no git baseline the external engine
    /// must fail fast with a clear reason — never silently fall back to running
    /// the CLI in the user's project root.
    #[tokio::test]
    async fn external_cli_without_baseline_errors_clearly() {
        // Even a lazy SQLx pool needs a runtime; keep its storage isolated.
        let temp = tempfile::tempdir().unwrap();
        let engine = ExternalCliEngine {
            bin: "claude".to_string(),
            args: vec![PROMPT_TOKEN.to_string()],
            persona_override: None,
            session_manager: Arc::new(SessionManager::new(temp.path().to_path_buf())),
        };
        let task = GoalTask {
            start_permit: None,
            card_title: "t".to_string(),
            instructions: "do it".to_string(),
            working_dir: std::env::temp_dir(),
            baseline_commit: None,
            timeout: Duration::from_secs(10),
            output_tx: None,
            parent_session_id: None,
            goal_id: None,
            budget_task_id: None,
            billing_class: Some(crate::config::agent_identity::WorkerBillingClass::Subscription),
            provider: Some("anthropic".to_string()),
            model: None,
            cli_identity: Some("claude".to_string()),
            project_id: None,
            code_map: None,
        };
        match engine.spawn(task).await {
            Err(err) => assert!(
                err.contains("git"),
                "error must name the missing git baseline, got: {}",
                err
            ),
            Ok(_) => panic!("dispatch without a baseline must fail, not run in the project root"),
        }
    }

    #[test]
    fn cloud_synced_repo_places_goal_worktrees_on_local_disk() {
        let local_repo = Path::new("/Users/tester/Developer/my-app");
        assert!(!is_cloud_synced_path(local_repo));
        assert_eq!(
            goal_worktrees_dir(local_repo),
            PathBuf::from("/Users/tester/Developer/.permagent-goal-worktrees")
        );

        for cloud_repo in [
            Path::new("/Users/tester/Library/Mobile Documents/com~apple~CloudDocs/dev/app"),
            Path::new("/Users/tester/Library/CloudStorage/OneDrive/dev/app"),
            Path::new("/Users/tester/Documents/Documents - Mac mini/dev/grocery-saver"),
        ] {
            assert!(
                is_cloud_synced_path(cloud_repo),
                "expected cloud-synced detection for {}",
                cloud_repo.display()
            );
            let dir = goal_worktrees_dir(cloud_repo);
            assert!(
                dir.ends_with(GOAL_WORKTREES_DIR),
                "expected .permagent-goal-worktrees suffix, got {}",
                dir.display()
            );
            assert!(
                !is_cloud_synced_path(&dir),
                "offloaded worktree dir must be on local disk: {}",
                dir.display()
            );
        }
    }

    #[test]
    fn cloud_hydration_helpers_detect_evicted_git_packs_and_mmap_errors() {
        assert!(is_cloud_hydration_error(
            "fatal: mmap failed: Operation canceled"
        ));
        assert!(is_cloud_hydration_error(
            "error: dataless file cannot be read"
        ));
        assert!(!is_cloud_hydration_error("fatal: invalid reference: nope"));

        let tmp = tempfile::tempdir().unwrap();
        let pack_dir = tmp.path().join(".git").join("objects").join("pack");
        std::fs::create_dir_all(&pack_dir).unwrap();
        std::fs::write(pack_dir.join("pack-real.pack"), b"non-empty-local-data").unwrap();
        assert!(find_cloud_evicted_git_entries(tmp.path()).is_empty());

        let stub = pack_dir.join(".pack-abc123.pack.icloud");
        std::fs::write(&stub, b"stub").unwrap();
        let evicted = find_cloud_evicted_git_entries(tmp.path());
        assert_eq!(evicted, vec![stub]);
    }

    /// Defect 2: the engine runs the CLI in an isolated worktree off the
    /// baseline, not in the project root. Asserts `create_goal_worktree` checks
    /// out the baseline into `.permagent-goal-worktrees/<run_id>` distinct from
    /// the repo, and that the worktree is what gets used as `working_dir`.
    #[tokio::test]
    async fn create_goal_worktree_uses_isolated_path_off_baseline() {
        let tmp = tempfile::TempDir::new().unwrap();
        let repo = tmp.path().join("proj");
        std::fs::create_dir(&repo).unwrap();

        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .output()
                .unwrap()
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "t@t.t"]);
        git(&["config", "user.name", "t"]);
        std::fs::write(repo.join("README.md"), "hi").unwrap();
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "base"]);
        let head = String::from_utf8(git(&["rev-parse", "HEAD"]).stdout)
            .unwrap()
            .trim()
            .to_string();

        let run_id = "cli-test-run";
        let worktree = create_goal_worktree(&repo, &head, run_id).await.unwrap();

        assert_ne!(worktree, repo, "worktree must not be the project root");
        assert!(worktree.ends_with(format!(".permagent-goal-worktrees/{}", run_id)));
        assert!(
            worktree.join("README.md").exists(),
            "worktree must be checked out at the baseline commit"
        );
    }

    /// The native prepare (exact input head, nothing dirty) runs on the fresh
    /// worktree in both engines, before the environment bootstrap can leave
    /// its byproducts there (an egg-info, a `_version.py`, a lockfile; see
    /// `worktree_env::bootstrap_window`). A source guard, as
    /// `a_scheduled_run_opens_its_own_budget_task` is: a real bootstrap runs
    /// installs this test build disables. The check itself stays as strict
    /// (`goal_candidates_tests::bootstrap_byproducts_refuse_a_late_prepare_only`).
    #[test]
    fn both_engines_prepare_the_native_attempt_before_bootstrapping() {
        let src = include_str!("goal_engine.rs");
        for engine in [
            "impl InternalSubagentEngine {\n    async fn prepare_into(",
            "impl ExternalCliEngine {\n    async fn prepare_into(",
        ] {
            let at = src.find(engine).expect("the engine's prepare is here");
            let body = src
                .get(at + engine.len()..)
                .expect("find returns a char boundary");
            let end = body.find("\n    }\n").unwrap_or(body.len());
            let body = body.get(..end).expect("find returns a char boundary");
            let prepared = body
                .find(".prepare_worker(")
                .expect("the native prepare runs in this function");
            let bootstrapped = body
                .find("bootstrap_worktree(")
                .expect("the bootstrap runs in this function");
            assert!(
                prepared < bootstrapped,
                "{engine}: prepare_worker must run before bootstrap_worktree"
            );
        }
    }

    /// R62d (A61 Miss 5): a goal worktree ignores regenerated bytecode and
    /// build caches, so neither the teardown checkpoint's `git add -A` nor a
    /// worker's own can commit them — via the exclude file git actually reads
    /// for a linked worktree (the common dir's, never
    /// `.git/worktrees/<id>/info/exclude`). A repo that tracks a `target/`
    /// keeps it visible. Idempotent across repeated worktree creation.
    #[tokio::test]
    async fn create_goal_worktree_excludes_regenerated_artefacts() {
        let tmp = tempfile::TempDir::new().unwrap();
        let repo = tmp.path().join("proj");
        std::fs::create_dir(&repo).unwrap();
        let git = |dir: &Path, args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(args)
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).to_string()
        };
        git(&repo, &["init", "-q"]);
        git(&repo, &["config", "user.email", "t@t.t"]);
        git(&repo, &["config", "user.name", "t"]);
        git(&repo, &["config", "commit.gpgsign", "false"]);
        std::fs::write(repo.join("pricing.py"), "x = 1\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "base"]);
        let head = git(&repo, &["rev-parse", "HEAD"]).trim().to_string();

        let worktree = create_goal_worktree(&repo, &head, "r62d-excludes")
            .await
            .unwrap();
        for (path, body) in [
            ("__pycache__/pricing.cpython-314.pyc", "bytecode"),
            ("pkg/__pycache__/mod.cpython-39.pyc", "bytecode"),
            ("stray.pyc", "bytecode"),
            (".pytest_cache/v/cache/lastfailed", "{}"),
            ("node_modules/.cache/babel/x.json", "{}"),
            ("target/debug/app", "binary"),
        ] {
            let full = worktree.join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, body).unwrap();
        }
        assert_eq!(
            git(&worktree, &["status", "--porcelain"]).trim(),
            "",
            "regenerated artefacts must not read as work in a goal worktree"
        );
        std::fs::write(worktree.join("inventory.py"), "y = 2\n").unwrap();
        assert_eq!(
            git(&worktree, &["status", "--porcelain"]).trim(),
            "?? inventory.py",
            "real new files are still visible"
        );

        // Idempotent: a second worktree adds no duplicate lines.
        create_goal_worktree(&repo, &head, "r62d-excludes-2")
            .await
            .unwrap();
        let exclude = std::fs::read_to_string(repo.join(".git/info/exclude")).unwrap();
        assert_eq!(
            exclude
                .lines()
                .filter(|l| l.trim() == "__pycache__/")
                .count(),
            1,
            "{exclude}"
        );

        // A repository that tracks a target/ directory keeps its own rules.
        let tracked = tmp.path().join("tracked");
        std::fs::create_dir(&tracked).unwrap();
        git(&tracked, &["init", "-q"]);
        git(&tracked, &["config", "user.email", "t@t.t"]);
        git(&tracked, &["config", "user.name", "t"]);
        git(&tracked, &["config", "commit.gpgsign", "false"]);
        std::fs::create_dir_all(tracked.join("target")).unwrap();
        std::fs::write(tracked.join("target/keep.txt"), "kept").unwrap();
        git(&tracked, &["add", "."]);
        git(&tracked, &["commit", "-q", "-m", "base"]);
        let tracked_head = git(&tracked, &["rev-parse", "HEAD"]).trim().to_string();
        let tracked_wt = create_goal_worktree(&tracked, &tracked_head, "r62d-target")
            .await
            .unwrap();
        std::fs::write(tracked_wt.join("target/new.txt"), "new").unwrap();
        assert_eq!(
            git(&tracked_wt, &["status", "--porcelain"]).trim(),
            "?? target/new.txt"
        );
    }

    #[test]
    fn is_generated_artefact_path_matches_the_exclude_set_only() {
        for path in [
            "__pycache__/inventory.cpython-314.pyc",
            "pkg/__pycache__/x.pyc",
            "stray.pyc",
            ".pytest_cache/v/cache/nodeids",
            "web/node_modules/.cache/babel/x.json",
            "\"__pycache__/odd name.pyc\"",
        ] {
            assert!(is_generated_artefact_path(path), "{path}");
        }
        for path in [
            "inventory.py",
            "target/debug/app",
            "node_modules/left-pad/index.js",
            "docs/pycache.md",
            "src/cache/mod.rs",
        ] {
            assert!(!is_generated_artefact_path(path), "{path}");
        }
    }

    // ── #504 worktree reaper ────────────────────────────────────────────────

    /// `git` in `dir`, without the machine's own config like [`worker_git`].
    fn git(dir: &Path, args: &[&str]) -> std::process::Output {
        worker_git(dir, &[], args)
    }

    /// `git` in `dir` as the worker's processes run it: with `pairs`
    /// ([`worker_git_env`]) in the env, exactly as dispatch sets them. The
    /// machine's own config stays out, it could name a `core.hooksPath` itself.
    fn worker_git(dir: &Path, pairs: &[(String, String)], args: &[&str]) -> std::process::Output {
        let mut cmd = std::process::Command::new("git");
        cmd.arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_COUNT", pairs.len().to_string());
        for (i, (k, v)) in pairs.iter().enumerate() {
            cmd.env(format!("GIT_CONFIG_KEY_{i}"), k)
                .env(format!("GIT_CONFIG_VALUE_{i}"), v);
        }
        cmd.output().unwrap()
    }

    /// [`worker_git`] for a command that must succeed. Returns its trimmed output.
    fn worker_git_ok(dir: &Path, pairs: &[(String, String)], args: &[&str]) -> String {
        let out = worker_git(dir, pairs, args);
        assert!(out.status.success(), "git {args:?} failed: {out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    /// Init a repo at `<tmp>/proj` with an `origin` bare remote and one baseline
    /// commit pushed to `origin/main`, so a worktree checked out at the baseline
    /// counts as "pushed". Returns the baseline short-resolvable SHA.
    fn init_repo_with_remote(tmp: &Path) -> (PathBuf, String) {
        let origin = tmp.join("origin.git");
        git(tmp, &["init", "-q", "--bare", "origin.git"]);
        let repo = tmp.join("proj");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        git(&repo, &["config", "user.email", "t@t.t"]);
        git(&repo, &["config", "user.name", "t"]);
        // The code under test reads the machine's config. Whatever that says about
        // signing, ignored files and hooks, this repository says it for itself.
        let own_hooks = repo.join(".git").join("hooks");
        git(&repo, &["config", "commit.gpgsign", "false"]);
        git(&repo, &["config", "core.excludesFile", "/dev/null"]);
        git(
            &repo,
            &["config", "core.hooksPath", own_hooks.to_str().unwrap()],
        );
        std::fs::write(repo.join("README.md"), "hi").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "base"]);
        git(&repo, &["branch", "-M", "main"]);
        git(
            &repo,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        git(&repo, &["push", "-q", "-u", "origin", "main"]);
        git(&repo, &["fetch", "-q", "origin"]);
        let head = String::from_utf8(git(&repo, &["rev-parse", "HEAD"]).stdout)
            .unwrap()
            .trim()
            .to_string();
        (repo, head)
    }

    /// Add an unpushed commit inside a worktree (it shares the repo's user
    /// config, so no per-worktree git config is needed).
    fn commit_in_worktree(wt: &Path, file: &str) {
        std::fs::write(wt.join(file), "work").unwrap();
        git(wt, &["add", "."]);
        git(wt, &["commit", "-q", "-m", "work"]);
    }

    #[tokio::test]
    async fn resolve_internal_isolation_requires_baseline_without_creating_worktree() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("project");
        std::fs::create_dir(&repo).unwrap();

        let error = resolve_internal_isolation(&repo, None, "internal-no-baseline")
            .await
            .unwrap_err();

        assert!(error.contains("requires a git baseline commit"));
        assert!(!tmp.path().join(GOAL_WORKTREES_DIR).exists());
    }

    #[tokio::test]
    async fn resolve_internal_isolation_rejects_nonexistent_baseline() {
        let tmp = tempfile::tempdir().unwrap();
        let (repo, _) = init_repo_with_remote(tmp.path());

        let result = resolve_internal_isolation(
            &repo,
            Some("0000000000000000000000000000000000000000"),
            "internal-bogus-baseline",
        )
        .await;

        assert!(result.is_err());
    }

    #[tokio::test]
    async fn resolve_internal_isolation_uses_goal_worktree_path() {
        let tmp = tempfile::tempdir().unwrap();
        let (repo, baseline) = init_repo_with_remote(tmp.path());
        let run_id = "internal-valid-baseline";

        let (worktree, resolved_baseline) =
            resolve_internal_isolation(&repo, Some(&baseline), run_id)
                .await
                .unwrap();

        assert_eq!(worktree, tmp.path().join(GOAL_WORKTREES_DIR).join(run_id));
        assert_eq!(resolved_baseline, baseline);
    }

    // ── Lane Y3: internal worker isolation repair ────────────────────────────
    //
    // Lane Y2's kept scratch (glm47-merge-row-2048-*, glm47-defaults-rs-*)
    // showed the in-process worker's commit landing directly on the PRIMARY
    // checkout's branch while the goal worktree branch (`goal/<session>`)
    // never advanced, and `dispatch_evidence` (which scans the worktree)
    // reporting `files_changed:0` despite the real diff. Root cause:
    // `InternalSubagentEngine::spawn` created the child session with
    // `task.working_dir` (the PRIMARY checkout) and never repointed it once
    // `resolve_internal_isolation` produced the real worktree — so
    // `ToolCallContext::working_dir` (`agent.rs::dispatch_tool_call`,
    // `session.working_dir.clone()`) and the write jail's containment root
    // (`security/write_jail.rs`) both silently kept using the primary tree.

    /// Direct test of the repair: repointing a session already created at one
    /// directory to a different (worktree) directory persists, and every
    /// later `get_session` sees the worktree — not the directory the session
    /// was originally created with.
    #[tokio::test]
    async fn point_session_at_worktree_repoints_the_session_row() {
        let tmp = tempfile::tempdir().unwrap();
        let primary = tmp.path().join("primary-checkout");
        let worktree = tmp.path().join("worktree");
        std::fs::create_dir_all(&primary).unwrap();
        std::fs::create_dir_all(&worktree).unwrap();
        let manager = SessionManager::new(tmp.path().join("sessions"));

        let session = manager
            .create_session_with_parent(
                None,
                primary.clone(),
                "goal session".to_string(),
                SessionType::SubAgent,
                GooseMode::Auto,
            )
            .await
            .unwrap();
        assert_eq!(
            session.working_dir, primary,
            "precondition: the session is born pointed at the primary checkout \
             (the branch name `goal/<session_id>` can only be minted once the \
             session id exists, so isolation is always resolved after creation)"
        );

        point_session_at_worktree(&manager, &session.id, &worktree)
            .await
            .unwrap();

        let reloaded = manager.get_session(&session.id, false).await.unwrap();
        assert_eq!(
            reloaded.working_dir, worktree,
            "the session's persisted working_dir must be the worktree, not the \
             primary checkout it was created with"
        );
    }

    /// A stub whose registry name is deliberately unregistered, so
    /// `providers::create` in `InternalSubagentEngine::spawn` fails fast
    /// (a synchronous registry lookup — no network) right after isolation is
    /// resolved. This lets the test exercise the REAL production `spawn`
    /// path (not a fake engine) up through the worktree repoint without
    /// running an actual agent loop.
    #[derive(Clone)]
    struct UnregisteredProvider {
        model_config: crate::model::ModelConfig,
    }

    #[async_trait]
    impl Provider for UnregisteredProvider {
        fn get_name(&self) -> &str {
            "y3-test-unregistered-provider"
        }

        fn get_model_config(&self) -> crate::model::ModelConfig {
            self.model_config.clone()
        }

        async fn stream(
            &self,
            _model_config: &crate::model::ModelConfig,
            _session_id: &str,
            _system: &str,
            _messages: &[crate::conversation::message::Message],
            _tools: &[rmcp::model::Tool],
        ) -> Result<crate::providers::base::MessageStream, crate::providers::errors::ProviderError>
        {
            unreachable!("the test provider is never registered, so stream() must never run")
        }
    }

    fn internal_worker_task(root: &Path, baseline: &str) -> GoalTask {
        GoalTask {
            start_permit: None,
            card_title: "y3 isolation repair".to_string(),
            instructions: "do not actually run".to_string(),
            working_dir: root.to_path_buf(),
            baseline_commit: Some(baseline.to_string()),
            timeout: Duration::from_secs(30),
            output_tx: None,
            parent_session_id: None,
            goal_id: Some("goal-y3".to_string()),
            budget_task_id: Some("task-y3".to_string()),
            billing_class: None,
            provider: None,
            model: None,
            cli_identity: None,
            project_id: None,
            code_map: None,
        }
    }

    /// The map section every goal dispatch appends is built from the worktree
    /// the engine hands it, with no Brain in the process: a worktree with
    /// source gets the instruction line and the map; one with none gets the
    /// explicit one-line "no map" reason. A task without a request gets
    /// nothing (non-goal callers are unchanged).
    #[tokio::test]
    async fn worktree_code_map_section_is_built_from_the_worktree() {
        let worktree = tempfile::tempdir().unwrap();
        std::fs::write(
            worktree.path().join("ledger_wt.rs"),
            "pub fn settle_ledger_wt(x: i64) -> i64 { x }\n",
        )
        .unwrap();
        let mut task = internal_worker_task(worktree.path(), "unused");
        assert_eq!(worktree_code_map_section(&task, worktree.path()).await, "");

        task.code_map = Some(WorkerMapRequest {
            project_id: "p-wt".to_string(),
            goal_text: "Make settle_ledger_wt reject negative amounts".to_string(),
            ..Default::default()
        });
        let section = worktree_code_map_section(&task, worktree.path()).await;
        assert!(
            section.starts_with("\n\nCodebase map, built at dispatch"),
            "{section}"
        );
        assert!(
            section.contains("ledger_wt.rs — defines `settle_ledger_wt`"),
            "{section}"
        );

        let empty = tempfile::tempdir().unwrap();
        let none = worktree_code_map_section(&task, empty.path()).await;
        assert!(
            none.starts_with("\n\nCodebase map: none for this dispatch"),
            "{none}"
        );
    }

    /// The end-to-end defect: `InternalSubagentEngine::spawn`, run for real,
    /// must leave the child session's `working_dir` at the resolved goal
    /// worktree — never at `task.working_dir` (the primary checkout) — even
    /// though session creation necessarily precedes worktree resolution.
    /// Before the fix this failed: the session stayed pointed at `repo`
    /// through to the (later, unrelated) provider-creation error. Since D2
    /// that failed prepare also cleans up after itself, so the test now
    /// asserts the cleanup rather than a surviving session.
    #[tokio::test]
    async fn internal_subagent_engine_points_child_session_at_worktree_not_primary_checkout() {
        let tmp = tempfile::tempdir().unwrap();
        let (repo, baseline) = init_repo_with_remote(tmp.path());
        let manager = Arc::new(SessionManager::new(tmp.path().join("sessions")));

        let engine = InternalSubagentEngine {
            passive_advisory: false,
            session_manager: manager.clone(),
            provider: Arc::new(UnregisteredProvider {
                model_config: crate::model::ModelConfig::new("y3-test-model").unwrap(),
            }),
            extensions: Vec::new(),
            persona_override: None,
            role: None,
            // The stop this test leans on is provider creation, which is
            // reached only through the role-model branch now: with no override
            // the worker reuses the session's own live provider rather than
            // rebuilding it from its name. The subject here is the child
            // session's working_dir, so the override just keeps the same
            // early, unrelated failure the test was written around.
            model_override: Some(crate::cost_router::RoleModel {
                provider: "y3-unregistered-provider".to_string(),
                model: "y3-test-model".to_string(),
            }),
            applied_route_generation: None,
            applied_route_receipt: None,
            compact_worker_profile: false,
            lean_worker_profile: false,
            temperature: None,
            dispatch_start_signal: None,
        };

        let error = match engine.spawn(internal_worker_task(&repo, &baseline)).await {
            Err(error) => error,
            Ok(_) => panic!("provider creation must fail fast for an unregistered provider name"),
        };
        assert!(
            error.contains("Unknown provider"),
            "the failure must come from provider creation, not something earlier: {error}"
        );

        // D2 (2026-10-19): a prepare that fails after the worktree exists now
        // releases everything it created — the worktree, its goal/<id> branch
        // and the empty worker session — and says so in the error. The session
        // row's repointing at the worktree is covered directly by
        // `point_session_at_worktree_repoints_the_session_row`.
        assert!(
            error.contains("worktree removed"),
            "the failed prepare must report its cleanup: {error}"
        );
        let sessions = manager
            .list_sessions_by_types(&[SessionType::SubAgent])
            .await
            .expect("list subagent sessions");
        assert_eq!(
            sessions.len(),
            0,
            "a failed prepare must not leave a worker session behind"
        );
        let worktrees = tmp.path().join(GOAL_WORKTREES_DIR);
        let leftover: Vec<std::path::PathBuf> = std::fs::read_dir(&worktrees)
            .map(|d| d.flatten().map(|e| e.path()).collect())
            .unwrap_or_default();
        assert!(
            leftover.is_empty(),
            "a failed prepare must remove the worktree it created: {leftover:?}"
        );
        let branches = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args([
                "for-each-ref",
                "--format=%(refname:short)",
                "refs/heads/goal/",
            ])
            .output()
            .unwrap();
        let branches = String::from_utf8_lossy(&branches.stdout);
        assert!(
            branches.trim().is_empty(),
            "a failed prepare must delete its goal branch: {branches}"
        );
    }

    #[tokio::test]
    #[serial_test::serial(routing_env, receipts_global_registry)]
    async fn applied_route_generation_change_at_start_gate_refuses_before_request() {
        let _routing_guard = crate::cost_router::derived::RoutingCacheTestGuard::new();
        let tmp = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let inference_requests = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let show_requests = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        #[derive(Clone)]
        struct RequestCounters {
            inference: Arc<std::sync::atomic::AtomicUsize>,
            show: Arc<std::sync::atomic::AtomicUsize>,
        }
        async fn fake_show(
            axum::extract::State(counters): axum::extract::State<RequestCounters>,
        ) -> axum::Json<serde_json::Value> {
            counters
                .show
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            axum::Json(serde_json::json!({
                "parameters": "num_ctx 32768",
                "model_info": {"general.context_length": 32768}
            }))
        }
        async fn fake_inference(
            axum::extract::State(counters): axum::extract::State<RequestCounters>,
        ) -> axum::http::StatusCode {
            counters
                .inference
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            axum::http::StatusCode::INTERNAL_SERVER_ERROR
        }
        let app = axum::Router::new()
            .route("/api/show", axum::routing::post(fake_show))
            // Ollama may use its native endpoint or OpenAI-compatible endpoint
            // depending on the served window. Count both, plus any future
            // non-show endpoint, so a route change cannot evade the assertion.
            .route("/api/chat", axum::routing::any(fake_inference))
            .route("/v1/chat/completions", axum::routing::any(fake_inference))
            .fallback(axum::routing::any(fake_inference))
            .with_state(RequestCounters {
                inference: Arc::clone(&inference_requests),
                show: Arc::clone(&show_requests),
            });
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let ollama_host = format!("http://{address}");
        let _env = env_lock::lock_env([
            ("PERMAGENT_PATH_ROOT", Some(tmp.path().to_str().unwrap())),
            ("OLLAMA_HOST", Some(ollama_host.as_str())),
            // Keep the positive control deterministic if the test process
            // inherited context settings. The fake Modelfile is the only
            // source of its expected 32768-token served window.
            ("GOOSE_INPUT_LIMIT", None::<&str>),
            ("GOOSE_CONTEXT_LIMIT", None::<&str>),
            ("OLLAMA_CONTEXT_LENGTH", None::<&str>),
            ("OLLAMA_MAX_NUM_CTX", None::<&str>),
            ("OLLAMA_HOST_MEMORY_GB", None::<&str>),
        ]);
        // Positive control: ask an Ollama provider for its known context window
        // and prove that its `/api/show` call reaches this ephemeral server.
        // If OLLAMA_HOST stops being honored, this fails before the generation
        // guard test could give false confidence about the mock's isolation.
        let probe_model = crate::model::ModelConfig::new("qwen3").unwrap();
        let probe_provider =
            crate::providers::ollama::OllamaProvider::from_env(probe_model.clone())
                .await
                .unwrap();
        assert_eq!(
            probe_provider.request_context_window(&probe_model).await,
            Some(32768)
        );
        assert_eq!(
            show_requests.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the positive control must use the local fake Ollama server"
        );
        let (repo, baseline) = init_repo_with_remote(tmp.path());
        let manager = Arc::new(SessionManager::new(tmp.path().join("sessions")));
        let start_signal = CancellationToken::new();
        let generation = crate::cost_router::inventory::decision_generation();
        let engine = InternalSubagentEngine {
            passive_advisory: false,
            session_manager: manager,
            provider: Arc::new(UnregisteredProvider {
                model_config: crate::model::ModelConfig::new("y3-test-model").unwrap(),
            }),
            extensions: Vec::new(),
            persona_override: None,
            role: Some(crate::cost_router::WorkflowRole::Edit),
            model_override: Some(crate::cost_router::RoleModel {
                provider: "ollama".into(),
                model: "qwen3".into(),
            }),
            applied_route_generation: Some(generation),
            applied_route_receipt: Some(
                crate::cost_router::laya_routing::applied_route_guard_test_receipt(),
            ),
            compact_worker_profile: true,
            lean_worker_profile: false,
            temperature: None,
            dispatch_start_signal: Some(start_signal.clone()),
        };

        let work = engine
            .spawn(internal_worker_task(&repo, &baseline))
            .await
            .unwrap();
        assert!(
            !work.join.is_finished(),
            "worker must remain behind the existing dispatch-start gate"
        );
        crate::cost_router::inventory::mark_stale();
        start_signal.cancel();
        let outcome = tokio::time::timeout(Duration::from_secs(5), work.join)
            .await
            .expect("the gated worker must settle promptly after release")
            .unwrap();
        assert!(matches!(
            outcome,
            GoalOutcome::Failed(ref reason)
                if reason.contains("no request was sent")
                    && reason.contains("retry with a fresh route")
        ));
        assert_eq!(
            inference_requests.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "no Ollama inference endpoint may receive a request"
        );
        assert_eq!(
            show_requests.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the blocked worker must not reach Ollama's request-preparation path"
        );

        let receipt_text = std::fs::read_to_string(crate::config::paths::Paths::in_state_dir(
            crate::cost_router::laya_routing::LAYA_ROUTING_LOG_FILE,
        ))
        .unwrap();
        let receipt: serde_json::Value =
            serde_json::from_str(receipt_text.lines().last().unwrap()).unwrap();
        assert_eq!(receipt["status"], "refused_before_send", "{receipt}");
        assert_eq!(receipt["applied_route"]["provider"], "ollama", "{receipt}");
        assert_eq!(
            receipt["counterfactual_route"]["provider"], "scripted-dag-local",
            "{receipt}"
        );
        assert!(receipt["fallback_provenance"]
            .as_str()
            .unwrap()
            .contains("fallback was not dispatched"));
        server.abort();
    }

    // ── Harness loop, Lane V (V3): headless Auto git-baseline fallback ──────

    /// A non-git temp dir (with a real file in it, the shape a copied-in eval
    /// task workspace actually has) gets a real baseline commit, and
    /// `resolve_internal_isolation` — completely unmodified by this lane —
    /// then proceeds instead of refusing, exactly matching the "temp dir
    /// without .git → dispatch proceeds and the baseline commit exists"
    /// contract.
    #[tokio::test]
    async fn ensure_headless_git_baseline_initialises_a_missing_repo_and_dispatch_then_proceeds() {
        let tmp = tempfile::tempdir().unwrap();
        let workspace = tmp.path().join("workspace");
        std::fs::create_dir(&workspace).unwrap();
        std::fs::write(workspace.join("fixture.txt"), "eval fixture content").unwrap();
        assert!(
            !workspace.join(".git").exists(),
            "precondition: this must start as a genuinely non-git directory"
        );

        let head = ensure_headless_git_baseline(&workspace, "roadmap-123")
            .await
            .expect("a fresh non-git directory must get a real baseline commit");
        assert!(!head.is_empty());
        assert!(workspace.join(".git").is_dir());

        let log = git_text(&workspace, &["log", "-1", "--format=%s"]).await;
        assert_eq!(
            log, "permagent: baseline before roadmap roadmap-123",
            "the baseline commit message must name the roadmap it precedes"
        );
        let head_from_git = git_text(&workspace, &["rev-parse", "HEAD"]).await;
        assert_eq!(head_from_git, head);

        // The exact defect this closes: `resolve_internal_isolation` refused
        // outright with no baseline; with the freshly-created one, it now
        // proceeds and creates the isolated worktree.
        let (worktree, resolved_baseline) =
            resolve_internal_isolation(&workspace, Some(&head), "v3-after-init")
                .await
                .expect("dispatch must proceed once the baseline commit exists");
        assert_eq!(resolved_baseline, head);
        assert!(worktree.is_dir());
    }

    /// Already a git repo (any baseline state) — never double-init, never
    /// touch it. `resolve_internal_isolation`'s own (unmodified) tests above
    /// already pin the "no policy at all → still refuses with the same
    /// message" half of this lane's contract, since this function is never
    /// called on that path.
    #[tokio::test]
    async fn ensure_headless_git_baseline_is_a_no_op_on_an_existing_repo() {
        let tmp = tempfile::tempdir().unwrap();
        let (repo, baseline) = init_repo_with_remote(tmp.path());

        let result = ensure_headless_git_baseline(&repo, "roadmap-should-not-run").await;
        assert!(
            result.is_none(),
            "an existing repo must never be re-initialised or re-committed"
        );
        let head = git_text(&repo, &["rev-parse", "HEAD"]).await;
        assert_eq!(
            head, baseline,
            "HEAD must be untouched — no extra baseline commit added"
        );
    }

    // ── #522 push-ownership inversion ───────────────────────────────────────

    /// The env composer always blocks the worker's push and adds hooks when
    /// available — for the worktree's git dir alone, whatever its path holds.
    #[test]
    fn worker_git_env_always_blocks_push() {
        let no_hooks = worker_git_env(None);
        assert_eq!(
            no_hooks,
            vec![(
                "remote.origin.pushurl".to_string(),
                PUSH_BLOCK_SENTINEL.to_string()
            )]
        );

        let dir = PathBuf::from("/a [b] *?/p.git/worktrees/r").join("hooks");
        let with_hooks = worker_git_env(Some(&dir));
        assert_eq!(with_hooks.len(), 2);
        assert_eq!(with_hooks[0].1, PUSH_BLOCK_SENTINEL);
        assert_eq!(
            with_hooks[1],
            (
                r"includeIf.gitdir:/a \[b\] \*\?/p.git/worktrees/r.path".to_string(),
                dir.join("gitconfig").to_string_lossy().into_owned()
            )
        );
    }

    /// A worker-side `git push` under the injected env fails deterministically
    /// — the sentinel is not a real protocol, so the push can never reach the
    /// remote regardless of what the worker's model decides to do.
    #[tokio::test]
    async fn sentinel_env_blocks_worker_push() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, baseline) = init_repo_with_remote(tmp.path());
        let wt = create_goal_worktree(&repo, &baseline, "cli-pushblock")
            .await
            .unwrap();
        commit_in_worktree(&wt, "work.txt");

        let hooks_dir = install_work_base_hooks(&wt).await.expect("hooks install");
        for pairs in [worker_git_env(None), worker_git_env(Some(&hooks_dir))] {
            let out = worker_git(&wt, &pairs, &["push", "origin", "HEAD:main"]);
            assert!(!out.status.success(), "worker push must be refused");
            // Refused by the sentinel, not by config that git cannot read.
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(stderr.contains("permagent-credential-guard"), "{stderr}");
        }

        // And nothing reached origin.
        let remote_tip =
            String::from_utf8(git(&repo, &["ls-remote", "origin", "refs/heads/main"]).stdout)
                .unwrap();
        assert!(
            remote_tip.starts_with(&baseline),
            "origin/main must still be at the baseline"
        );
    }

    /// The run's own goal branch is the only accepted name; a detached HEAD
    /// resolves to it, and anything else — main, another run's goal branch —
    /// is refused with the run id named so the log identifies the run.
    #[test]
    fn resolve_push_branch_only_accepts_the_runs_goal_branch() {
        let run_id = "cli-resolve-push";
        let expected = goal_branch_name(run_id);
        assert_eq!(resolve_push_branch(run_id, &expected), Ok(expected.clone()));
        assert_eq!(resolve_push_branch(run_id, ""), Ok(expected));

        let main_error = resolve_push_branch(run_id, "main").unwrap_err();
        assert!(main_error.contains(run_id));
        assert!(main_error.contains("`main`"));
        assert!(resolve_push_branch(run_id, "goal/another-run").is_err());
    }

    /// Every branch and tag on `origin`, one `<sha>\t<ref>` line each.
    fn origin_refs(repo: &Path) -> String {
        String::from_utf8(git(repo, &["ls-remote", "--heads", "--tags", "origin"]).stdout).unwrap()
    }

    /// `file` is committed on the run's local goal branch, and `origin` holds
    /// main at `published` and nothing else.
    fn assert_work_stayed_local(repo: &Path, published: &str, run_id: &str, file: &str) {
        let committed = format!("{}:{file}", goal_branch_name(run_id));
        assert!(
            git(repo, &["show", &committed]).status.success(),
            "{committed} must be in the project's own repository"
        );
        assert_eq!(
            origin_refs(repo),
            format!("{published}\trefs/heads/main\n"),
            "nothing of {run_id} may reach origin"
        );
    }

    /// A security-fix worktree carries the no-push marker: the completion path
    /// leaves its commits local even where publishing is switched on, so the
    /// fix is never published before the tap.
    #[tokio::test]
    async fn push_clean_work_never_publishes_a_security_fix_worktree() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, baseline) = init_repo_with_remote(tmp.path());
        let wt = create_goal_worktree(&repo, &baseline, "secfix-nopush")
            .await
            .unwrap();
        mark_no_push(&wt).await.unwrap();
        commit_in_worktree(&wt, "fix.txt");
        scan_and_push(true, &wt, &baseline).await;
        assert_work_stayed_local(&repo, &baseline, "secfix-nopush", "fix.txt");
    }

    /// Publishing is off unless the user turned it on, and
    /// `PERMAGENT_NO_PUSH` wins over the switch.
    #[test]
    fn goal_push_is_off_unless_the_user_turned_it_on() {
        let auto_push = |value: &'static str| {
            goal_push_enabled_with(move |k| {
                (k == "PERMAGENT_GOAL_AUTO_PUSH").then(|| value.to_string())
            })
        };
        assert!(!goal_push_enabled_with(|_| None));
        for on in ["1", "true", "yes", "on", " TRUE "] {
            assert!(auto_push(on), "{on:?} turns publishing on");
        }
        for off in ["", "0", "false", "no", "off", "2", "maybe"] {
            assert!(!auto_push(off), "{off:?} does not turn publishing on");
        }
        assert!(!goal_push_enabled_with(|_| Some("1".to_string())));
    }

    /// Switched off, the work stays on the goal branch. Switched on, exactly
    /// the worker's commits arrive on that branch on `origin` — NEVER on main;
    /// with no commits it is a no-op.
    #[tokio::test]
    async fn push_clean_work_publishes_commits_to_goal_branch_not_main() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, baseline) = init_repo_with_remote(tmp.path());
        let run_id = "cli-permagent-push";
        let wt = create_goal_worktree(&repo, &baseline, run_id)
            .await
            .unwrap();
        let untouched = origin_refs(&repo);

        // No commits: no-op, origin untouched.
        scan_and_push(true, &wt, &baseline).await;
        assert_eq!(
            origin_refs(&repo),
            untouched,
            "no-commit run must push nothing"
        );

        commit_in_worktree(&wt, "work.txt");
        commit_in_worktree(&wt, "more.txt");
        scan_and_push(goal_push_switched_off(), &wt, &baseline).await;
        assert_work_stayed_local(&repo, &baseline, run_id, "more.txt");

        // Switched on: the goal branch appears with the worker's commits and
        // nothing else, and origin/main does NOT move — landing on main is the
        // approve step's job, not the completion path's.
        scan_and_push(true, &wt, &baseline).await;
        let origin = tmp.path().join("origin.git");
        let goal_ref = format!("refs/heads/{}", goal_branch_name(run_id));
        let arrived = git(&origin, &["rev-list", &goal_ref, "--not", &baseline]).stdout;
        let made = git(&wt, &["rev-list", "HEAD", "--not", &baseline]).stdout;
        assert_eq!(String::from_utf8_lossy(&made).lines().count(), 2);
        assert_eq!(
            String::from_utf8_lossy(&arrived),
            String::from_utf8_lossy(&made),
            "the goal branch on origin must hold exactly the worker's commits"
        );
        assert!(
            origin_refs(&repo).contains(&format!("{baseline}\trefs/heads/main")),
            "origin/main must NOT move on the completion path"
        );
    }

    /// A push of the worker's commits takes every commit below them along. When
    /// one of those was never published, nothing is pushed.
    #[tokio::test]
    async fn push_clean_work_never_publishes_the_commits_below_the_workers() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, published) = init_repo_with_remote(tmp.path());
        commit_in_worktree(&repo, "not-published.txt");
        let baseline = String::from_utf8(git(&repo, &["rev-parse", "HEAD"]).stdout)
            .unwrap()
            .trim()
            .to_string();
        let run_id = "cli-unpublished-base";
        let wt = create_goal_worktree(&repo, &baseline, run_id)
            .await
            .unwrap();
        commit_in_worktree(&wt, "work.txt");

        scan_and_push(true, &wt, &baseline).await;
        assert_work_stayed_local(&repo, &published, run_id, "work.txt");

        // Nothing else held it back: once the user published the commit below,
        // the same call pushes.
        git(&repo, &["push", "-q", "origin", "main"]);
        scan_and_push(true, &wt, &baseline).await;
        assert!(origin_refs(&repo).contains(&goal_branch_name(run_id)));
    }

    /// What was scanned is what is published: no commit made since, and no tag,
    /// also where the user's git config sends tags along.
    #[tokio::test]
    async fn push_clean_work_publishes_nothing_but_the_scanned_commits() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, baseline) = init_repo_with_remote(tmp.path());
        let run_id = "cli-scanned";
        let wt = create_goal_worktree(&repo, &baseline, run_id)
            .await
            .unwrap();
        commit_in_worktree(&wt, "scanned.txt");
        let scanned = git_line(&wt, &["rev-parse", "HEAD"]).await.unwrap();
        let tagged = git(&wt, &["tag", "-a", "-m", "mine", "mine"]);
        assert!(tagged.status.success(), "{tagged:?}");
        git(&repo, &["config", "push.followTags", "true"]);
        commit_in_worktree(&wt, "since.txt");

        push_clean_work(true, &wt, &baseline, &scanned).await;

        let branch = goal_branch_name(run_id);
        assert_eq!(
            origin_refs(&repo),
            format!("{scanned}\trefs/heads/{branch}\n{baseline}\trefs/heads/main\n")
        );
    }

    /// The push runs none of the project's hooks: a worker can edit them.
    #[cfg(unix)]
    #[tokio::test]
    async fn push_clean_work_runs_no_project_hook() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, baseline) = init_repo_with_remote(tmp.path());
        let run_id = "cli-push-hook";
        let wt = create_goal_worktree(&repo, &baseline, run_id)
            .await
            .unwrap();
        commit_in_worktree(&wt, "work.txt");
        let hook = repo.join(".git").join("hooks").join("pre-push");
        std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
        std::fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        let refused = git(&wt, &["push", "origin", "HEAD:refs/heads/by-hand"]);
        assert!(!refused.status.success(), "the hook must refuse a push");

        scan_and_push(true, &wt, &baseline).await;
        assert!(origin_refs(&repo).contains(&goal_branch_name(run_id)));
    }

    /// P0-3: a worker with shell access moves its worktree onto `main` and
    /// carries its commits there. The Permagent-owned push must refuse rather
    /// than land the work on origin/main, outside the review gate.
    #[tokio::test]
    async fn push_clean_work_refuses_worker_moved_head() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, baseline) = init_repo_with_remote(tmp.path());
        let run_id = "cli-moved-head";
        let wt = create_goal_worktree(&repo, &baseline, run_id)
            .await
            .unwrap();
        commit_in_worktree(&wt, "work.txt");

        // `checkout -b main` is refused (main is checked out in the primary
        // worktree), but moving the ref and then HEAD is not. Main must end up
        // carrying the worker's commits: otherwise the no-commits gate returns
        // before the branch is ever resolved and the test proves nothing.
        let work_head = String::from_utf8(git(&wt, &["rev-parse", "HEAD"]).stdout)
            .unwrap()
            .trim()
            .to_string();
        assert!(git(&wt, &["update-ref", "refs/heads/main", &work_head])
            .status
            .success());
        assert!(git(&wt, &["symbolic-ref", "HEAD", "refs/heads/main"])
            .status
            .success());

        scan_and_push(true, &wt, &baseline).await;

        let main_tip =
            String::from_utf8(git(&repo, &["ls-remote", "origin", "refs/heads/main"]).stdout)
                .unwrap();
        assert!(main_tip.starts_with(&baseline), "origin/main must not move");
        let goal_ref = format!("refs/heads/{}", goal_branch_name(run_id));
        let goal_tip =
            String::from_utf8(git(&repo, &["ls-remote", "origin", &goal_ref]).stdout).unwrap();
        assert!(
            goal_tip.trim().is_empty(),
            "the goal branch must not be pushed"
        );
    }

    /// Tracked-remove: a Complete goal whose worktree is fully on origin is
    /// reaped via `git worktree remove`.
    #[tokio::test]
    async fn reap_removes_pushed_tracked_worktree() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, baseline) = init_repo_with_remote(tmp.path());
        let wt = create_goal_worktree(&repo, &baseline, "cli-pushed")
            .await
            .unwrap();
        assert!(wt.is_dir());

        let outcome = reap_goal_worktree(&repo, "cli-pushed", false).await;
        assert_eq!(outcome, ReapOutcome::RemovedTracked);
        assert!(!wt.exists(), "tracked pushed worktree must be removed");
    }

    /// A Complete goal's worktree needs no remote to go: its commits are on the
    /// goal branch, which outlives it.
    #[tokio::test]
    async fn reap_removes_a_complete_worktree_whose_commits_are_on_its_branch() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, baseline) = init_repo_with_remote(tmp.path());
        git(&repo, &["remote", "remove", "origin"]);
        let wt = create_goal_worktree(&repo, &baseline, "cli-local")
            .await
            .unwrap();
        commit_in_worktree(&wt, "new.txt");

        let outcome = reap_goal_worktree(&repo, "cli-local", false).await;
        assert_eq!(outcome, ReapOutcome::RemovedTracked);
        assert!(!wt.exists());
        let shown = git(&repo, &["show", "goal/cli-local:new.txt"]).stdout;
        assert_eq!(
            String::from_utf8(shown).unwrap(),
            "work",
            "the branch must still give the file"
        );
    }

    /// Safety guard: a commit made on a detached `HEAD` is on no branch, so
    /// removing the worktree would lose it. A Complete goal's worktree is kept,
    /// and so is an orphaned one.
    #[tokio::test]
    async fn reap_and_sweep_keep_a_worktree_whose_commit_is_on_no_branch() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, baseline) = init_repo_with_remote(tmp.path());
        let wt = create_goal_worktree(&repo, &baseline, "cli-detached")
            .await
            .unwrap();
        git(&wt, &["checkout", "-q", "--detach"]);
        commit_in_worktree(&wt, "new.txt");

        let outcome = reap_goal_worktree(&repo, "cli-detached", false).await;
        assert_eq!(outcome, ReapOutcome::SkippedUnpushed);
        let reclaimed = sweep_orphaned_worktrees_older_than(&repo, &[], Duration::ZERO).await;
        assert_eq!(reclaimed, 0);
        assert!(wt.join("new.txt").exists());
    }

    /// The same for a commit that `HEAD` has left again: only the run's record
    /// names it. Once a branch holds it, the worktree may go.
    #[tokio::test]
    async fn reap_and_sweep_keep_a_worktree_whose_head_has_left_a_commit() {
        let worker = HookedWorktree::new("cli-left").await;
        let (repo, wt) = (&worker.repo, &worker.dir);
        worker.git(&["checkout", "-q", "--detach"]);
        let left = worker.commit("new.txt");
        worker.git(&["checkout", "-q", &worker.baseline]);

        let outcome = reap_goal_worktree(repo, "cli-left", false).await;
        assert_eq!(outcome, ReapOutcome::SkippedUnpushed);
        let reclaimed = sweep_orphaned_worktrees_older_than(repo, &[], Duration::ZERO).await;
        assert_eq!(reclaimed, 0);
        assert!(wt.exists());

        git(repo, &["branch", "rescued", &left]);
        let outcome = reap_goal_worktree(repo, "cli-left", false).await;
        assert_eq!(outcome, ReapOutcome::RemovedTracked);
    }

    /// A cancel throws no commit away: the worktree goes when the goal branch
    /// holds them all, and stays when nothing holds one of them.
    #[tokio::test]
    async fn cancelled_reap_keeps_a_commit_that_is_on_no_branch() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, baseline) = init_repo_with_remote(tmp.path());
        let (pool, project_id) = project_at(tmp.path(), &repo).await;
        let reason = Some(CANCELLED_REAP_CHECKPOINT_REASON);
        let on_branch = create_goal_worktree(&repo, &baseline, "cli-on-branch")
            .await
            .unwrap();
        commit_in_worktree(&on_branch, "new.txt");
        let on_none = create_goal_worktree(&repo, &baseline, "cli-on-none")
            .await
            .unwrap();
        git(&on_none, &["checkout", "-q", "--detach"]);
        // Another file: the same one could make it the very commit on the branch.
        commit_in_worktree(&on_none, "other.txt");

        reap_terminal_goal_worktree(&pool, &project_id, "cli-on-branch", reason).await;
        assert!(!on_branch.exists());
        assert_work_stayed_local(&repo, &baseline, "cli-on-branch", "new.txt");

        reap_terminal_goal_worktree(&pool, &project_id, "cli-on-none", reason).await;
        assert!(on_none.join("other.txt").exists());
    }

    /// What git could not commit is only in the worktree, which therefore stays,
    /// for a cancelled goal too.
    #[tokio::test]
    async fn reap_keeps_changes_that_git_could_not_commit() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, baseline) = init_repo_with_remote(tmp.path());
        let (pool, project_id) = project_at(tmp.path(), &repo).await;
        let run_id = "cli-locked";
        let wt = create_goal_worktree(&repo, &baseline, run_id)
            .await
            .unwrap();
        std::fs::write(wt.join("wip.txt"), "half-done\n").unwrap();
        // `git status` still answers, `git add` refuses.
        let admin = git_line(&wt, &["rev-parse", "--absolute-git-dir"])
            .await
            .unwrap();
        std::fs::write(Path::new(&admin).join("index.lock"), "").unwrap();

        for reason in [
            CANCELLED_REAP_CHECKPOINT_REASON,
            COMPLETE_REAP_CHECKPOINT_REASON,
        ] {
            reap_terminal_goal_worktree(&pool, &project_id, run_id, Some(reason)).await;
            assert!(wt.join("wip.txt").exists(), "{reason}");
        }
    }

    /// The reaper commits onto the goal's own branch only. When `HEAD` is on
    /// another one or on none, it commits nothing, and changes keep the worktree.
    #[tokio::test]
    async fn reap_commits_nothing_onto_another_branch() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, baseline) = init_repo_with_remote(tmp.path());
        let (pool, project_id) = project_at(tmp.path(), &repo).await;
        for (run_id, checkout) in [
            ("cli-no-branch", &["checkout", "-q", "--detach"][..]),
            ("cli-other-branch", &["checkout", "-q", "-b", "side"][..]),
        ] {
            let wt = create_goal_worktree(&repo, &baseline, run_id)
                .await
                .unwrap();
            assert!(git(&wt, checkout).status.success());
            std::fs::write(wt.join("wip.txt"), "half-done\n").unwrap();

            let reason = Some(CANCELLED_REAP_CHECKPOINT_REASON);
            reap_terminal_goal_worktree(&pool, &project_id, run_id, reason).await;

            assert!(wt.join("wip.txt").exists(), "{run_id}");
            let head = git_line(&wt, &["rev-parse", "HEAD"]).await;
            assert_eq!(head.as_deref(), Some(baseline.as_str()), "{run_id}");
        }
    }

    /// Without a reason to commit under, the branch keeps the commits that were
    /// reviewed: a worktree with changes stays as it is, a clean one goes.
    #[tokio::test]
    async fn reap_without_a_checkpoint_commits_nothing() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, baseline) = init_repo_with_remote(tmp.path());
        let (pool, project_id) = project_at(tmp.path(), &repo).await;
        let changed = create_goal_worktree(&repo, &baseline, "cli-changed")
            .await
            .unwrap();
        commit_in_worktree(&changed, "work.txt");
        let reviewed = git_line(&changed, &["rev-parse", "HEAD"]).await;
        std::fs::write(changed.join("late.txt"), "not reviewed\n").unwrap();
        let clean = create_goal_worktree(&repo, &baseline, "cli-clean")
            .await
            .unwrap();
        commit_in_worktree(&clean, "work.txt");

        for run_id in ["cli-changed", "cli-clean"] {
            reap_terminal_goal_worktree(&pool, &project_id, run_id, None).await;
        }

        assert!(changed.join("late.txt").exists());
        assert_eq!(git_line(&changed, &["rev-parse", "HEAD"]).await, reviewed);
        assert!(!clean.exists());
        assert_work_stayed_local(&repo, &baseline, "cli-clean", "work.txt");
    }

    /// QA 2026-09-25: a forced (Cancelled) reap used to `worktree remove
    /// --force` uncommitted edits away with the directory. They are now
    /// checkpointed onto the goal branch first, which outlives the worktree.
    #[tokio::test]
    async fn forced_reap_checkpoints_uncommitted_work_onto_the_goal_branch_first() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, baseline) = init_repo_with_remote(tmp.path());
        let wt = create_goal_worktree(&repo, &baseline, "cli-wip")
            .await
            .unwrap();
        std::fs::write(wt.join("wip.txt"), "half-done\n").unwrap();

        let reason = CANCELLED_REAP_CHECKPOINT_REASON;
        assert!(checkpoint_before_forced_reap(&wt, "cli-wip", reason).await);
        let outcome = reap_goal_worktree(&repo, "cli-wip", false).await;
        assert_eq!(outcome, ReapOutcome::RemovedTracked);
        assert!(!wt.exists());

        let branch = goal_branch_name("cli-wip");
        let log = String::from_utf8(git(&repo, &["log", "--format=%s", &branch]).stdout).unwrap();
        assert!(
            log.lines().next().is_some_and(|subject| subject
                .starts_with("checkpoint: uncommitted worker changes at session end")),
            "the uncommitted edit must survive as a WIP commit on {branch}: {log}"
        );
        let shown =
            String::from_utf8(git(&repo, &["show", &format!("{branch}:wip.txt")]).stdout).unwrap();
        assert_eq!(shown, "half-done\n");
        let goal_tip = String::from_utf8(
            git(
                &repo,
                &["ls-remote", "origin", &format!("refs/heads/{branch}")],
            )
            .stdout,
        )
        .unwrap();
        assert!(goal_tip.trim().is_empty(), "the checkpoint is never pushed");
    }

    /// QA 2026-09-25: credential-shaped uncommitted content is never
    /// committed, so the worktree is its only copy — the forced reap must
    /// keep it.
    #[tokio::test]
    async fn forced_reap_keeps_a_worktree_whose_uncommitted_work_holds_a_secret() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, baseline) = init_repo_with_remote(tmp.path());
        let wt = create_goal_worktree(&repo, &baseline, "cli-secret")
            .await
            .unwrap();
        std::fs::write(wt.join(".env"), "API_KEY=Sup3rS3cretValue123\n").unwrap();

        let reason = CANCELLED_REAP_CHECKPOINT_REASON;
        assert!(
            !checkpoint_before_forced_reap(&wt, "cli-secret", reason).await,
            "a flagged checkpoint must stop the reap"
        );
        assert!(wt.join(".env").exists(), "the worktree is kept");
        let head = String::from_utf8(git(&wt, &["rev-parse", "HEAD"]).stdout).unwrap();
        assert_eq!(head.trim(), baseline, "nothing was committed");
    }

    /// A project rooted at `repo` in a database of its own, the way
    /// [`reap_terminal_goal_worktree`] looks it up.
    async fn project_at(tmp: &Path, repo: &Path) -> (sqlx::Pool<sqlx::Sqlite>, String) {
        let sm = crate::session::SessionManager::new(tmp.to_path_buf());
        let pool = sm.pool_clone().await.unwrap();
        let project = crate::projects::create_project(
            &pool,
            crate::projects::CreateProject {
                name: "Reap fixture".to_string(),
                root_path: Some(repo.to_string_lossy().into_owned()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        (pool, project.id)
    }

    /// A Complete goal's uncommitted changes go onto its branch before the
    /// worktree goes, like a cancelled goal's. Nothing is published.
    #[tokio::test]
    async fn complete_reap_puts_uncommitted_work_on_the_goal_branch_first() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, baseline) = init_repo_with_remote(tmp.path());
        let (pool, project_id) = project_at(tmp.path(), &repo).await;
        let run_id = "cli-complete-wip";
        let wt = create_goal_worktree(&repo, &baseline, run_id)
            .await
            .unwrap();
        commit_in_worktree(&wt, "work.txt");
        std::fs::write(wt.join("late.txt"), "not committed\n").unwrap();

        let reason = Some(COMPLETE_REAP_CHECKPOINT_REASON);
        reap_terminal_goal_worktree(&pool, &project_id, run_id, reason).await;

        assert!(!wt.exists(), "the branch holds everything now");
        assert_work_stayed_local(&repo, &baseline, run_id, "work.txt");
        assert_work_stayed_local(&repo, &baseline, run_id, "late.txt");
    }

    /// Credential-shaped changes are never committed, so the worktree is their
    /// only copy: a Complete goal keeps it.
    #[tokio::test]
    async fn complete_reap_keeps_a_worktree_whose_uncommitted_work_holds_a_secret() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, baseline) = init_repo_with_remote(tmp.path());
        let (pool, project_id) = project_at(tmp.path(), &repo).await;
        let run_id = "cli-complete-secret";
        let wt = create_goal_worktree(&repo, &baseline, run_id)
            .await
            .unwrap();
        std::fs::write(wt.join(".env"), "API_KEY=Sup3rS3cretValue123\n").unwrap();

        let reason = Some(COMPLETE_REAP_CHECKPOINT_REASON);
        reap_terminal_goal_worktree(&pool, &project_id, run_id, reason).await;

        assert!(wt.join(".env").exists(), "the worktree is kept");
        let head = String::from_utf8(git(&wt, &["rev-parse", "HEAD"]).stdout).unwrap();
        assert_eq!(head.trim(), baseline, "nothing was committed");
    }

    /// Orphaned-dir fallback: a `cli-*` dir git no longer tracks (no worktree
    /// ref) is reclaimed by the sweep via `rm -rf` after `git worktree remove`
    /// fails — the second #504 leak form.
    #[tokio::test]
    async fn sweep_reclaims_orphaned_dir_via_rm_rf() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, _baseline) = init_repo_with_remote(tmp.path());
        let orphan = tmp.path().join(GOAL_WORKTREES_DIR).join("cli-orphan");
        std::fs::create_dir_all(orphan.join("target")).unwrap();
        std::fs::write(orphan.join("target").join("artifact.o"), "junk").unwrap();

        let reclaimed = sweep_orphaned_worktrees_older_than(&repo, &[], Duration::ZERO).await;
        assert_eq!(reclaimed, 1);
        assert!(!orphan.exists(), "orphaned dir must be rm -rf'd");
    }

    /// When git cannot read the project, it cannot say what a worktree holds
    /// either: everything stays.
    #[tokio::test]
    async fn sweep_keeps_everything_when_git_cannot_read_the_project() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, baseline) = init_repo_with_remote(tmp.path());
        let wt = create_goal_worktree(&repo, &baseline, "cli-unknown")
            .await
            .unwrap();
        std::fs::write(wt.join("wip.txt"), "half-done\n").unwrap();
        std::fs::rename(repo.join(".git"), repo.join("away.git")).unwrap();

        let reclaimed = sweep_orphaned_worktrees_older_than(&repo, &[], Duration::ZERO).await;

        assert_eq!(reclaimed, 0);
        assert!(wt.join("wip.txt").exists());
    }

    /// A worktree git cannot read goes when its admin folder is gone. With one
    /// that is only damaged, the changes in the worktree can still be saved.
    #[tokio::test]
    async fn sweep_keeps_a_damaged_worktree_and_takes_an_abandoned_one() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, baseline) = init_repo_with_remote(tmp.path());
        let damaged = create_goal_worktree(&repo, &baseline, "cli-damaged")
            .await
            .unwrap();
        std::fs::write(damaged.join("wip.txt"), "half-done\n").unwrap();
        let abandoned = create_goal_worktree(&repo, &baseline, "cli-abandoned")
            .await
            .unwrap();
        let admin = repo.join(".git").join("worktrees");
        std::fs::remove_file(admin.join("cli-damaged").join("HEAD")).unwrap();
        std::fs::remove_dir_all(admin.join("cli-abandoned")).unwrap();

        let reclaimed = sweep_orphaned_worktrees_older_than(&repo, &[], Duration::ZERO).await;

        assert_eq!(reclaimed, 1);
        assert!(damaged.join("wip.txt").exists());
        assert!(!abandoned.exists());
    }

    /// What somebody else put beside the goal worktrees stays, however clean it
    /// is: a repository of its own, and a worktree of another project.
    #[tokio::test]
    async fn sweep_keeps_what_belongs_to_another_repository() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, _baseline) = init_repo_with_remote(tmp.path());
        let elsewhere = tmp.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        let (other, _) = init_repo_with_remote(&elsewhere);
        let dir = tmp.path().join(GOAL_WORKTREES_DIR);
        std::fs::create_dir(&dir).unwrap();
        let (clone, foreign) = (dir.join("cli-clone"), dir.join("cli-foreign"));
        let (clone_arg, foreign_arg) = (clone.to_str().unwrap(), foreign.to_str().unwrap());
        git(&repo, &["clone", "-q", ".", clone_arg]);
        git(
            &other,
            &["worktree", "add", "-q", "-b", "side", foreign_arg],
        );

        let reclaimed = sweep_orphaned_worktrees_older_than(&repo, &[], Duration::ZERO).await;

        assert_eq!(reclaimed, 0);
        assert!(clone.join("README.md").exists());
        assert!(foreign.join("README.md").exists());
    }

    /// 2026-11-08 (GS-2): a worktree created moments ago belongs to this run,
    /// even before its goal records the worker session id, so the boot sweep
    /// keeps it although no active goal claims it and removing it loses nothing.
    #[tokio::test]
    async fn sweep_keeps_a_worktree_created_this_run() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, baseline) = init_repo_with_remote(tmp.path());
        let fresh = create_goal_worktree(&repo, &baseline, "20261108_2")
            .await
            .unwrap();

        let reclaimed = sweep_orphaned_worktrees(&repo, &[]).await;

        assert_eq!(reclaimed, 0);
        assert!(
            fresh.join(".git").exists(),
            "the fresh worktree must be kept"
        );
    }

    /// Sweep safety: skips worktrees of active goals AND keeps one with
    /// uncommitted changes, without committing them, while still reaping a
    /// clean leak from a finished goal, whose branch keeps the commits.
    #[tokio::test]
    async fn sweep_skips_active_keeps_uncommitted_reaps_clean() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, baseline) = init_repo_with_remote(tmp.path());
        let wt_active = create_goal_worktree(&repo, &baseline, "cli-active")
            .await
            .unwrap();
        let wt_dirty = create_goal_worktree(&repo, &baseline, "cli-dirty")
            .await
            .unwrap();
        std::fs::write(wt_dirty.join("wip.txt"), "half-done\n").unwrap();
        let wt_done = create_goal_worktree(&repo, &baseline, "cli-done")
            .await
            .unwrap();
        commit_in_worktree(&wt_done, "new.txt");

        let active = vec!["cli-active".to_string()];
        let reclaimed = sweep_orphaned_worktrees_older_than(&repo, &active, Duration::ZERO).await;

        assert_eq!(reclaimed, 1, "only the finished clean worktree is reaped");
        assert!(wt_active.exists(), "active goal worktree must be skipped");
        assert!(
            wt_dirty.join("wip.txt").exists(),
            "uncommitted changes must be protected"
        );
        let head = String::from_utf8(git(&wt_dirty, &["rev-parse", "HEAD"]).stdout).unwrap();
        assert_eq!(head.trim(), baseline, "the sweep commits nothing");
        assert!(!wt_done.exists(), "finished clean worktree must be reaped");
        assert_work_stayed_local(&repo, &baseline, "cli-done", "new.txt");
    }

    // ── R1b: the sweep's `cli-` name filter (internal-engine worktrees) ──────

    /// D13/R1b: internal-engine worktrees are named by session id, with no
    /// `cli-` prefix, so the boot sweep never saw them and they accumulated —
    /// two 11-day-old dirs were still on disk when R0 looked. They must be
    /// swept under the SAME safety rules as the external ones: active goals
    /// skipped, uncommitted changes protected, clean/orphaned dirs reclaimed.
    #[tokio::test]
    async fn sweep_covers_internal_engine_worktrees_under_the_same_guards() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, baseline) = init_repo_with_remote(tmp.path());
        // Session-id-shaped run ids, exactly as `InternalSubagentEngine` mints.
        let wt_active = create_goal_worktree(&repo, &baseline, "20260901_1")
            .await
            .unwrap();
        let wt_dirty = create_goal_worktree(&repo, &baseline, "20260901_2")
            .await
            .unwrap();
        std::fs::write(wt_dirty.join("wip.txt"), "half-done\n").unwrap();
        let wt_done = create_goal_worktree(&repo, &baseline, "20260901_3")
            .await
            .unwrap();
        commit_in_worktree(&wt_done, "new.txt");

        let active = vec!["20260901_1".to_string()];
        let reclaimed = sweep_orphaned_worktrees_older_than(&repo, &active, Duration::ZERO).await;

        assert_eq!(reclaimed, 1, "only the finished clean worktree is reaped");
        assert!(
            wt_active.exists(),
            "an internal-engine worktree belonging to a live goal must be skipped"
        );
        assert!(
            wt_dirty.join("wip.txt").exists(),
            "an internal-engine worktree with uncommitted changes must be protected"
        );
        assert!(
            !wt_done.exists(),
            "a finished, clean internal-engine worktree must be reclaimed"
        );
        assert_work_stayed_local(&repo, &baseline, "20260901_3", "new.txt");
    }

    /// The widened filter must not turn the sweep into a general-purpose
    /// `rm -rf` of its parent directory: a dir that is not a git worktree at
    /// all (no `.git` entry) is left alone, because nothing proves Permagent
    /// created it.
    #[tokio::test]
    async fn sweep_leaves_non_worktree_directories_alone() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, _baseline) = init_repo_with_remote(tmp.path());
        let stranger = tmp.path().join(GOAL_WORKTREES_DIR).join("notes");
        std::fs::create_dir_all(&stranger).unwrap();
        std::fs::write(stranger.join("scratch.md"), "mine").unwrap();

        let reclaimed = sweep_orphaned_worktrees_older_than(&repo, &[], Duration::ZERO).await;

        assert_eq!(reclaimed, 0);
        assert!(
            stranger.exists(),
            "a directory that is not a goal worktree must never be reaped"
        );
    }

    // ── R1a/D13: the internal engine's durability net ────────────────────────

    /// D13: an internal-engine run's commits are held by the run's own branch
    /// in the project's repository. By default nothing of them is published.
    #[tokio::test]
    async fn internal_run_keeps_its_work_on_the_local_goal_branch_on_success() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, baseline) = init_repo_with_remote(tmp.path());
        let run_id = "20260901_internal_success";
        let wt = create_goal_worktree(&repo, &baseline, run_id)
            .await
            .unwrap();
        commit_in_worktree(&wt, "work.txt");

        let done = Ok("done".to_string());
        let publish = goal_push_switched_off();
        let outcome = finalize_internal_run(&wt, &baseline, done, None, publish).await;

        assert!(
            matches!(&outcome, GoalOutcome::Success(Some(ev)) if ev.push_target.is_none()),
            "got {outcome:?}"
        );
        assert_work_stayed_local(&repo, &baseline, run_id, "work.txt");
    }

    /// The same for an external worker, on every way it can end: a clean exit,
    /// a failure and a timeout.
    #[cfg(unix)]
    #[tokio::test]
    async fn external_run_keeps_its_work_on_the_local_goal_branch_however_it_ends() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, baseline) = init_repo_with_remote(tmp.path());
        for (run_id, script, timeout_secs) in [
            ("cli-succeeds", "exit 0", 60),
            ("cli-fails", "exit 3", 60),
            ("cli-times-out", "sleep 300", 1),
        ] {
            let wt = create_goal_worktree(&repo, &baseline, run_id)
                .await
                .unwrap();
            commit_in_worktree(&wt, "work.txt");

            let outcome = run_fake(
                script,
                &wt,
                &baseline,
                Duration::from_secs(timeout_secs),
                WorkerWatchdog::default(),
            )
            .await;

            let ended_as_scripted = match run_id {
                "cli-succeeds" => matches!(outcome, GoalOutcome::Success(_)),
                "cli-fails" => matches!(outcome, GoalOutcome::Failed(_)),
                _ => matches!(outcome, GoalOutcome::TimedOut { .. }),
            };
            assert!(ended_as_scripted, "{run_id}: got {outcome:?}");
            assert_work_stayed_local(&repo, &baseline, run_id, "work.txt");
        }
    }

    /// GM6 (dagK): the in-process subagent's own closing message must reach
    /// the Evidence panel's worker_summary — it used to be discarded
    /// (`.map(|_| ())`) and replaced with the literal string
    /// "in-process subagent run", which hid everything the worker actually
    /// said it did.
    #[tokio::test]
    async fn internal_run_surfaces_the_workers_own_closing_message() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, baseline) = init_repo_with_remote(tmp.path());
        let run_id = "20260901_internal_summary";
        let wt = create_goal_worktree(&repo, &baseline, run_id)
            .await
            .unwrap();
        commit_in_worktree(&wt, "work.txt");

        let outcome = finalize_internal_run(
            &wt,
            &baseline,
            Ok("Implemented the retry loop and added a regression test.".to_string()),
            None,
            goal_push_switched_off(),
        )
        .await;

        match outcome {
            GoalOutcome::Success(Some(evidence)) => assert_eq!(
                evidence.worker_summary,
                "Implemented the retry loop and added a regression test."
            ),
            other => panic!("expected Success(Some(evidence)), got {other:?}"),
        }
    }

    /// The fallback placeholder survives for the one case a real closing
    /// message can't cover: the subagent returned successfully but said
    /// nothing (an empty or whitespace-only closing message).
    #[tokio::test]
    async fn internal_run_falls_back_to_a_placeholder_when_the_worker_said_nothing() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, baseline) = init_repo_with_remote(tmp.path());
        let run_id = "20260901_internal_blank_summary";
        let wt = create_goal_worktree(&repo, &baseline, run_id)
            .await
            .unwrap();
        commit_in_worktree(&wt, "work.txt");

        let blank = Ok("   ".to_string());
        let publish = goal_push_switched_off();
        let outcome = finalize_internal_run(&wt, &baseline, blank, None, publish).await;

        match outcome {
            GoalOutcome::Success(Some(evidence)) => {
                assert_eq!(evidence.worker_summary, "in-process subagent run")
            }
            other => panic!("expected Success(Some(evidence)), got {other:?}"),
        }
    }

    /// W4, for the internal engine: a failed run must not destroy the work
    /// either — whatever the subagent committed before it failed stays on the
    /// goal branch, so the retry (or a human) can build on it.
    #[tokio::test]
    async fn internal_run_keeps_partial_work_on_the_local_goal_branch_on_failure() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, baseline) = init_repo_with_remote(tmp.path());
        let run_id = "20260901_internal_failure";
        let wt = create_goal_worktree(&repo, &baseline, run_id)
            .await
            .unwrap();
        commit_in_worktree(&wt, "partial.txt");

        let failed = Err("boom".to_string());
        let publish = goal_push_switched_off();
        let outcome = finalize_internal_run(&wt, &baseline, failed, None, publish).await;

        assert!(matches!(outcome, GoalOutcome::Failed(e) if e == "boom"));
        assert_work_stayed_local(&repo, &baseline, run_id, "partial.txt");
    }

    /// The credential guard stays ahead of the push: work that trips the scan
    /// is Blocked and NOTHING reaches the remote.
    #[tokio::test]
    async fn internal_run_never_pushes_credential_shaped_work() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (repo, baseline) = init_repo_with_remote(tmp.path());
        let run_id = "20260901_internal_blocked";
        let wt = create_goal_worktree(&repo, &baseline, run_id)
            .await
            .unwrap();
        std::fs::write(wt.join(".env"), "OPENAI_API_KEY=sk-live-not-a-real-key\n").unwrap();
        git(&wt, &["add", "-f", ".env"]);
        git(&wt, &["commit", "-q", "-m", "oops"]);

        // Switched on, so that only the guard can hold it back.
        let done = Ok("done".to_string());
        let outcome = finalize_internal_run(&wt, &baseline, done, None, true).await;

        assert!(
            matches!(outcome, GoalOutcome::Blocked { .. }),
            "credential-shaped work must block, not complete"
        );
        let goal_ref = format!("refs/heads/{}", goal_branch_name(run_id));
        let tip =
            String::from_utf8(git(&repo, &["ls-remote", "origin", &goal_ref]).stdout).unwrap();
        assert!(
            tip.trim().is_empty(),
            "blocked work must never reach the remote"
        );
    }

    // ── R1: stalled-after-gate-grant watchdog (G8 review, harness loop
    // Lane E3 2026-09-10) ────────────────────────────────────────────────

    /// An in_progress goal card with `worker_session_id` set, plus a real
    /// `sessions` row for that id — the minimal fixture
    /// `find_stalled_candidates` needs. Returns (tempdir kept alive for the
    /// pool's sqlite file, pool, card id, session id).
    async fn stalled_watchdog_fixture(
    ) -> (tempfile::TempDir, sqlx::Pool<sqlx::Sqlite>, String, String) {
        let tmp = tempfile::tempdir().unwrap();
        let sm = crate::session::SessionManager::new(tmp.path().to_path_buf());
        let pool = sm.pool_clone().await.unwrap();

        let session_id = "watchdog-session-1".to_string();
        sqlx::query("INSERT INTO sessions (id, working_dir) VALUES (?, '/tmp')")
            .bind(&session_id)
            .execute(&pool)
            .await
            .unwrap();

        use crate::projects::PERSONAL_PROJECT_ID;
        crate::cards::seed_goal_columns(&pool, PERSONAL_PROJECT_ID)
            .await
            .unwrap();
        let col = crate::cards::get_goal_column(&pool, PERSONAL_PROJECT_ID, "in_progress")
            .await
            .unwrap()
            .unwrap();
        let card = crate::cards::create_card(
            &pool,
            crate::cards::CreateCard {
                project_id: PERSONAL_PROJECT_ID.to_string(),
                title: "Watchdog stall fixture".to_string(),
                description: Some("test".to_string()),
                card_type: Some("goal".to_string()),
                column_id: Some(col.id),
                created_by: None,
                metadata_json: Some(serde_json::json!({
                    "attempt_count": 0,
                    "goal_state": "in_progress",
                    "worker_session_id": session_id,
                })),
            },
        )
        .await
        .unwrap();

        (tmp, pool, card.id, session_id)
    }

    async fn native_external_prepared_fixture() -> (
        tempfile::TempDir,
        sqlx::Pool<sqlx::Sqlite>,
        String,
        crate::goal_attempts::StartPermit,
        PreparedWork,
        PathBuf,
        PathBuf,
    ) {
        let (tmp, pool, goal, _) = stalled_watchdog_fixture().await;
        let (repo, baseline) = init_repo_with_remote(tmp.path());
        let root = std::fs::canonicalize(&repo).unwrap();
        let claim = "ordering-claim";
        sqlx::query("UPDATE cards SET metadata_json=json_set(metadata_json,'$.dispatch_claim_id',?) WHERE id=?")
            .bind(claim).bind(&goal).execute(&pool).await.unwrap();
        let mut tx = pool.begin().await.unwrap();
        crate::goal_attempts::claim_tx(
            &mut tx,
            &goal,
            crate::projects::PERSONAL_PROJECT_ID,
            &crate::goal_attempts::ClaimInput {
                claim_id: claim.into(),
                lifecycle_id: "test-lifecycle".into(),
                worker_key: "test-shell".into(),
                execution_root: Some(root.to_string_lossy().into_owned()),
                input_head: Some(baseline.clone()),
            },
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let permit = crate::goal_attempts::StartPermit {
            pool: pool.clone(),
            goal_id: goal.clone(),
            claim_id: claim.into(),
        };
        let marker = tmp.path().join("execution-marker");
        let engine = ExternalCliEngine {
            bin: "/bin/sh".into(),
            args: vec![
                "-c".into(),
                "printf executed > \"$1\"; sleep 30".into(),
                "test-worker".into(),
                marker.to_string_lossy().into_owned(),
            ],
            persona_override: None,
            session_manager: Arc::new(SessionManager::new(tmp.path().to_path_buf())),
        };
        let mut task = billing_gate_task(&root, "local_free");
        task.goal_id = Some(goal.clone());
        task.baseline_commit = Some(baseline);
        task.start_permit = Some(permit.clone());
        let prepared = engine.prepare(task).await.unwrap();
        let worktree = goal_worktrees_dir(&repo).join(&prepared.run_id);
        (tmp, pool, goal, permit, prepared, marker, worktree)
    }

    /// D2: an external engine whose prepare will fail inside `prepare_worker`
    /// (the card never recorded `dispatch_claim_id`, so "Native claim no longer
    /// owns this goal"), AFTER the engine created the worktree and branch.
    async fn failing_prepare_fixture() -> (
        tempfile::TempDir,
        sqlx::Pool<sqlx::Sqlite>,
        String,
        PathBuf,
        String,
        ExternalCliEngine,
        GoalTask,
    ) {
        let (tmp, pool, goal, _) = stalled_watchdog_fixture().await;
        let (repo, baseline) = init_repo_with_remote(tmp.path());
        let root = std::fs::canonicalize(&repo).unwrap();
        let claim = "failing-prepare-claim";
        let mut tx = pool.begin().await.unwrap();
        crate::goal_attempts::claim_tx(
            &mut tx,
            &goal,
            crate::projects::PERSONAL_PROJECT_ID,
            &crate::goal_attempts::ClaimInput {
                claim_id: claim.into(),
                lifecycle_id: "test-lifecycle".into(),
                worker_key: "test-shell".into(),
                execution_root: Some(root.to_string_lossy().into_owned()),
                input_head: Some(baseline.clone()),
            },
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let engine = ExternalCliEngine {
            bin: "/bin/sh".into(),
            args: vec!["-c".into(), "true".into()],
            persona_override: None,
            session_manager: Arc::new(SessionManager::new(tmp.path().to_path_buf())),
        };
        let mut task = billing_gate_task(&root, "local_free");
        task.goal_id = Some(goal.clone());
        task.baseline_commit = Some(baseline.clone());
        task.start_permit = Some(crate::goal_attempts::StartPermit {
            pool: pool.clone(),
            goal_id: goal.clone(),
            claim_id: claim.into(),
        });
        (tmp, pool, goal, root, baseline, engine, task)
    }

    #[tokio::test]
    async fn native_partner_copy_refuses_primary_claim_before_any_dispatch() {
        let (_tmp, _pool, _goal, _root, _baseline, _engine, task) = failing_prepare_fixture().await;
        let claim = task.start_permit.as_ref().unwrap().claim_id.clone();
        let error = match task.independent_copy() {
            Ok(_) => panic!("native partner must not receive an unclaimed task"),
            Err(error) => error,
        };
        assert!(error.contains("requires its own prepared attempt claim"));
        assert_eq!(task.start_permit.as_ref().unwrap().claim_id, claim);
    }

    fn goal_branches(repo: &Path) -> String {
        String::from_utf8_lossy(
            &git(
                repo,
                &[
                    "for-each-ref",
                    "--format=%(refname:short)",
                    "refs/heads/goal/",
                ],
            )
            .stdout,
        )
        .trim()
        .to_string()
    }

    #[tokio::test]
    async fn failed_prepare_leaves_nothing_behind_20261019() {
        let (tmp, pool, goal, root, baseline, engine, task) = failing_prepare_fixture().await;
        let error = match engine.prepare(task).await {
            Ok(_) => panic!("prepare must fail without a recorded dispatch claim"),
            Err(error) => error,
        };
        assert!(
            error.contains("Native claim no longer owns this goal"),
            "the original cause stays visible: {error}"
        );
        assert!(
            error.ends_with("(worktree removed)"),
            "the cleanup is recorded in the error: {error}"
        );
        let worktrees = tmp.path().join(GOAL_WORKTREES_DIR);
        let left: Vec<_> = std::fs::read_dir(&worktrees)
            .map(|d| d.flatten().map(|e| e.path()).collect())
            .unwrap_or_default();
        assert!(left.is_empty(), "no worktree dir left behind: {left:?}");
        assert_eq!(
            goal_branches(&root),
            "",
            "the goal/<session> branch is gone"
        );
        let listed = String::from_utf8_lossy(&git(&root, &["worktree", "list"]).stdout)
            .lines()
            .count();
        assert_eq!(listed, 1, "git no longer lists the worktree");
        // The primary checkout is untouched.
        assert!(root.join("README.md").exists());
        assert!(git(&root, &["status", "--porcelain"]).stdout.is_empty());
        let head = String::from_utf8_lossy(&git(&root, &["rev-parse", "HEAD"]).stdout)
            .trim()
            .to_string();
        assert_eq!(head, baseline);
        let state: String =
            sqlx::query_scalar("SELECT execution_state FROM goal_attempts WHERE goal_id=?")
                .bind(goal)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(state, "spawn_failed");
    }

    #[tokio::test]
    async fn failed_prepare_removes_even_a_dirty_worktree_it_created() {
        let tmp = tempfile::tempdir().unwrap();
        let (repo, baseline) = init_repo_with_remote(tmp.path());
        let worktree = create_goal_worktree(&repo, &baseline, "dirty-prepare")
            .await
            .unwrap();
        std::fs::write(worktree.join("scratch.txt"), "x").unwrap();
        let note = remove_failed_prepare_worktree(&repo, &worktree, "dirty-prepare").await;
        assert_eq!(note.as_deref(), Some("worktree removed"));
        assert!(!worktree.exists());
        assert_eq!(goal_branches(&repo), "");
    }

    #[tokio::test]
    async fn failed_prepare_cleanup_refuses_paths_it_did_not_create() {
        let tmp = tempfile::tempdir().unwrap();
        let (repo, baseline) = init_repo_with_remote(tmp.path());
        let other = create_goal_worktree(&repo, &baseline, "someone-else")
            .await
            .unwrap();
        // The primary checkout, and another attempt's worktree, are both
        // refused for a session id that does not name them.
        assert_eq!(
            remove_failed_prepare_worktree(&repo, &repo, "mine").await,
            None
        );
        assert_eq!(
            remove_failed_prepare_worktree(&repo, &other, "mine").await,
            None
        );
        assert!(repo.join("README.md").exists());
        assert!(other.exists());
        assert_eq!(goal_branches(&repo), "goal/someone-else");
    }

    #[tokio::test]
    async fn failed_prepare_never_touches_a_preexisting_dir_at_the_predicted_path() {
        let tmp = tempfile::tempdir().unwrap();
        let (repo, _baseline) = init_repo_with_remote(tmp.path());
        let predicted = goal_worktrees_dir(&repo).join("collide");
        std::fs::create_dir_all(&predicted).unwrap();
        std::fs::write(predicted.join("theirs.txt"), "not ours").unwrap();
        let mut cleanup = PreparedCleanup::new(repo.clone(), "collide".to_string(), None, None);
        cleanup.worktree = Some(predicted.clone());
        // `created` stays false: `create_goal_worktree` never returned Ok.
        let prepared = PreparedWork {
            run_id: "collide".to_string(),
            start: None,
            cleanup: Some(cleanup),
        };
        let error = finish_failed_prepare(Some(prepared), "boom".to_string()).await;
        assert_eq!(error, "boom");
        assert!(predicted.join("theirs.txt").exists());
    }

    #[tokio::test]
    async fn failed_prepare_after_a_creation_failure_removes_nothing_and_claims_nothing() {
        let (tmp, _pool, _goal, root, _baseline, engine, mut task) =
            failing_prepare_fixture().await;
        task.baseline_commit = Some("0000000000000000000000000000000000000000".to_string());
        let error = match engine.prepare(task).await {
            Ok(_) => panic!("a bogus baseline cannot be checked out"),
            Err(error) => error,
        };
        assert!(error.contains("`git worktree add` failed"), "{error}");
        assert!(!error.contains("worktree removed"), "{error}");
        assert!(!tmp.path().join(GOAL_WORKTREES_DIR).exists());
        assert_eq!(goal_branches(&root), "");
    }

    #[tokio::test]
    async fn failed_prepare_on_id_collision_leaves_the_existing_dir_alone_20261019() {
        let (_tmp, pool, _goal, root, _baseline, engine, task) = failing_prepare_fixture().await;
        // Session ids are `<YYYYMMDD>_<n>`, one past the day's high-water mark:
        // `max+1` in this fresh database, where nothing was deleted. Predict
        // the one the engine's `create_worker_session` is about to mint and
        // occupy its worktree path.
        let today = chrono::Utc::now().format("%Y%m%d").to_string();
        let max: Option<i64> = sqlx::query_scalar(
            "SELECT MAX(CAST(SUBSTR(id, 10) AS INTEGER)) FROM sessions WHERE id LIKE ? || '_%'",
        )
        .bind(&today)
        .fetch_one(&pool)
        .await
        .unwrap();
        let predicted = format!("{today}_{}", max.unwrap_or(0) + 1);
        let occupied = goal_worktrees_dir(&root).join(&predicted);
        std::fs::create_dir_all(&occupied).unwrap();
        std::fs::write(occupied.join("theirs.txt"), "not ours").unwrap();

        let error = match engine.prepare(task).await {
            Ok(_) => panic!("git cannot add a worktree into a non-empty directory"),
            Err(error) => error,
        };
        assert!(error.contains("`git worktree add` failed"), "{error}");
        assert!(!error.contains("worktree removed"), "{error}");
        assert_eq!(
            std::fs::read_to_string(occupied.join("theirs.txt")).unwrap(),
            "not ours"
        );
        assert_eq!(goal_branches(&root), "");
    }

    #[tokio::test]
    async fn failed_prepare_keeps_a_branch_git_will_not_delete_with_dash_d() {
        let tmp = tempfile::tempdir().unwrap();
        let (repo, baseline) = init_repo_with_remote(tmp.path());
        let worktree = create_goal_worktree(&repo, &baseline, "ahead")
            .await
            .unwrap();
        commit_in_worktree(&worktree, "extra.txt");
        let note = remove_failed_prepare_worktree(&repo, &worktree, "ahead").await;
        assert_eq!(
            note.as_deref(),
            Some("worktree removed; branch goal/ahead kept")
        );
        assert!(!worktree.exists());
        assert_eq!(goal_branches(&repo), "goal/ahead");
    }

    #[tokio::test]
    async fn native_external_prepare_does_not_spawn_and_unfinalized_start_refuses() {
        let (_tmp, pool, goal, _permit, prepared, marker, worktree) =
            native_external_prepared_fixture().await;
        assert!(worktree.exists());
        assert!(
            !marker.exists(),
            "prepare must not spawn the external command"
        );
        assert!(prepared.start().await.is_err());
        assert!(
            !marker.exists(),
            "missing finalization cannot execute a command"
        );
        assert!(
            !worktree.exists(),
            "pristine pre-start resources are discarded"
        );
        let state: String =
            sqlx::query_scalar("SELECT execution_state FROM goal_attempts WHERE goal_id=?")
                .bind(goal)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(state, "spawn_failed");
    }

    #[tokio::test]
    async fn native_external_finalization_precedes_observable_execution() {
        let (_tmp, pool, goal, permit, prepared, marker, worktree) =
            native_external_prepared_fixture().await;
        let session = prepared.run_id.clone();
        let mut tx = pool.begin().await.unwrap();
        crate::goal_attempts::finalize_tx(&mut tx, &goal, &permit.claim_id, Some(&session), None)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert!(!marker.exists());
        let work = prepared.start().await.unwrap();
        let ownership = StartedWorkGuard::new(&work.kill, permit.clone());
        tokio::time::timeout(Duration::from_secs(5), async {
            while !marker.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert!(
            crate::goal_attempts::is_current_worker(&pool, &goal, &permit.claim_id, &session)
                .await
                .unwrap()
        );
        drop(ownership);
        let _ = work.join.await;
        assert!(
            worktree.exists(),
            "started execution evidence must survive teardown"
        );
    }

    #[tokio::test]
    async fn prepared_drop_preserves_committed_candidate_even_before_start() {
        let (_tmp, _pool, _goal, _permit, prepared, marker, worktree) =
            native_external_prepared_fixture().await;
        commit_in_worktree(&worktree, "candidate.txt");
        let cleanup = prepared.cleanup.as_ref().unwrap();
        let baseline = cleanup.baseline.clone().unwrap();
        assert_ne!(git_text(&worktree, &["rev-parse", "HEAD"]).await, baseline);
        drop(prepared);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(worktree.join("candidate.txt").exists());
        assert!(!marker.exists());
    }

    #[tokio::test]
    async fn cancelled_start_after_spawn_kills_group_and_preserves_evidence() {
        let (_tmp, pool, goal, permit, mut prepared, marker, worktree) =
            native_external_prepared_fixture().await;
        let session = prepared.run_id.clone();
        let mut tx = pool.begin().await.unwrap();
        crate::goal_attempts::finalize_tx(&mut tx, &goal, &permit.claim_id, Some(&session), None)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let kill_guard = prepared.cleanup.as_ref().unwrap().kill.clone();
        let later = marker.with_extension("orphan");
        let child_marker = marker.clone();
        let child_later = later.clone();
        prepared.start = Some(Box::new(move || {
            Box::pin(async move {
                let mut command = Command::new("/bin/sh");
                command
                    .args([
                        "-c",
                        "printf started > \"$1\"; sleep 1; printf orphan > \"$2\"",
                        "test-worker",
                    ])
                    .arg(child_marker)
                    .arg(child_later)
                    .kill_on_drop(true);
                #[cfg(unix)]
                command.process_group(0);
                let child = command.spawn().unwrap();
                *kill_guard.lock().unwrap() = GoalKill::ProcessGroup(child.id().unwrap());
                std::future::pending::<()>().await;
                drop(child);
                unreachable!()
            })
        }));
        let start = tokio::spawn(prepared.start());
        tokio::time::timeout(Duration::from_secs(5), async {
            while !marker.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        start.abort();
        let _ = start.await;
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let state: String =
                    sqlx::query_scalar("SELECT execution_state FROM goal_attempts WHERE goal_id=?")
                        .bind(&goal)
                        .fetch_one(&pool)
                        .await
                        .unwrap();
                if state == "cancelled" {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        tokio::time::sleep(Duration::from_millis(1100)).await;
        assert!(
            !later.exists(),
            "owned child group must not continue after cancellation"
        );
        assert!(
            worktree.exists(),
            "crossed start boundary must preserve worktree"
        );
        assert!(SessionManager::new(_tmp.path().to_path_buf())
            .get_session(&session, false)
            .await
            .is_ok());
    }

    /// Tests the generic start seam with an ordinary filesystem goal, not the
    /// Git-only coding engines' separate isolation requirement.
    #[tokio::test]
    async fn native_nonrepo_start_gate_allows_observable_work_without_git_evidence() {
        let (tmp, pool, goal, _) = stalled_watchdog_fixture().await;
        let claim = "nonrepo-claim";
        sqlx::query("UPDATE cards SET metadata_json=json_set(metadata_json,'$.dispatch_claim_id',?) WHERE id=?")
            .bind(claim).bind(&goal).execute(&pool).await.unwrap();
        let mut tx = pool.begin().await.unwrap();
        crate::goal_attempts::claim_tx(
            &mut tx,
            &goal,
            crate::projects::PERSONAL_PROJECT_ID,
            &crate::goal_attempts::ClaimInput {
                claim_id: claim.into(),
                lifecycle_id: "test".into(),
                worker_key: "read-only".into(),
                execution_root: None,
                input_head: None,
            },
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let permit = crate::goal_attempts::StartPermit {
            pool: pool.clone(),
            goal_id: goal.clone(),
            claim_id: claim.into(),
        };
        permit
            .prepare_worker("nonrepo-worker", tmp.path(), None)
            .await
            .unwrap();
        let mut tx = pool.begin().await.unwrap();
        crate::goal_attempts::finalize_tx(&mut tx, &goal, claim, Some("nonrepo-worker"), None)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let marker = tmp.path().join("nonrepo-result");
        let result = marker.clone();
        let prepared = PreparedWork {
            run_id: "nonrepo-worker".into(),
            cleanup: Some(PreparedCleanup::new(
                tmp.path().to_path_buf(),
                "nonrepo-worker".into(),
                None,
                Some(permit),
            )),
            start: Some(Box::new(move || {
                Box::pin(async move {
                    let status = Command::new("/usr/bin/touch")
                        .arg(result)
                        .status()
                        .await
                        .map_err(|e| e.to_string())?;
                    if !status.success() {
                        return Err("local fixture command failed".into());
                    }
                    Ok(DispatchedWork {
                        served_model: None,
                        run_id: "nonrepo-worker".into(),
                        process_id: None,
                        join: tokio::spawn(async { GoalOutcome::Success(None) }),
                        kill: GoalKill::None,
                        steer: None,
                    })
                })
            })),
        };
        let work = prepared.start().await.unwrap();
        assert!(marker.exists());
        assert!(matches!(
            work.join.await.unwrap(),
            GoalOutcome::Success(None)
        ));
        let head: Option<String> =
            sqlx::query_scalar("SELECT input_head FROM goal_attempts WHERE goal_id=?")
                .bind(goal)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(
            head.is_none(),
            "nonrepo execution must not manufacture Git evidence"
        );
    }

    async fn insert_pending_reservation(
        pool: &sqlx::Pool<sqlx::Sqlite>,
        session_id: &str,
        invocation_id: &str,
        created_at: chrono::DateTime<chrono::Utc>,
    ) -> String {
        let reservation_id = format!("invocation:{invocation_id}");
        let created_at = created_at.to_rfc3339();
        sqlx::query(
            "INSERT INTO cost_reservations
                (reservation_id, invocation_id, session_id, task_id, amount_usd,
                 state, lease_until, created_at, updated_at)
             VALUES (?, ?, ?, NULL, 1.0, 'pending', ?, ?, ?)",
        )
        .bind(&reservation_id)
        .bind(invocation_id)
        .bind(session_id)
        .bind(&created_at)
        .bind(&created_at)
        .bind(&created_at)
        .execute(pool)
        .await
        .unwrap();
        reservation_id
    }

    /// No resume mechanism installed at all: the watchdog must not do
    /// nothing — it escalates honestly, immediately, on the first sweep
    /// that finds the goal stalled. Pre-fix, none of this machinery exists.
    #[tokio::test]
    async fn stalled_gate_grant_watchdog_escalates_honestly_when_no_resume_hook_is_installed() {
        let (_tmp, pool, card_id, session_id) = stalled_watchdog_fixture().await;
        let now = chrono::Utc::now();
        insert_pending_reservation(
            &pool,
            &session_id,
            "inv-a",
            now - chrono::Duration::seconds(400),
        )
        .await;

        let config = StalledGateGrantConfig {
            stall_after_secs: 180,
        };
        let actions = run_stalled_gate_grant_watchdog(&pool, now, &config, None)
            .await
            .unwrap();

        assert_eq!(actions.len(), 1);
        assert!(matches!(
            actions[0],
            StalledGateGrantAction::Escalated { .. }
        ));

        let card = crate::cards::get_card(&pool, &card_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            card.metadata_json
                .get(STALLED_AFTER_GATE_GRANT_KEY)
                .and_then(|v| v.as_bool()),
            Some(true)
        );
        let decision = crate::decisions::find_open_decision_for_goal(&pool, &card_id, "unblock")
            .await
            .unwrap();
        assert!(
            decision.is_some(),
            "an honest, human-visible unblock decision must be raised"
        );
    }

    /// The bounded "resume once, then escalate" contract: sweep 1 pokes
    /// (never escalates — the goal was given a chance); sweep 2, with the
    /// reservation STILL pending, escalates instead of poking a second
    /// time. Pinned with a fake clock — `now` is driven directly, no sleep.
    #[tokio::test]
    async fn stalled_gate_grant_watchdog_pokes_once_then_escalates_if_still_stalled() {
        let (_tmp, pool, card_id, session_id) = stalled_watchdog_fixture().await;
        let now1 = chrono::Utc::now();
        insert_pending_reservation(
            &pool,
            &session_id,
            "inv-b",
            now1 - chrono::Duration::seconds(400),
        )
        .await;

        let poked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let poked_clone = std::sync::Arc::clone(&poked);
        let hook: Box<ResumeStalledSessionFn> = Box::new(move |sid: String| {
            let poked_clone = std::sync::Arc::clone(&poked_clone);
            Box::pin(async move {
                poked_clone.lock().unwrap().push(sid);
                Ok(())
            })
        });

        let config = StalledGateGrantConfig {
            stall_after_secs: 180,
        };
        let actions1 = run_stalled_gate_grant_watchdog(&pool, now1, &config, Some(&*hook))
            .await
            .unwrap();
        assert_eq!(actions1.len(), 1);
        assert!(matches!(actions1[0], StalledGateGrantAction::Poked { .. }));
        assert_eq!(poked.lock().unwrap().len(), 1, "must poke exactly once");

        let card = crate::cards::get_card(&pool, &card_id)
            .await
            .unwrap()
            .unwrap();
        assert!(
            card.metadata_json
                .get(STALLED_AFTER_GATE_GRANT_KEY)
                .is_none(),
            "a first poke must not escalate — the goal was given a chance to resume"
        );

        // Later sweep: the reservation is STILL pending (nothing ever spent
        // it) — never poke a second time; escalate instead.
        let now2 = now1 + chrono::Duration::seconds(400);
        let actions2 = run_stalled_gate_grant_watchdog(&pool, now2, &config, Some(&*hook))
            .await
            .unwrap();
        assert_eq!(actions2.len(), 1);
        assert!(matches!(
            actions2[0],
            StalledGateGrantAction::Escalated { .. }
        ));
        assert_eq!(
            poked.lock().unwrap().len(),
            1,
            "a second sweep must never poke twice"
        );

        let card = crate::cards::get_card(&pool, &card_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            card.metadata_json
                .get(STALLED_AFTER_GATE_GRANT_KEY)
                .and_then(|v| v.as_bool()),
            Some(true)
        );
    }

    /// Fake-clock boundary precision: one second short of the configured
    /// threshold must never fire; exactly at the threshold must.
    #[tokio::test]
    async fn stalled_gate_grant_watchdog_respects_the_exact_stall_boundary() {
        let (_tmp, pool, _card_id, session_id) = stalled_watchdog_fixture().await;
        let now = chrono::Utc::now();
        let config = StalledGateGrantConfig {
            stall_after_secs: 180,
        };

        insert_pending_reservation(
            &pool,
            &session_id,
            "inv-c",
            now - chrono::Duration::seconds(179),
        )
        .await;
        let actions = run_stalled_gate_grant_watchdog(&pool, now, &config, None)
            .await
            .unwrap();
        assert!(
            actions.is_empty(),
            "must not fire before the configured threshold"
        );

        sqlx::query("UPDATE cost_reservations SET created_at = ? WHERE invocation_id = 'inv-c'")
            .bind((now - chrono::Duration::seconds(180)).to_rfc3339())
            .execute(&pool)
            .await
            .unwrap();
        let actions = run_stalled_gate_grant_watchdog(&pool, now, &config, None)
            .await
            .unwrap();
        assert_eq!(
            actions.len(),
            1,
            "must fire exactly at the configured threshold"
        );
    }
}
