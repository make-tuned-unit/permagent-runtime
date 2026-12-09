//! X2b: a generated, execution-validated reproducer for issues that ship no
//! runnable snippet.
//!
//! The acceptance filter's "validated reproducer passes" fact only exists when
//! the issue text carries a snippet the host can run. On the b10 run the 7
//! wrong landings all passed the related-test baseline and had NO validated
//! reproducer (the issues were prose). This step makes one, in isolation from
//! the worker, with a cheap model:
//!
//! 1. A model call (the `reproducer` role, see [`reproducer_model`]) turns the
//!    issue text, the issue's extracted observable, the scout files and the
//!    seed tree into ONE test file or script ([`build_prompt`]).
//! 2. The file is written to a scratch directory inside the worktree that git
//!    never sees ([`REPRODUCER_SCRATCH_DIR`], excluded like the environment's
//!    own paths), and run on the SEED tree. It must FAIL, and fail for the
//!    issue: an environment-class failure, or a syntax/name/import error of
//!    the file itself, is no evidence ([`classify_run`]). A file that passes
//!    on the seed does not reproduce the issue; the step retries once with the
//!    output in the prompt, then gives up.
//! 3. At each worker verify (a candidate tip) the file runs again
//!    ([`on_verify`]): seed-FAIL + tip-PASS is `Validated { passes_after: true }`
//!    to the filter (the record's status `Differs`), seed-FAIL + tip-FAIL is
//!    `Validated { passes_after: false }` (`Unchanged`); anything unrun stays
//!    `NotValidated` with its reason. Nothing is a validated reproducer before
//!    its seed run failed.
//!
//! Research basis: Agentless-style generated reproduction tests discriminate
//! in only about 20% of cases, at about 48% precision, and fail-to-pass test
//! generation covers about 18.5% of issues (SWT-Bench). Low coverage and
//! middling precision are why the step is bounded to a couple of cheap calls,
//! why only a seed-FAIL file counts, and why every doubtful outcome is
//! `NotValidated` and never a failure.
//!
//! The decision logic is generic over a [`ReproducerHost`] (the model call,
//! the file, the runs), so it is tested with scripted hosts and starts nothing.
//! Everything that executes or calls a model lives in [`LiveHost`].
//!
//! Switch: the role is off unless `PERMAGENT_ROLE_REPRODUCER_PROVIDER` and
//! `PERMAGENT_ROLE_REPRODUCER_MODEL` are both set; unset means no step runs
//! and everything behaves as before.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use regex::Regex;
use serde_json::Value;

use super::developer::issue_observable::{
    extract_issue_observable, generated_reproducer_for, note_generated_reproducer,
    reproducer_candidate_hash, reproducer_command, IssueObservable, IssueReproducerRecord,
    IssueReproducerStatus, SnippetLang,
};
use super::developer::verify::{
    environment_block_reason, pytest_importable, run_generated_reproducer,
    run_generated_reproducer_on_baseline,
};
use super::ecosystem_pick::preferred_ecosystems;
use super::worktree_env::{self, EnvironmentReadiness};
use crate::cost_router::role_map::{role_model_is_enforceable, RoleModel};

// --- role and bounds ---------------------------------------------------------

/// The role's name in the `role_models` receipt and in the config keys.
pub const REPRODUCER_ROLE: &str = "reproducer";

/// Config / environment key holding the reproducer model's provider id.
pub const REPRODUCER_PROVIDER_KEY: &str = "PERMAGENT_ROLE_REPRODUCER_PROVIDER";

/// Config / environment key holding the reproducer model's model id.
pub const REPRODUCER_MODEL_KEY: &str = "PERMAGENT_ROLE_REPRODUCER_MODEL";

/// The card metadata key the goal's generated reproducer record is kept under
/// (the dispatch brief, the review and the eval replay read it from there).
pub const GENERATED_REPRODUCER_CARD_KEY: &str = "generated_reproducer";

/// Model calls per goal. Two: the first draft, and one retry that is shown
/// why the first did not reproduce the issue. Agentless-style generation
/// discriminates in only about 20% of cases, so more calls per goal buy little
/// for the money; a second draft that sees the failure is the cheap part of
/// that range.
pub const REPRODUCER_MAX_ATTEMPTS: u32 = 2;

/// Enforced output-token cap of one generation call. A reproducer is one small
/// file; a paid reservation prices this cap, so it is a bound on the spend and
/// not only a hint. A reasoning model is held to its own reservation cap.
pub const REPRODUCER_MAX_OUTPUT_TOKENS: i32 = 2_048;

/// Seconds one generation call may take.
pub const REPRODUCER_CALL_TIMEOUT_SECS: u64 = 120;

/// Seconds one run of the generated file may take (a seed or a tip run).
pub const REPRODUCER_RUN_TIMEOUT_SECS: u64 = 90;

/// Seconds the whole step (generation attempts and their seed runs) may take
/// when it runs inside a worker's verify, which is blocked meanwhile.
pub const REPRODUCER_STEP_WALL_SECS: u64 = 240;

/// Tip runs per goal. Each worker verify runs the file once; the cap stops a
/// long, many-verify attempt from paying for it every time.
pub const REPRODUCER_MAX_TIP_RUNS_PER_GOAL: u32 = 8;

/// The scratch directory (relative to the worktree) the generated file lives
/// in. Excluded from git's view of the worktree, so a worker's `git add -A`
/// and the checkpoint never commit it.
pub const REPRODUCER_SCRATCH_DIR: &str = ".permagent-reproducer";

/// Exclude pattern installed for [`REPRODUCER_SCRATCH_DIR`].
const SCRATCH_EXCLUDE_PATTERN: &str = "/.permagent-reproducer/";

/// Seconds between bootstrap-readiness polls.
const BOOTSTRAP_POLL_SECS: u64 = 2;

/// Largest generated file the step will write, in bytes.
pub const REPRODUCER_MAX_FILE_BYTES: usize = 16_000;

/// Task text kept in the prompt, in characters.
pub const PROMPT_TASK_MAX_CHARS: usize = 6_000;
/// Scout files shown to the model.
pub const PROMPT_SCOUT_MAX_FILES: usize = 4;
/// Characters of each scout file shown.
pub const PROMPT_EXCERPT_MAX_CHARS: usize = 1_500;
/// Tree paths shown.
pub const PROMPT_TREE_MAX_PATHS: usize = 50;
/// Characters of a failed attempt's output shown on the retry.
pub const PROMPT_FAILURE_MAX_CHARS: usize = 1_200;
/// Characters of run output kept in the record.
pub const RECORD_OUTPUT_MAX_CHARS: usize = 600;

/// The reason on a record whose seed run could not be made at dispatch.
const SEED_TREE_MOVED: &str = "the worker changed the tree before the seed run could be made on it";

/// What the `reproducer` role is told: short and vendor-neutral.
pub const REPRODUCER_SYSTEM_PROMPT: &str = "You write one reproduction of a reported software \
bug. You are given the report, what it says should happen, and some of the project's files. \
Write ONE minimal, self-contained test file or script for the project's runner that FAILS on \
the code as it is now, because of the behaviour the report describes, and would PASS once the \
report is fixed. Follow the report's public operation sequence and cover each explicitly \
reported variant in that file. Assert the reported semantic result, not guessed details such as \
string qualification or import spelling unless the report requires them. Do not catch a failure \
or print instead of asserting: the file must exit non-zero when the bug is present. Import only what \
exists in the project or the standard library; never import a test helper you have not been \
shown. Reply with one line `PATH: <file name>` and then the file in one fenced code block. \
Nothing else.";

// --- the role -----------------------------------------------------------------

/// Pure: the reproducer model from a key reader. `Some` only when BOTH keys
/// are present and non-empty and the pair is one an in-process call can
/// enforce; a half-configured role is off, like every other role.
pub fn resolve_reproducer_model(read: impl Fn(&str) -> Option<String>) -> Option<RoleModel> {
    let non_empty = |key: &str| {
        read(key)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    };
    let mapping = RoleModel {
        provider: non_empty(REPRODUCER_PROVIDER_KEY)?,
        model: non_empty(REPRODUCER_MODEL_KEY)?,
    };
    role_model_is_enforceable(&mapping).then_some(mapping)
}

/// The configured reproducer model, from the global config (which reads the
/// environment first). `None` when unset: the step is off.
pub fn reproducer_model() -> Option<RoleModel> {
    let cfg = crate::config::Config::global();
    resolve_reproducer_model(|k| cfg.get_param::<String>(k).ok())
}

// --- what the step reads -----------------------------------------------------

/// The ecosystems the step can run a reproducer in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    Python,
    Node,
}

impl Lang {
    /// The file extension generated files get.
    pub fn extension(self) -> &'static str {
        match self {
            Lang::Python => ".py",
            Lang::Node => ".js",
        }
    }

    /// What the prompt names as the runner.
    pub fn runner_label(self) -> &'static str {
        match self {
            Lang::Python => "pytest, or a plain python script",
            Lang::Node => "a plain node script using the assert module",
        }
    }

    fn snippet_lang(self) -> SnippetLang {
        match self {
            Lang::Python => SnippetLang::Python,
            Lang::Node => SnippetLang::Js,
        }
    }

    fn from_snippet(lang: Option<SnippetLang>) -> Option<Self> {
        match lang? {
            SnippetLang::Python => Some(Lang::Python),
            SnippetLang::Js => Some(Lang::Node),
            SnippetLang::Shell => None,
        }
    }
}

/// The project's ecosystem by its marker files; `None` when the step has no
/// runner for it (the step is then skipped).
pub fn detect_lang(dir: &Path) -> Option<Lang> {
    if dir.join("package.json").exists() {
        return Some(Lang::Node);
    }
    [
        "pyproject.toml",
        "setup.py",
        "setup.cfg",
        "pytest.ini",
        "tox.ini",
        "requirements.txt",
    ]
    .iter()
    .any(|marker| dir.join(marker).exists())
    .then_some(Lang::Python)
}

/// X5b (b11: Django ships a `package.json`, so [`detect_lang`] chose JS for a
/// Python issue): the language the reproducer is written in. The hint paths'
/// ecosystem first, else the repo's primary ecosystem by source-file count
/// (Python before Node when both are named), and only when neither says, the
/// manifest check [`detect_lang`]. A repo whose ecosystem is Rust or Go has no
/// runner here (`None`), as before.
pub fn decide_lang(dir: &Path, hint: &[String]) -> Option<Lang> {
    let ecosystems = preferred_ecosystems(dir, hint);
    if ecosystems.contains(&worktree_env::Ecosystem::Python) {
        return Some(Lang::Python);
    }
    if ecosystems.contains(&worktree_env::Ecosystem::Node) {
        return Some(Lang::Node);
    }
    if !ecosystems.is_empty() {
        return None;
    }
    detect_lang(dir)
}

/// X5b (b11: "paid provider reservation requires a durable task identity"):
/// the session the reproducer's model call is accounted to. With a parent, a
/// hidden child `reproducer-step <goal id>` (created once per goal, found by
/// name afterwards) that inherits the parent's budget task at creation; with
/// none, today's parentless background session.
async fn accounting_session(
    manager: std::sync::Arc<crate::session::SessionManager>,
    parent_session_id: Option<&str>,
    goal_id: &str,
    worktree: &Path,
) -> anyhow::Result<crate::session::Session> {
    use crate::agents::reply_parts::AccountedFastCompletion;
    use crate::config::GooseMode;
    use crate::session::SessionType;

    let Some(parent) = parent_session_id.filter(|p| !p.is_empty()) else {
        return AccountedFastCompletion::ensure_background_session(manager, "reproducer-step")
            .await;
    };
    let name = accounting_session_name(goal_id);
    // The listing does not carry `parent_session_id`; match by name, then
    // confirm the parent on the full row (a same-named session under another
    // parent is another goal's, on another run).
    for listed in manager
        .list_sessions_by_types(&[SessionType::Hidden])
        .await?
        .into_iter()
        .filter(|session| session.name == name)
    {
        if let Ok(full) = manager.get_session(&listed.id, false).await {
            if full.parent_session_id.as_deref() == Some(parent) {
                return Ok(full);
            }
        }
    }
    manager
        .create_session_with_parent(
            Some(parent),
            worktree.to_path_buf(),
            name,
            SessionType::Hidden,
            GooseMode::Auto,
        )
        .await
}

fn accounting_session_name(goal_id: &str) -> String {
    format!("reproducer-step {goal_id}")
}

/// X5b: the session whose budget task the reproducer's call is billed under:
/// the worker's own session when known (it was created as a child of the
/// dispatching session, so it already carries the task identity and the
/// ledger attributes the call to the goal), else the dispatching session.
pub fn pick_accounting_parent(
    worker_session_id: Option<&str>,
    dispatching_session_id: Option<&str>,
) -> Option<String> {
    worker_session_id
        .filter(|id| !id.is_empty())
        .or(dispatching_session_id.filter(|id| !id.is_empty()))
        .map(str::to_string)
}

/// One scout ("Start here") file: its path and the start of its text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScoutFile {
    pub path: String,
    pub excerpt: String,
}

/// Everything the generation prompt is built from.
#[derive(Debug, Clone)]
pub struct ReproducerInputs {
    pub task_text: String,
    pub observable: IssueObservable,
    pub scout: Vec<ScoutFile>,
    pub lang: Lang,
    /// A sample of the seed tree's paths.
    pub tree: Vec<String>,
}

fn clip_head(text: &str, max: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= max {
        return text.to_string();
    }
    let cut: String = text.chars().take(max).collect();
    format!("{cut}\n[cut]")
}

fn clip_tail(text: &str, max: usize) -> String {
    let text = text.trim();
    let count = text.chars().count();
    if count <= max {
        return text.to_string();
    }
    let cut: String = text.chars().skip(count - max).collect();
    format!("[cut]\n{cut}")
}

/// Pure: the user prompt. Bounded: the task, at most
/// [`PROMPT_SCOUT_MAX_FILES`] excerpts, [`PROMPT_TREE_MAX_PATHS`] paths and
/// the previous attempt's output are each clipped. `previous_failure` is why
/// the last draft did not do.
pub fn build_prompt(inputs: &ReproducerInputs, previous_failure: Option<&str>) -> String {
    build_prompt_for(inputs, previous_failure, true)
}

/// What the prompt says about the runner for a Python reproducer when pytest
/// cannot be imported in the worktree's environment (lane V1, b12: Django's
/// venv had no pytest, so the pytest-shaped reproducer was `not_run`).
const PLAIN_PYTHON_RUNNER: &str = "a plain Python script run with `python3 <file>`. pytest is NOT \
installed here: do not import pytest and do not write test functions or classes. Use `assert` \
statements (at module level, or in a `main()` called under `if __name__ == \"__main__\":`) so \
the script exits non-zero when the bug is present and prints nothing needed otherwise";

/// [`build_prompt`] with the runner choice made: `pytest_available` false
/// swaps a Python reproducer's runner line for [`PLAIN_PYTHON_RUNNER`].
pub fn build_prompt_for(
    inputs: &ReproducerInputs,
    previous_failure: Option<&str>,
    pytest_available: bool,
) -> String {
    let mut out = format!(
        "Report:\n{}\n",
        clip_head(&inputs.task_text, PROMPT_TASK_MAX_CHARS)
    );
    let observable = &inputs.observable;
    for line in &observable.expected {
        out.push_str(&format!("\nExpected: {line}"));
    }
    for line in &observable.actual {
        out.push_str(&format!("\nReported: {line}"));
    }
    if !observable.entry_points.is_empty() {
        out.push_str(&format!(
            "\nNames the report calls: {}",
            observable.entry_points.join(", ")
        ));
    }
    if inputs.lang == Lang::Python && !pytest_available {
        out.push_str(&format!("\n\nRunner: {PLAIN_PYTHON_RUNNER}."));
    } else {
        out.push_str(&format!("\n\nRunner: {}.", inputs.lang.runner_label()));
    }
    if !inputs.scout.is_empty() {
        out.push_str("\n\nFiles likely involved:");
        for file in inputs.scout.iter().take(PROMPT_SCOUT_MAX_FILES) {
            out.push_str(&format!(
                "\n--- {}\n{}",
                file.path,
                clip_head(&file.excerpt, PROMPT_EXCERPT_MAX_CHARS)
            ));
        }
    }
    if !inputs.tree.is_empty() {
        out.push_str("\n\nSome paths in the project:");
        for path in inputs.tree.iter().take(PROMPT_TREE_MAX_PATHS) {
            out.push_str(&format!("\n{path}"));
        }
    }
    if let Some(failure) = previous_failure {
        out.push_str(&format!(
            "\n\nYour previous draft did not work: {}\nWrite a different file that fails on the \
             current code for the reason the report gives.",
            clip_tail(failure, PROMPT_FAILURE_MAX_CHARS)
        ));
    }
    out
}

// --- the file ----------------------------------------------------------------

/// A parsed model reply: the file name (no directories) and its text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratedFile {
    pub name: String,
    pub code: String,
}

impl GeneratedFile {
    /// Where the file lives, relative to the worktree.
    pub fn relative_path(&self) -> String {
        format!("{REPRODUCER_SCRATCH_DIR}/{}", self.name)
    }
}

static FENCE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)```[^\n]*\n(.*?)```").expect("static regex"));
static PATH_LINE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?im)^[\s#/*-]*path\s*[:=]\s*`?([^\s`]+)`?\s*$").expect("static regex")
});

/// A file name that is safe to write inside the scratch directory: the last
/// path component only, restricted to a plain character set, with the
/// ecosystem's extension.
fn sanitize_name(raw: Option<&str>, lang: Lang) -> String {
    let base = raw
        .and_then(|r| r.rsplit(['/', '\\']).next())
        .map(|b| {
            b.chars()
                .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
                .collect::<String>()
        })
        .map(|b| b.trim_start_matches('.').to_string())
        .filter(|b| !b.is_empty())
        .unwrap_or_else(|| "test_issue_reproducer".to_string());
    if base.ends_with(lang.extension()) {
        return base;
    }
    let stem = base.split('.').next().unwrap_or("test_issue_reproducer");
    format!("{stem}{}", lang.extension())
}

/// Pure: the file a model reply holds, or why it holds none. The first fenced
/// block is the file; the name comes from a `PATH:` line (or a first comment
/// line naming a path) and defaults to a fixed one.
pub fn parse_reply(reply: &str, lang: Lang) -> Result<GeneratedFile, String> {
    let code = FENCE_RE
        .captures(reply)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().trim_end().to_string())
        .ok_or_else(|| "the reply has no fenced code block".to_string())?;
    if code.trim().is_empty() {
        return Err("the fenced block is empty".to_string());
    }
    if code.len() > REPRODUCER_MAX_FILE_BYTES {
        return Err(format!(
            "the file is larger than {REPRODUCER_MAX_FILE_BYTES} bytes"
        ));
    }
    let raw = PATH_LINE_RE
        .captures(reply)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string());
    Ok(GeneratedFile {
        name: sanitize_name(raw.as_deref(), lang),
        code: format!("{code}\n"),
    })
}

/// The interpreter's search path for a reproducer run from the worktree root:
/// the checkout (and its `src/`) first, so the project under test is imported
/// from the tree being tested and not from another install.
const PYTHONPATH_PREFIX: &str = "PYTHONPATH=\"$PWD:$PWD/src${PYTHONPATH:+:$PYTHONPATH}\" ";

fn defines_tests(code: &str) -> bool {
    code.lines().any(|l| {
        l.starts_with("def test")
            || l.starts_with("async def test")
            || l.starts_with("class Test")
            || l.starts_with("import pytest")
    })
}

/// Pure: the shell command that runs `file` from the worktree root.
pub fn command_for(file: &GeneratedFile, lang: Lang) -> String {
    let path = file.relative_path();
    match lang {
        Lang::Python if defines_tests(&file.code) => {
            format!("{PYTHONPATH_PREFIX}python3 -m pytest -q -x -p no:cacheprovider {path}")
        }
        Lang::Python => format!("{PYTHONPATH_PREFIX}python3 {path}"),
        Lang::Node => format!("node {path}"),
    }
}

/// Lane V1: [`command_for`] when pytest may be unavailable: a Python
/// reproducer then always runs as a plain script (`python3 <file>`), never
/// through `-m pytest`.
pub fn command_for_runner(file: &GeneratedFile, lang: Lang, pytest_available: bool) -> String {
    if lang == Lang::Python && !pytest_available {
        return format!("{PYTHONPATH_PREFIX}python3 {}", file.relative_path());
    }
    command_for(file, lang)
}

/// Write `file` into the worktree's scratch directory, after making sure git
/// does not see that directory (the exclude is installed first, so the file is
/// never even briefly untracked-and-visible).
pub fn write_scratch(worktree: &Path, file: &GeneratedFile) -> Result<(), String> {
    worktree_env::install_env_excludes(worktree, &[SCRATCH_EXCLUDE_PATTERN])?;
    let dir = worktree.join(REPRODUCER_SCRATCH_DIR);
    std::fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let path = dir.join(&file.name);
    std::fs::write(&path, &file.code).map_err(|e| format!("write {}: {e}", path.display()))
}

/// Remove the scratch file (a reproducer that did not validate is not shown
/// to the worker).
pub fn remove_scratch(worktree: &Path, file: &GeneratedFile) {
    let _ = std::fs::remove_file(worktree.join(file.relative_path()));
}

// --- runs ----------------------------------------------------------------------

/// How a run of the generated file ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunEnd {
    /// It exited (`None`: by a signal).
    Exited(Option<i32>),
    TimedOut,
    /// It could not start (a missing interpreter, a spawn error).
    Unavailable(String),
}

/// What one run observed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunObservation {
    pub end: RunEnd,
    pub output: String,
}

/// What a run says about the reproducer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunClass {
    /// It failed in a way that can be the issue's behaviour.
    Fails(String),
    /// It passed.
    Passes(String),
    /// The environment, not the code, stopped it (a missing interpreter or
    /// dependency, a runner that would not start).
    Environment(String),
    /// The file itself is broken: a syntax, name, import or fixture error, or
    /// nothing was collected. Says nothing about the issue.
    BadFile(String),
    /// It did not finish.
    NoResult(String),
}

static BAD_FILE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?m)^(?:E\s+)?(?:SyntaxError|IndentationError|NameError|ImportError|ModuleNotFoundError|ReferenceError)\b|SyntaxError|IndentationError|fixture '[^']*' not found|collected 0 items|no tests ran|unrecognized arguments|Cannot find module",
    )
    .expect("static regex")
});

fn first_matching_line(output: &str) -> String {
    BAD_FILE_RE
        .find(output)
        .and_then(|m| output.get(m.start()..).and_then(|s| s.lines().next()))
        .unwrap_or("")
        .trim()
        .chars()
        .take(200)
        .collect()
}

/// Pure over the run (and `dir`, which the environment rules read): what a
/// run of the generated file says. An environment-class failure and a broken
/// file are never a reproduction.
pub fn classify_run(obs: &RunObservation, lang: Lang, dir: Option<&Path>) -> RunClass {
    let code = match &obs.end {
        RunEnd::TimedOut => return RunClass::NoResult("it timed out".to_string()),
        RunEnd::Unavailable(why) => return RunClass::Environment(why.clone()),
        RunEnd::Exited(None) => {
            return RunClass::NoResult(
                "it terminated without a normal exit status (signal)".to_string(),
            );
        }
        RunEnd::Exited(code) => *code,
    };
    if code == Some(0) {
        return RunClass::Passes(obs.output.clone());
    }
    let program = match lang {
        Lang::Python => "python3",
        Lang::Node => "node",
    };
    if let Some(reason) = environment_block_reason(code, &obs.output, Some(program), dir) {
        return RunClass::Environment(reason);
    }
    if code == Some(5) || BAD_FILE_RE.is_match(&obs.output) {
        return RunClass::BadFile(first_matching_line(&obs.output));
    }
    RunClass::Fails(obs.output.clone())
}

// --- the host seam -------------------------------------------------------------

/// What one generation call returned.
#[derive(Debug, Clone, Default)]
pub struct Generation {
    pub text: String,
    /// `provider/model` that answered.
    pub model: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
}

/// Everything the step does that touches the world. Scripted in tests.
#[async_trait]
pub trait ReproducerHost: Send + Sync {
    /// One model call.
    async fn generate(&self, system: &str, prompt: &str) -> Result<Generation, String>;
    /// Lane V1: whether pytest can be imported in the environment the file
    /// runs in. Defaults to true (the pytest shape); [`LiveHost`] probes.
    async fn pytest_importable(&self) -> bool {
        true
    }
    /// Put the file where it is run.
    fn install(&self, file: &GeneratedFile) -> Result<(), String>;
    /// Take the file away again.
    fn discard(&self, file: &GeneratedFile);
    /// Run `command` on the SEED tree. `Err(SEED_TREE_MOVED)`-class errors
    /// defer the run; any other `Err` is a baseline that could not be set up.
    async fn run_seed(&self, command: &str) -> Result<RunObservation, String>;
    /// Run `command` on the tree as it is (a candidate tip).
    async fn run_tip(&self, command: &str) -> RunObservation;
}

/// What the generate-and-validate loop produced.
#[derive(Debug, Clone)]
pub struct StepResult {
    pub record: IssueReproducerRecord,
    /// The file is written and ready, but the seed run could not be made on
    /// an unchanged tree: it is left for the first verify.
    pub deferred_seed: bool,
}

fn record_output(output: &str) -> String {
    clip_tail(output, RECORD_OUTPUT_MAX_CHARS)
}

/// What to do after a seed run.
enum SeedStep {
    /// Seed-FAIL: validated at the seed.
    Validated,
    /// Try another draft, shown `why`.
    Retry(String),
    /// Give up; the record holds why.
    Stop,
}

fn apply_seed_class(record: &mut IssueReproducerRecord, class: RunClass) -> SeedStep {
    match class {
        RunClass::Fails(output) => {
            record.seed_validated = true;
            record.baseline_output = record_output(&output);
            record.why = Some(
                "validated on the seed (it fails there); not yet run at a candidate tip"
                    .to_string(),
            );
            SeedStep::Validated
        }
        RunClass::Passes(output) => {
            let shown = record_output(&output);
            record.why = Some(format!(
                "does not reproduce: the generated file passes on the seed tree ({})",
                if shown.is_empty() {
                    "no output".to_string()
                } else {
                    shown.clone()
                }
            ));
            SeedStep::Retry(format!(
                "it PASSED on the current code, so it does not reproduce the report. Its \
                 output was: {}",
                if shown.is_empty() {
                    "(none)".to_string()
                } else {
                    shown
                }
            ))
        }
        RunClass::BadFile(line) => {
            record.why = Some(format!(
                "environment: the generated file could not run (syntax, name or import error): \
                 {line}"
            ));
            SeedStep::Retry(format!("it did not run at all: {line}"))
        }
        RunClass::Environment(reason) => {
            record.why = Some(format!("environment: {reason}"));
            SeedStep::Stop
        }
        RunClass::NoResult(reason) => {
            record.why = Some(format!(
                "the generated file's seed run did not finish: {reason}"
            ));
            SeedStep::Stop
        }
    }
}

/// Generate a reproducer, write it, run it on the seed, and retry once with
/// the failure in the prompt. Returns the record: `seed_validated` when it
/// fails on the seed for the issue's reason, otherwise `NotRun` with why.
pub async fn generate_and_validate(
    host: &dyn ReproducerHost,
    inputs: &ReproducerInputs,
    max_attempts: u32,
    dir: Option<&Path>,
) -> StepResult {
    let mut record = IssueReproducerRecord::generated("no attempt was made");
    record.lang = Some(inputs.lang.snippet_lang());
    let mut previous: Option<String> = None;
    // Lane V1 (b12): probed once, before any draft; false asks for a plain
    // script and runs it with `python3 <file>`.
    let pytest_available = inputs.lang != Lang::Python || host.pytest_importable().await;
    for attempt in 1..=max_attempts.max(1) {
        let prompt = build_prompt_for(inputs, previous.as_deref(), pytest_available);
        let generation = match host.generate(REPRODUCER_SYSTEM_PROMPT, &prompt).await {
            Ok(g) => g,
            Err(why) => {
                record.why = Some(format!("the model call failed: {why}"));
                break;
            }
        };
        record.attempts = attempt;
        record.input_tokens += generation.input_tokens;
        record.output_tokens += generation.output_tokens;
        if !generation.model.is_empty() {
            record.model = Some(generation.model.clone());
        }
        let file = match parse_reply(&generation.text, inputs.lang) {
            Ok(file) => file,
            Err(why) => {
                record.why = Some(format!("the model's reply held no usable file: {why}"));
                previous = Some(format!("your reply held no usable file ({why})"));
                continue;
            }
        };
        if !pytest_available && defines_tests(&file.code) {
            let why = "it is written for pytest, which is not installed here";
            record.why = Some(format!("the model's draft needs pytest: {why}"));
            previous = Some(format!(
                "{why}; write a plain script with assert statements that exits non-zero when \
                 the bug is present"
            ));
            continue;
        }
        let command = command_for_runner(&file, inputs.lang, pytest_available);
        record.file = Some(file.relative_path());
        record.command = Some(command.clone());
        record.code = Some(file.code.clone());
        if let Err(why) = host.install(&file) {
            record.why = Some(format!("the reproducer file could not be written: {why}"));
            break;
        }
        if let Some(why) = dir.and_then(|dir| recorded_file_integrity_reason(&record, dir)) {
            record.why = Some(why);
            break;
        }
        let observation = match host.run_seed(&command).await {
            Ok(o) => o,
            Err(why) if why == SEED_TREE_MOVED => {
                record.why = Some(SEED_TREE_MOVED.to_string());
                return StepResult {
                    record,
                    deferred_seed: true,
                };
            }
            Err(why) => {
                host.discard(&file);
                record.why = Some(format!("the seed run could not be set up: {why}"));
                break;
            }
        };
        if let Some(why) = dir.and_then(|dir| recorded_file_integrity_reason(&record, dir)) {
            record.why = Some(why);
            break;
        }
        match apply_seed_class(&mut record, classify_run(&observation, inputs.lang, dir)) {
            SeedStep::Validated => {
                return StepResult {
                    record,
                    deferred_seed: false,
                }
            }
            SeedStep::Retry(why) => {
                host.discard(&file);
                previous = Some(why);
            }
            SeedStep::Stop => {
                host.discard(&file);
                break;
            }
        }
    }
    record.file = None;
    record.command = None;
    record.code = None;
    StepResult {
        record,
        deferred_seed: false,
    }
}

/// The seed run of a reproducer that was written but not yet run on the seed
/// (the dispatch-time run was deferred). No model call.
pub async fn seed_run_only(
    host: &dyn ReproducerHost,
    record: &IssueReproducerRecord,
    dir: Option<&Path>,
) -> IssueReproducerRecord {
    let mut record = record.clone();
    record.seed_validated = false;
    record.candidate_content_hash = None;
    record.baseline_output.clear();
    record.current_output.clear();
    record.status = IssueReproducerStatus::NotRun;
    let (Some(lang), Some(command)) = (Lang::from_snippet(record.lang), record.command.clone())
    else {
        return record;
    };
    if let Some(why) = dir.and_then(|dir| recorded_file_integrity_reason(&record, dir)) {
        record.why = Some(why);
        return record;
    }
    match host.run_seed(&command).await {
        Ok(observation) => {
            if let Some(why) = dir.and_then(|dir| recorded_file_integrity_reason(&record, dir)) {
                record.why = Some(why);
                return record;
            }
            let class = classify_run(&observation, lang, dir);
            match apply_seed_class(&mut record, class) {
                SeedStep::Validated => {}
                SeedStep::Retry(_) | SeedStep::Stop => {
                    record.file = None;
                    record.command = None;
                    record.code = None;
                }
            }
        }
        Err(why) => {
            record.why = Some(format!("the seed run could not be set up: {why}"));
            record.file = None;
            record.command = None;
            record.code = None;
        }
    }
    record
}

/// Run a seed-validated reproducer on the tree as it is now (a candidate tip)
/// and say what that means: PASS is `Differs` (the change fixes what the file
/// shows), FAIL is `Unchanged`; a run that could not tell (environment, a
/// broken file, a timeout) is `NotRun` with its reason, and the record stays
/// seed-validated for the next tip.
pub async fn validate_at_tip(
    host: &dyn ReproducerHost,
    record: &IssueReproducerRecord,
    dir: Option<&Path>,
) -> IssueReproducerRecord {
    let mut record = record.clone();
    let (Some(lang), Some(command), true) = (
        Lang::from_snippet(record.lang),
        record.command.clone(),
        record.seed_validated,
    ) else {
        return record;
    };
    // A previous tip's output is not evidence about this execution. In
    // particular, an unavailable run must not retain a prior PASS transcript.
    record.current_output.clear();
    record.status = IssueReproducerStatus::NotRun;
    record.candidate_content_hash = None;
    if let Some(why) = dir.and_then(|dir| recorded_file_integrity_reason(&record, dir)) {
        record.why = Some(why);
        return record;
    }
    let before = dir.and_then(reproducer_candidate_hash);
    let observation = host.run_tip(&command).await;
    if let Some(why) = dir.and_then(|dir| recorded_file_integrity_reason(&record, dir)) {
        record.why = Some(why);
        return record;
    }
    match classify_run(&observation, lang, dir) {
        RunClass::Passes(output) => {
            record.status = IssueReproducerStatus::Differs;
            record.current_output = record_output(&output);
            record.why = None;
        }
        RunClass::Fails(output) => {
            record.status = IssueReproducerStatus::Unchanged;
            record.current_output = record_output(&output);
            record.why = None;
        }
        RunClass::Environment(why) | RunClass::BadFile(why) | RunClass::NoResult(why) => {
            record.status = IssueReproducerStatus::NotRun;
            record.why = Some(format!(
                "the validated reproducer could not run at this tip: {why}"
            ));
        }
    }
    record.bind_candidate_run(before, dir.and_then(reproducer_candidate_hash));
    record
}

/// Seed validation belongs to the stored script, not to a mutable filename.
/// Do not execute a replacement or overwrite it with the trusted text: leave
/// the mismatch visible, and require the original check to be restored.
fn recorded_file_integrity_reason(record: &IssueReproducerRecord, dir: &Path) -> Option<String> {
    let (Some(file), Some(code)) = (record.file.as_deref(), record.code.as_deref()) else {
        return Some("the validated reproducer has no recorded file or code".into());
    };
    let relative = Path::new(file);
    let safe_path = relative
        .file_name()
        .is_some_and(|name| relative == Path::new(REPRODUCER_SCRATCH_DIR).join(name));
    if !safe_path {
        return Some("the recorded reproducer path is outside its scratch directory".into());
    }
    let path = dir.join(relative);
    let regular_file =
        std::fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.file_type().is_file());
    let regular_parent = std::fs::symlink_metadata(dir.join(REPRODUCER_SCRATCH_DIR))
        .is_ok_and(|metadata| metadata.file_type().is_dir());
    if !regular_file || !regular_parent {
        return Some("the validated reproducer file is missing or redirected".into());
    }
    match std::fs::read(&path) {
        Ok(bytes) if bytes == code.as_bytes() => None,
        _ => Some("the reproducer file differs from the script validated on the seed".into()),
    }
}

/// Restore a removed host check, but never follow a redirected scratch path
/// or replace a worker's changed file. The caller still validates its bytes.
fn restore_missing_recorded_file(
    dir: &Path,
    record: &IssueReproducerRecord,
) -> Option<GeneratedFile> {
    let (file, code) = (record.file.as_deref()?, record.code.as_deref()?);
    let relative = Path::new(file);
    let name = relative.file_name()?.to_str()?;
    if relative != Path::new(REPRODUCER_SCRATCH_DIR).join(name) {
        return None;
    }
    match std::fs::symlink_metadata(dir.join(REPRODUCER_SCRATCH_DIR)) {
        Ok(metadata) if !metadata.file_type().is_dir() => return None,
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return None,
        _ => {}
    }
    match std::fs::symlink_metadata(dir.join(relative)) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        _ => return None,
    }
    let generated = GeneratedFile {
        name: name.to_string(),
        code: code.to_string(),
    };
    write_scratch(dir, &generated).ok()?;
    Some(generated)
}

// --- the brief -----------------------------------------------------------------

/// Pure: the section a worker brief carries for a goal whose card holds a
/// seed-validated generated reproducer, or `None`. `meta` is the goal card's
/// metadata. The dispatch brief builders call this.
pub fn brief_section(meta: &Value) -> Option<String> {
    let record: IssueReproducerRecord =
        serde_json::from_value(meta.get(GENERATED_REPRODUCER_CARD_KEY)?.clone()).ok()?;
    if !record.seed_validated {
        return None;
    }
    let (file, command) = (record.file.clone()?, record.command.clone()?);
    let mut section = format!(
        "A reproducer the host verified fails today (it fails on the unmodified code): `{file}`. \
         Run it with `{command}`. The issue is fixed when it passes. It is a scratch file kept \
         out of git: do not copy it into the repository, and write your own regression test as \
         usual."
    );
    // Lane R2: the seed output travels with the path, so the worker never has
    // to look for it.
    if let Some(context) = reproducer_context(&record) {
        section.push_str(&format!("\n\n{context}"));
    }
    Some(section)
}

/// Lines of a reproducer's seed / tip output a brief quotes.
pub const REPRODUCER_CONTEXT_OUTPUT_LINES: usize = 30;

/// The sentence every reproducer brief carries (Lane R2).
pub const REPRODUCER_GIVEN_HERE: &str =
    "The reproducer and its outputs are given here; do not search the machine for them.";

fn first_lines(output: &str, max: usize) -> String {
    let lines: Vec<&str> = output.trim().lines().collect();
    let mut out = lines
        .iter()
        .take(max)
        .copied()
        .collect::<Vec<_>>()
        .join("\n");
    if lines.len() > max {
        out.push_str(&format!("\n... ({} more lines)", lines.len() - max));
    }
    out
}

/// Lane R2 (review 2026-10-04, b26 sympy-13031): the reproducer's script path,
/// its command and the first ~30 lines of its seed and tip output, with the
/// sentence that stops the worker searching the machine for them. The worker
/// there was told only "its output is unchanged", went through the run
/// directory for the reproducer and was rejected by `no_history_reads`.
/// `None` when the record carries neither a script, a command nor any output
/// (a reproducer that never ran).
pub fn reproducer_context(record: &IssueReproducerRecord) -> Option<String> {
    let (seed, tip) = (record.baseline_output.trim(), record.current_output.trim());
    if record.file.is_none() && record.command.is_none() && seed.is_empty() && tip.is_empty() {
        return None;
    }
    let mut out = String::from("The reproducer:");
    out.push_str(&format!(
        "\n- script: {}",
        record.file.as_deref().map_or_else(
            || "the issue's own snippet, shown in the task text".to_string(),
            |f| format!("`{f}`")
        )
    ));
    out.push_str(&format!(
        "\n- command: {}",
        record
            .command
            .as_deref()
            .map_or_else(|| "run by the host".to_string(), |c| format!("`{c}`"))
    ));
    for (label, text) in [
        ("seed (unmodified code)", seed),
        ("tip (this candidate)", tip),
    ] {
        if text.is_empty() {
            out.push_str(&format!("\n- output at the {label}: (none recorded)"));
        } else {
            out.push_str(&format!(
                "\n- output at the {label}:\n```\n{}\n```",
                first_lines(text, REPRODUCER_CONTEXT_OUTPUT_LINES)
            ));
        }
    }
    out.push_str(&format!("\n{REPRODUCER_GIVEN_HERE}"));
    Some(out)
}

// --- the live host -------------------------------------------------------------

/// How the live host makes a seed run.
#[derive(Debug, Clone)]
enum SeedMode {
    /// At dispatch: the tree must still be the seed. Run as it is, and defer
    /// when the tree is not the seed tree recorded at the start.
    AsIs { seed_tree: String },
    /// In a verify (the worker is blocked): restore the worker's changed files
    /// to the baseline around the run.
    Baseline,
}

struct LiveHost {
    worktree: PathBuf,
    role: RoleModel,
    login_path: Option<String>,
    seed_mode: SeedMode,
    /// X5b: the session the model call is accounted under (see
    /// [`pick_accounting_parent`]), and the goal it is attributed to.
    parent_session_id: Option<String>,
    goal_id: String,
}

fn bounded_model_config(mut config: crate::model::ModelConfig) -> crate::model::ModelConfig {
    let cap = if config.is_reasoning_model() {
        i32::try_from(crate::cost_router::reservation::output_reservation_cap(
            &config,
        ))
        .unwrap_or(REPRODUCER_MAX_OUTPUT_TOKENS)
    } else {
        REPRODUCER_MAX_OUTPUT_TOKENS
    };
    let output = config
        .max_tokens
        .filter(|t| *t > 0)
        .map_or(cap, |t| t.min(cap));
    config.max_tokens = Some(output);
    config
}

pub(crate) async fn call_model(
    role: &RoleModel,
    system: &str,
    prompt: &str,
    parent_session_id: Option<&str>,
    goal_id: &str,
    worktree: &Path,
) -> Result<Generation, String> {
    // The critic, the pairwise selector and the reproducer step share this
    // call; their ledger rows keep `verification`. Which workflow step a call
    // belongs to is recorded by `cost_ledger.step_id` (the step journal), not
    // by purpose.
    call_model_with_purpose(
        role,
        system,
        prompt,
        parent_session_id,
        goal_id,
        worktree,
        crate::session::session_manager::CallPurpose::Verification,
    )
    .await
}

/// [`call_model`] with the ledger purpose the caller's call stands for.
pub(crate) async fn call_model_with_purpose(
    role: &RoleModel,
    system: &str,
    prompt: &str,
    parent_session_id: Option<&str>,
    goal_id: &str,
    worktree: &Path,
    purpose: crate::session::session_manager::CallPurpose,
) -> Result<Generation, String> {
    use crate::agents::reply_parts::{AccountedFastCompletion, FastModelPolicy};
    use crate::conversation::message::Message;
    use crate::session::SessionManager;

    let config = crate::model::ModelConfig::new(&role.model)
        .map(|c| bounded_model_config(c.with_canonical_limits(&role.provider)))
        .map_err(|e| format!("no model config for {}/{}: {e}", role.provider, role.model))?;
    let provider = crate::providers::create(&role.provider, config, Vec::new())
        .await
        .map_err(|e| format!("could not create {}/{}: {e}", role.provider, role.model))?;
    let manager = std::sync::Arc::new(SessionManager::instance());
    let session = accounting_session(
        std::sync::Arc::clone(&manager),
        parent_session_id,
        goal_id,
        worktree,
    )
    .await
    .map_err(|e| format!("no accounting session: {e}"))?;
    let messages = [Message::user().with_text(prompt)];
    let call = AccountedFastCompletion::complete_fast_accounted_with_purpose(
        manager,
        session,
        provider,
        system,
        &messages,
        &[],
        false,
        // The caller's purpose: a check of other work (`Verification`).
        purpose,
        // The role was configured for this model: never swapped for the
        // provider's fast one.
        FastModelPolicy::KeepRequestedModel,
    );
    // Critic, pairwise-selection and reproducer calls are optional evidence:
    // a refused reservation (including a retry) must not stop the worker's run.
    // Keep the scope around the whole accounted future so refused calls still
    // release their local holds and return the optional-call refusal marker.
    let call = crate::cost_router::spend_governor::optional_call(call);
    let (response, usage) =
        tokio::time::timeout(Duration::from_secs(REPRODUCER_CALL_TIMEOUT_SECS), call)
            .await
            .map_err(|_| format!("the call did not answer in {REPRODUCER_CALL_TIMEOUT_SECS}s"))?
            .map_err(|e| e.to_string())?;
    Ok(Generation {
        text: response.as_concat_text(),
        model: format!("{}/{}", role.provider, role.model),
        input_tokens: usage.usage.input_tokens.unwrap_or(0).max(0) as u64,
        output_tokens: usage.usage.output_tokens.unwrap_or(0).max(0) as u64,
    })
}

async fn tree_hash_of(dir: &Path) -> String {
    let dir = dir.to_path_buf();
    tokio::task::spawn_blocking(move || reproducer_candidate_hash(&dir).unwrap_or_default())
        .await
        .unwrap_or_default()
}

#[async_trait]
impl ReproducerHost for LiveHost {
    async fn pytest_importable(&self) -> bool {
        let (dir, login_path) = (self.worktree.clone(), self.login_path.clone());
        tokio::task::spawn_blocking(move || pytest_importable(&dir, login_path.as_deref()))
            .await
            .unwrap_or(true)
    }

    async fn generate(&self, system: &str, prompt: &str) -> Result<Generation, String> {
        call_model_with_purpose(
            &self.role,
            system,
            prompt,
            self.parent_session_id.as_deref(),
            &self.goal_id,
            &self.worktree,
            crate::session::session_manager::CallPurpose::Verification,
        )
        .await
    }

    fn install(&self, file: &GeneratedFile) -> Result<(), String> {
        write_scratch(&self.worktree, file)
    }

    fn discard(&self, file: &GeneratedFile) {
        remove_scratch(&self.worktree, file);
    }

    async fn run_seed(&self, command: &str) -> Result<RunObservation, String> {
        match &self.seed_mode {
            SeedMode::AsIs { seed_tree } => {
                if seed_tree.is_empty() || tree_hash_of(&self.worktree).await != *seed_tree {
                    return Err(SEED_TREE_MOVED.to_string());
                }
                let observation = run_generated_reproducer(
                    &self.worktree,
                    command,
                    REPRODUCER_RUN_TIMEOUT_SECS,
                    self.login_path.as_deref(),
                )
                .await;
                if tree_hash_of(&self.worktree).await != *seed_tree {
                    return Err(SEED_TREE_MOVED.to_string());
                }
                Ok(observation)
            }
            SeedMode::Baseline => {
                run_generated_reproducer_on_baseline(
                    &self.worktree,
                    command,
                    REPRODUCER_RUN_TIMEOUT_SECS,
                    self.login_path.as_deref(),
                )
                .await
            }
        }
    }

    async fn run_tip(&self, command: &str) -> RunObservation {
        run_generated_reproducer(
            &self.worktree,
            command,
            REPRODUCER_RUN_TIMEOUT_SECS,
            self.login_path.as_deref(),
        )
        .await
    }
}

// --- dispatch and verify hooks --------------------------------------------------

/// A step left for the first verify (the worker is blocked then, so the
/// worker's changed files can be restored to the baseline around a run).
enum Stage {
    /// The bootstrap was still running at dispatch: nothing is generated yet.
    Generate(ReproducerInputs),
    /// Generated and written, but the dispatch-time seed run was not made on
    /// an unchanged tree.
    SeedRun(IssueReproducerRecord),
}

struct Pending {
    worktree: PathBuf,
    role: RoleModel,
    stage: Stage,
    parent_session_id: Option<String>,
}

static PENDING: LazyLock<Mutex<HashMap<String, Pending>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

static TIP_RUNS: LazyLock<Mutex<HashMap<String, u32>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Remember `record` for the goal and write it to the card.
async fn publish(goal_id: &str, record: IssueReproducerRecord) {
    note_generated_reproducer(goal_id, record.clone());
    let Ok(pool) = crate::session::SessionManager::instance()
        .pool_clone()
        .await
    else {
        return;
    };
    let patch = serde_json::json!({
        GENERATED_REPRODUCER_CARD_KEY: serde_json::to_value(&record).unwrap_or(Value::Null)
    });
    if let Err(error) = crate::cards::merge_card_metadata(&pool, goal_id, patch, false).await {
        tracing::warn!(
            target: "permagentd::brain",
            goal_id = %goal_id,
            "the generated_reproducer record could not be written: {error}"
        );
    }
}

/// G1b: the `Reproduce` step's `end` line for a reproducer step that just
/// produced `record`. Cost is the step's own ledger rows (its model calls were
/// awaited inside the step's scope). A step that made no model call
/// (`record.attempts == 0`: a bootstrap failure or a pending wait) still closes
/// its start line, with `not_validated` and no attributed cost. The detail is
/// the call count only - never the record's free-text `why`.
async fn journal_reproduce_step(
    step: &super::step_journal::StepHandle,
    record: &IssueReproducerRecord,
) {
    use super::step_journal as sj;
    let outcome = if record.attempts == 0 {
        sj::StepOutcome::NotValidated
    } else {
        match super::routing_shadow::reproducer_label(record) {
            "validated_pass" => sj::StepOutcome::ValidatedPass,
            "validated_fail" => sj::StepOutcome::ValidatedFail,
            _ => sj::StepOutcome::NotValidated,
        }
    };
    sj::end(
        step,
        sj::StepRecord::new(sj::StepType::Reproduce, outcome)
            .with_detail(&format!("model_calls={}", record.attempts)),
    )
    .await;
}

enum BootstrapState {
    Ready,
    Failed(String),
    Pending,
}

async fn wait_for_bootstrap(worktree: &Path, grace_secs: u64) -> BootstrapState {
    let Some(run_id) = worktree_env::goal_worktree_run_id(worktree) else {
        return BootstrapState::Ready;
    };
    let deadline = Instant::now() + Duration::from_secs(grace_secs);
    loop {
        match worktree_env::environment_readiness(&run_id, None) {
            EnvironmentReadiness::Installing => {}
            EnvironmentReadiness::Failed(why) | EnvironmentReadiness::FailedRetryable(why) => {
                return BootstrapState::Failed(why)
            }
            EnvironmentReadiness::NotAttempted
            | EnvironmentReadiness::Ready
            | EnvironmentReadiness::Skipped(_) => return BootstrapState::Ready,
        }
        if Instant::now() >= deadline {
            return BootstrapState::Pending;
        }
        tokio::time::sleep(Duration::from_secs(BOOTSTRAP_POLL_SECS)).await;
    }
}

/// The scout files' excerpts and a sample of the tree, read from `worktree`.
fn read_context(worktree: &Path, hint: &[String]) -> (Vec<ScoutFile>, Vec<String>) {
    let mut scout = Vec::new();
    for path in hint.iter().take(PROMPT_SCOUT_MAX_FILES) {
        let rel = Path::new(path);
        if rel.is_absolute()
            || rel
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            continue;
        }
        if let Ok(bytes) = std::fs::read(worktree.join(rel)) {
            let text = String::from_utf8_lossy(&bytes);
            scout.push(ScoutFile {
                path: path.clone(),
                excerpt: text.chars().take(PROMPT_EXCERPT_MAX_CHARS).collect(),
            });
        }
    }
    let listed = std::process::Command::new("git")
        .arg("-C")
        .arg(worktree)
        .args(["ls-files"])
        .stdin(std::process::Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    let hint_dirs: Vec<&str> = hint
        .iter()
        .map(|p| p.rsplit_once('/').map_or("", |(d, _)| d))
        .collect();
    let mut tree: Vec<String> = listed
        .lines()
        .filter(|l| {
            let dir = l.rsplit_once('/').map_or("", |(d, _)| d);
            hint_dirs.contains(&dir) || !l.contains('/')
        })
        .take(PROMPT_TREE_MAX_PATHS)
        .map(str::to_string)
        .collect();
    tree.sort();
    (scout, tree)
}

/// The reason a goal gets no step, when it gets none by design: its issue
/// ships a snippet the host can run (the existing reproducer path answers).
fn has_runnable_snippet(observable: &IssueObservable) -> bool {
    observable
        .reproducers
        .iter()
        .any(|s| reproducer_command(s).is_ok())
}

/// R3: at goal dispatch, in the background, generate and seed-validate a
/// reproducer for an issue that ships no runnable snippet. Returns at once;
/// the bootstrap wait, the model call, the seed run, the card write and the
/// goal's record all happen on the spawned task. `None` (nothing started) when
/// the role is unset, the issue has a runnable snippet, or the project's
/// ecosystem has no runner here. `hint` is the map/scout's file list, which
/// also decides the language (X5b, [`decide_lang`]). `parent_session_id` is the
/// session the model call is accounted under ([`pick_accounting_parent`]);
/// `None` keeps the parentless background session.
pub fn spawn_dispatch_reproducer(
    card_id: String,
    worktree: PathBuf,
    task_text: String,
    hint: Vec<String>,
    parent_session_id: Option<String>,
) -> Option<tokio::task::JoinHandle<()>> {
    let role = reproducer_model()?;
    let observable = extract_issue_observable(&task_text);
    if has_runnable_snippet(&observable) {
        return None;
    }
    let Some(lang) = decide_lang(&worktree, &hint) else {
        note_generated_reproducer(
            &card_id,
            IssueReproducerRecord::generated(
                "no generated reproducer: the project's ecosystem has no runner for one here",
            ),
        );
        return None;
    };
    Some(tokio::spawn(async move {
        run_at_dispatch(
            card_id,
            worktree,
            task_text,
            observable,
            hint,
            lang,
            role,
            parent_session_id,
        )
        .await;
    }))
}

#[allow(clippy::too_many_arguments)]
async fn run_at_dispatch(
    goal_id: String,
    worktree: PathBuf,
    task_text: String,
    observable: IssueObservable,
    hint: Vec<String>,
    lang: Lang,
    role: RoleModel,
    parent_session_id: Option<String>,
) {
    let (scout, tree) = {
        let (wt, hint) = (worktree.clone(), hint.clone());
        tokio::task::spawn_blocking(move || read_context(&wt, &hint))
            .await
            .unwrap_or_default()
    };
    let inputs = ReproducerInputs {
        task_text,
        observable,
        scout,
        lang,
        tree,
    };
    match wait_for_bootstrap(
        &worktree,
        super::baseline_tests::BASELINE_BOOTSTRAP_GRACE_SECS,
    )
    .await
    {
        BootstrapState::Failed(why) => {
            publish(
                &goal_id,
                IssueReproducerRecord::generated(format!("bootstrap_failed: {why}")),
            )
            .await;
            return;
        }
        BootstrapState::Pending => {
            publish(
                &goal_id,
                IssueReproducerRecord::generated(
                    "bootstrap_pending: the generated reproducer waits for the first verify",
                ),
            )
            .await;
            if let Ok(mut pending) = PENDING.lock() {
                pending.insert(
                    goal_id,
                    Pending {
                        worktree,
                        role,
                        stage: Stage::Generate(inputs),
                        parent_session_id,
                    },
                );
            }
            return;
        }
        BootstrapState::Ready => {}
    }
    // G1b: the first-draft reproducer run is a `Reproduce` step.
    let step = super::step_journal::begin(
        super::step_journal::StepRecord::new_start(super::step_journal::StepType::Reproduce)
            .with_goal(&goal_id)
            .with_session(parent_session_id.as_deref())
            .with_role(REPRODUCER_ROLE)
            .with_model(&role.provider, &role.model),
    );
    let host = LiveHost {
        seed_mode: SeedMode::AsIs {
            seed_tree: tree_hash_of(&worktree).await,
        },
        worktree: worktree.clone(),
        role: role.clone(),
        login_path: None,
        parent_session_id: parent_session_id.clone(),
        goal_id: goal_id.clone(),
    };
    let result = match step
        .scope(tokio::time::timeout(
            Duration::from_secs(REPRODUCER_STEP_WALL_SECS),
            generate_and_validate(
                &host,
                &inputs,
                REPRODUCER_MAX_ATTEMPTS,
                Some(worktree.as_path()),
            ),
        ))
        .await
    {
        Ok(result) => result,
        Err(_) => StepResult {
            record: IssueReproducerRecord::generated(format!(
                "the step did not finish in {REPRODUCER_STEP_WALL_SECS}s"
            )),
            deferred_seed: false,
        },
    };
    journal_reproduce_step(&step, &result.record).await;
    if result.deferred_seed {
        if let Ok(mut pending) = PENDING.lock() {
            pending.insert(
                goal_id.clone(),
                Pending {
                    worktree,
                    role,
                    stage: Stage::SeedRun(result.record.clone()),
                    parent_session_id,
                },
            );
        }
    }
    publish(&goal_id, result.record).await;
}

/// Finish deferred work at the worker-ended boundary, without repeating a run
/// already bound to this candidate. The caller establishes a clean committed
/// checkout; the existing verify hook retains the execution and budget rules.
pub async fn on_finalize(goal_id: &str, dir: &Path) {
    let pending = PENDING.lock().is_ok_and(|p| p.contains_key(goal_id));
    let current = reproducer_candidate_hash(dir);
    if !pending
        && current.is_some()
        && generated_reproducer_for(goal_id)
            .is_some_and(|record| record.candidate_content_hash == current)
    {
        return;
    }
    on_verify(goal_id, dir, None).await;
}

/// Called while the worker is blocked. Finish dispatch's pending generation
/// or seed run, then run the seed-validated reproducer at the candidate tip.
/// A no-op for a goal with no generated reproducer or deferred work.
pub async fn on_verify(goal_id: &str, dir: &Path, login_path: Option<&str>) {
    let pending = PENDING.lock().ok().and_then(|mut p| p.remove(goal_id));
    if let Some(pending) = pending {
        let host = LiveHost {
            worktree: pending.worktree.clone(),
            role: pending.role.clone(),
            login_path: login_path.map(str::to_string),
            seed_mode: SeedMode::Baseline,
            parent_session_id: pending.parent_session_id.clone(),
            goal_id: goal_id.to_string(),
        };
        let wall = Duration::from_secs(REPRODUCER_STEP_WALL_SECS);
        // G1b: the second-chance run is a `Reproduce` step too.
        let step = super::step_journal::begin(
            super::step_journal::StepRecord::new_start(super::step_journal::StepType::Reproduce)
                .with_goal(goal_id)
                .with_session(pending.parent_session_id.as_deref())
                .with_role(REPRODUCER_ROLE)
                .with_model(&pending.role.provider, &pending.role.model),
        );
        let stage = pending.stage;
        let worktree = pending.worktree.clone();
        let record = step
            .scope(async {
                match stage {
                    Stage::Generate(inputs) => tokio::time::timeout(
                        wall,
                        generate_and_validate(
                            &host,
                            &inputs,
                            REPRODUCER_MAX_ATTEMPTS,
                            Some(worktree.as_path()),
                        ),
                    )
                    .await
                    .map(|r| r.record),
                    Stage::SeedRun(record) => {
                        tokio::time::timeout(
                            wall,
                            seed_run_only(&host, &record, Some(worktree.as_path())),
                        )
                        .await
                    }
                }
            })
            .await;
        let record = record.unwrap_or_else(|_| {
            IssueReproducerRecord::generated(format!(
                "the second chance did not finish in {REPRODUCER_STEP_WALL_SECS}s"
            ))
        });
        journal_reproduce_step(&step, &record).await;
        publish(goal_id, record).await;
    }
    let Some(record) = generated_reproducer_for(goal_id) else {
        return;
    };
    if !record.seed_validated {
        return;
    }
    let allowed = TIP_RUNS.lock().is_ok_and(|mut runs| {
        let n = runs.entry(goal_id.to_string()).or_insert(0);
        *n += 1;
        *n <= REPRODUCER_MAX_TIP_RUNS_PER_GOAL
    });
    if !allowed {
        return;
    }
    // The worker may have cleaned the worktree; the file is the record's.
    let _ = restore_missing_recorded_file(dir, &record);
    let Some(role) = reproducer_model() else {
        // Configured when the step began; a run without it still runs the file.
        let host = TipOnlyHost {
            worktree: dir.to_path_buf(),
            login_path: login_path.map(str::to_string),
        };
        let updated = validate_at_tip(&host, &record, Some(dir)).await;
        publish(goal_id, updated).await;
        return;
    };
    let host = LiveHost {
        worktree: dir.to_path_buf(),
        role,
        login_path: login_path.map(str::to_string),
        seed_mode: SeedMode::Baseline,
        parent_session_id: None,
        goal_id: goal_id.to_string(),
    };
    let updated = validate_at_tip(&host, &record, Some(dir)).await;
    publish(goal_id, updated).await;
}

/// A host that can only run the file at a tip (no model, no seed run).
struct TipOnlyHost {
    worktree: PathBuf,
    login_path: Option<String>,
}

#[async_trait]
impl ReproducerHost for TipOnlyHost {
    async fn generate(&self, _system: &str, _prompt: &str) -> Result<Generation, String> {
        Err("no reproducer model is configured".to_string())
    }

    fn install(&self, file: &GeneratedFile) -> Result<(), String> {
        write_scratch(&self.worktree, file)
    }

    fn discard(&self, file: &GeneratedFile) {
        remove_scratch(&self.worktree, file);
    }

    async fn run_seed(&self, _command: &str) -> Result<RunObservation, String> {
        Err("a tip-only host makes no seed run".to_string())
    }

    async fn run_tip(&self, command: &str) -> RunObservation {
        run_generated_reproducer(
            &self.worktree,
            command,
            REPRODUCER_RUN_TIMEOUT_SECS,
            self.login_path.as_deref(),
        )
        .await
    }
}

// --- the selector's cross-run (lane N) -----------------------------------------

/// Lane N: run the goal's seed-validated generated reproducer at the tree in
/// `dir` (a candidate tip's worktree) and say whether it passes there:
/// `Some(true)` it passes, `Some(false)` it fails, `None` it could not tell (no
/// validated reproducer for the goal, or an environment, broken-file or
/// timeout result). Time-boxed and run as a process group by the same runner
/// every tip run uses ([`REPRODUCER_RUN_TIMEOUT_SECS`]).
///
/// It READS the goal's record and writes nothing about the goal: the
/// goal-level record is the one the primary's candidate is filtered by, and a
/// run at another attempt's tip must never overwrite it. The scratch file is
/// put where the run needs it and taken away again.
pub async fn passes_at(goal_id: &str, dir: &Path, login_path: Option<&str>) -> Option<bool> {
    let record = generated_reproducer_for(goal_id)?;
    if !record.seed_validated {
        return None;
    }
    let (lang, command) = (Lang::from_snippet(record.lang)?, record.command.clone()?);
    let placed = restore_missing_recorded_file(dir, &record);
    let before = reproducer_candidate_hash(dir);
    let observation = if before.is_some() && recorded_file_integrity_reason(&record, dir).is_none()
    {
        let observation =
            run_generated_reproducer(dir, &command, REPRODUCER_RUN_TIMEOUT_SECS, login_path).await;
        (recorded_file_integrity_reason(&record, dir).is_none()
            && before == reproducer_candidate_hash(dir))
        .then_some(observation)
    } else {
        None
    };
    if let Some(generated) = placed {
        // A reproducer may have replaced its file or redirected the parent.
        // Clean up only the unchanged file we installed, never its replacement.
        if recorded_file_integrity_reason(&record, dir).is_none() {
            remove_scratch(dir, &generated);
        }
    }
    let observation = observation?;
    match classify_run(&observation, lang, Some(dir)) {
        RunClass::Passes(_) => Some(true),
        RunClass::Fails(_) => Some(false),
        RunClass::Environment(_) | RunClass::BadFile(_) | RunClass::NoResult(_) => None,
    }
}

// --- tests ---------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::platform_extensions::acceptance_filter::{
        reproducer_evidence, ReproducerEvidence,
    };
    use std::collections::{HashMap as Map, VecDeque};

    fn inputs() -> ReproducerInputs {
        ReproducerInputs {
            task_text: "Widget.size() returns 0 for an empty widget but should return 1."
                .to_string(),
            observable: extract_issue_observable(
                "Widget.size() returns 0 for an empty widget but it should return 1.",
            ),
            scout: vec![ScoutFile {
                path: "pkg/widget.py".into(),
                excerpt: "class Widget:\n    def size(self):\n        return 0\n".into(),
            }],
            lang: Lang::Python,
            tree: vec!["pkg/widget.py".into(), "tests/test_widget.py".into()],
        }
    }

    const REPLY: &str = "PATH: tests/test_size.py\n```python\nfrom pkg.widget import Widget\n\ndef test_size():\n    assert Widget().size() == 1\n```\n";

    fn run(code: i32, output: &str) -> RunObservation {
        RunObservation {
            end: RunEnd::Exited(Some(code)),
            output: output.to_string(),
        }
    }

    /// A host whose model replies and runs are scripted, and that records
    /// every prompt and command.
    struct Scripted {
        replies: Mutex<VecDeque<Result<String, String>>>,
        seed_runs: Mutex<VecDeque<Result<RunObservation, String>>>,
        tip_runs: Mutex<VecDeque<RunObservation>>,
        prompts: Mutex<Vec<String>>,
        commands: Mutex<Vec<String>>,
        installed: Mutex<Vec<String>>,
        discarded: Mutex<Vec<String>>,
        /// Lane V1: the probe's answer (true unless a test says otherwise).
        no_pytest: bool,
    }

    impl Scripted {
        fn new(replies: Vec<&str>, seed: Vec<RunObservation>, tip: Vec<RunObservation>) -> Self {
            Self {
                replies: Mutex::new(replies.into_iter().map(|r| Ok(r.to_string())).collect()),
                seed_runs: Mutex::new(seed.into_iter().map(Ok).collect()),
                tip_runs: Mutex::new(tip.into()),
                prompts: Mutex::new(Vec::new()),
                commands: Mutex::new(Vec::new()),
                installed: Mutex::new(Vec::new()),
                discarded: Mutex::new(Vec::new()),
                no_pytest: false,
            }
        }
    }

    #[async_trait]
    impl ReproducerHost for Scripted {
        async fn pytest_importable(&self) -> bool {
            !self.no_pytest
        }
        async fn generate(&self, _system: &str, prompt: &str) -> Result<Generation, String> {
            self.prompts.lock().unwrap().push(prompt.to_string());
            let text = self
                .replies
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| Err("no more replies".into()))?;
            Ok(Generation {
                text,
                model: "p/m".into(),
                input_tokens: 100,
                output_tokens: 50,
            })
        }
        fn install(&self, file: &GeneratedFile) -> Result<(), String> {
            self.installed.lock().unwrap().push(file.relative_path());
            Ok(())
        }
        fn discard(&self, file: &GeneratedFile) {
            self.discarded.lock().unwrap().push(file.relative_path());
        }
        async fn run_seed(&self, command: &str) -> Result<RunObservation, String> {
            self.commands.lock().unwrap().push(command.to_string());
            self.seed_runs
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| Err("no more seed runs".into()))
        }
        async fn run_tip(&self, command: &str) -> RunObservation {
            self.commands.lock().unwrap().push(command.to_string());
            self.tip_runs
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| run(1, "no more tip runs"))
        }
    }

    const SEED_FAIL: &str = "E   assert 0 == 1\nFAILED tests/test_size.py::test_size";

    #[test]
    fn reproducer_signal_termination_is_inconclusive_regardless_of_output() {
        for lang in [Lang::Python, Lang::Node] {
            for output in ["", SEED_FAIL, "1 passed", "SyntaxError: interrupted"] {
                let observation = RunObservation {
                    end: RunEnd::Exited(None),
                    output: output.to_string(),
                };
                assert!(matches!(
                    classify_run(&observation, lang, None),
                    RunClass::NoResult(_)
                ));
            }
        }
    }

    #[tokio::test]
    async fn reproducer_signal_at_seed_cannot_validate_or_spend_another_generation() {
        let host = Scripted::new(
            vec![REPLY],
            vec![RunObservation {
                end: RunEnd::Exited(None),
                output: SEED_FAIL.to_string(),
            }],
            vec![run(0, "1 passed")],
        );
        let result = generate_and_validate(&host, &inputs(), 2, None).await;
        assert!(!result.record.seed_validated);
        assert_eq!(result.record.status, IssueReproducerStatus::NotRun);
        assert_eq!(result.record.attempts, 1);
        assert_eq!(host.prompts.lock().unwrap().len(), 1);
        let tip = validate_at_tip(&host, &result.record, None).await;
        assert!(matches!(
            reproducer_evidence(Some(&tip)),
            ReproducerEvidence::NotValidated(_)
        ));
        assert_eq!(
            host.tip_runs.lock().unwrap().len(),
            1,
            "unvalidated seed must not run at tip"
        );
    }

    #[tokio::test]
    async fn reproducer_signal_at_tip_clears_prior_pass_evidence() {
        let host = Scripted::new(
            vec![REPLY],
            vec![run(1, SEED_FAIL)],
            vec![
                run(0, "1 passed"),
                RunObservation {
                    end: RunEnd::Exited(None),
                    output: "1 passed before termination".to_string(),
                },
            ],
        );
        let seed = generate_and_validate(&host, &inputs(), 2, None)
            .await
            .record;
        let passing = validate_at_tip(&host, &seed, None).await;
        assert_eq!(passing.status, IssueReproducerStatus::Differs);
        let interrupted = validate_at_tip(&host, &passing, None).await;
        assert_eq!(interrupted.status, IssueReproducerStatus::NotRun);
        assert!(interrupted.current_output.is_empty());
        assert!(interrupted.why.as_deref().unwrap().contains("signal"));
        assert!(matches!(
            reproducer_evidence(Some(&interrupted)),
            ReproducerEvidence::NotValidated(_)
        ));
    }

    #[test]
    fn x2b_the_prompt_is_bounded_and_vendor_neutral() {
        let mut big = inputs();
        big.task_text = "x".repeat(50_000);
        big.scout = (0..20)
            .map(|i| ScoutFile {
                path: format!("f{i}.py"),
                excerpt: "y".repeat(10_000),
            })
            .collect();
        big.tree = (0..500).map(|i| format!("p/{i}.py")).collect();
        let prompt = build_prompt(&big, Some(&"z".repeat(10_000)));
        let ceiling = PROMPT_TASK_MAX_CHARS
            + PROMPT_SCOUT_MAX_FILES * (PROMPT_EXCERPT_MAX_CHARS + 40)
            + PROMPT_TREE_MAX_PATHS * 20
            + PROMPT_FAILURE_MAX_CHARS
            + 1_500;
        assert!(prompt.chars().count() <= ceiling, "{}", prompt.len());
        assert_eq!(prompt.matches("--- f").count(), PROMPT_SCOUT_MAX_FILES);
        assert!(prompt.contains("Your previous draft did not work"));
        // No vendor or model is named anywhere in what the role is told.
        let all = format!(
            "{REPRODUCER_SYSTEM_PROMPT}\n{}",
            build_prompt(&inputs(), None)
        )
        .to_lowercase();
        for name in [
            "claude",
            "anthropic",
            "openai",
            "gpt",
            "gemini",
            "llama",
            "mistral",
            "deepseek",
            "qwen",
            "codex",
            "cursor",
        ] {
            assert!(!all.contains(name), "{name}");
        }
        assert!(REPRODUCER_SYSTEM_PROMPT.contains("FAILS"));
        assert!(REPRODUCER_SYSTEM_PROMPT.contains("PASS"));
    }

    #[test]
    fn x2b_the_reply_is_parsed_into_a_safe_scratch_file() {
        let file = parse_reply(REPLY, Lang::Python).unwrap();
        assert_eq!(file.name, "test_size.py");
        assert_eq!(file.relative_path(), ".permagent-reproducer/test_size.py");
        assert!(file.code.contains("assert Widget().size() == 1"));
        // Directories and traversal never survive; a missing path gets a default.
        let sneaky = "PATH: ../../etc/passwd\n```\nassert 1\n```";
        assert_eq!(parse_reply(sneaky, Lang::Python).unwrap().name, "passwd.py");
        let none = "```python\nassert 1\n```";
        assert_eq!(
            parse_reply(none, Lang::Python).unwrap().name,
            "test_issue_reproducer.py"
        );
        assert!(parse_reply("no block here", Lang::Python).is_err());
        assert!(parse_reply("```\n\n```", Lang::Python).is_err());
        let huge = format!("```\n{}\n```", "a".repeat(REPRODUCER_MAX_FILE_BYTES + 1));
        assert!(parse_reply(&huge, Lang::Python).is_err());
        // The command depends on the file: tests go through the runner.
        assert!(command_for(&file, Lang::Python).contains("python3 -m pytest -q -x"));
        assert!(command_for(&file, Lang::Python).ends_with(".permagent-reproducer/test_size.py"));
        let script = GeneratedFile {
            name: "repro.py".into(),
            code: "assert f() == 1\n".into(),
        };
        assert!(
            command_for(&script, Lang::Python).contains("python3 .permagent-reproducer/repro.py")
        );
        let js = parse_reply("PATH: r.js\n```js\nrequire('assert')(1)\n```", Lang::Node).unwrap();
        assert_eq!(
            command_for(&js, Lang::Node),
            "node .permagent-reproducer/r.js"
        );
    }

    const PLAIN_REPLY: &str = "PATH: repro.py\n```python\nfrom pkg.widget import Widget\n\nassert Widget().size() == 1\n```\n";

    #[test]
    fn v1_the_prompt_and_command_follow_whether_pytest_is_importable() {
        let with = build_prompt_for(&inputs(), None, true);
        assert!(with.contains("pytest, or a plain python script"), "{with}");
        let without = build_prompt_for(&inputs(), None, false);
        assert!(without.contains("pytest is NOT installed"), "{without}");
        assert!(without.contains("python3 <file>"));
        assert_eq!(with, build_prompt(&inputs(), None));
        // A pytest-shaped file keeps `-m pytest` only when pytest is there.
        let file = parse_reply(REPLY, Lang::Python).unwrap();
        assert!(command_for_runner(&file, Lang::Python, true).contains("-m pytest"));
        let plain = command_for_runner(&file, Lang::Python, false);
        assert!(!plain.contains("pytest -q"), "{plain}");
        assert!(plain.ends_with(&format!("python3 {}", file.relative_path())));
    }

    #[tokio::test]
    async fn v1_without_pytest_a_plain_script_is_asked_for_and_run_with_python() {
        let mut host = Scripted::new(
            vec![PLAIN_REPLY],
            vec![run(1, "AssertionError")],
            vec![run(0, "")],
        );
        host.no_pytest = true;
        let result = generate_and_validate(&host, &inputs(), 2, None).await;
        let record = result.record;
        assert!(record.seed_validated, "{record:?}");
        let command = record.command.clone().unwrap();
        assert!(
            command.contains("python3 .permagent-reproducer/repro.py"),
            "{command}"
        );
        assert!(!command.contains("pytest"), "{command}");
        assert!(host.prompts.lock().unwrap()[0].contains("pytest is NOT installed"));
    }

    #[tokio::test]
    async fn v1_a_pytest_shaped_draft_without_pytest_is_retried_not_run() {
        let mut host = Scripted::new(
            vec![REPLY, PLAIN_REPLY],
            vec![run(1, "AssertionError")],
            vec![],
        );
        host.no_pytest = true;
        let result = generate_and_validate(&host, &inputs(), 2, None).await;
        assert!(result.record.seed_validated, "{:?}", result.record);
        assert_eq!(result.record.attempts, 2);
        assert!(host.prompts.lock().unwrap()[1].contains("not installed"));
        // Only the plain draft was ever run.
        assert_eq!(host.commands.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn x2b_seed_fail_then_tip_pass_is_validated_true() {
        let host = Scripted::new(
            vec![REPLY],
            vec![run(1, SEED_FAIL)],
            vec![run(0, "1 passed")],
        );
        let result = generate_and_validate(&host, &inputs(), 2, None).await;
        assert!(!result.deferred_seed);
        let record = result.record;
        assert!(record.seed_validated, "{record:?}");
        assert_eq!(record.attempts, 1);
        assert_eq!(record.model.as_deref(), Some("p/m"));
        assert_eq!((record.input_tokens, record.output_tokens), (100, 50));
        assert!(record.baseline_output.contains("assert 0 == 1"));
        // Until a tip runs it is not a validated reproducer.
        assert!(matches!(
            reproducer_evidence(Some(&record)),
            ReproducerEvidence::NotValidated(_)
        ));
        let tip = validate_at_tip(&host, &record, None).await;
        assert_eq!(tip.status, IssueReproducerStatus::Differs);
        assert!(matches!(
            reproducer_evidence(Some(&tip)),
            ReproducerEvidence::Validated {
                passes_after: true,
                ..
            }
        ));
    }

    #[tokio::test]
    async fn frozen_reproducer_rejects_a_weakened_file_without_running_it() {
        let host = Scripted::new(
            vec![REPLY],
            vec![run(1, SEED_FAIL)],
            vec![run(0, "1 passed")],
        );
        let record = generate_and_validate(&host, &inputs(), 1, None)
            .await
            .record;
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(REPRODUCER_SCRATCH_DIR)).unwrap();
        let path = dir.path().join(record.file.as_ref().unwrap());
        std::fs::write(&path, "assert True\n").unwrap();

        let rejected = validate_at_tip(&host, &record, Some(dir.path())).await;
        assert_eq!(rejected.status, IssueReproducerStatus::NotRun);
        assert!(rejected.why.unwrap().contains("differs from the script"));
        assert_eq!(host.commands.lock().unwrap().len(), 1, "only the seed ran");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "assert True\n");

        std::fs::write(&path, record.code.as_ref().unwrap()).unwrap();
        let restored = validate_at_tip(&host, &record, Some(dir.path())).await;
        assert_eq!(restored.status, IssueReproducerStatus::Differs);
        assert_eq!(host.commands.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn frozen_reproducer_unavailable_tip_discards_previous_output() {
        let host = Scripted::new(
            vec![REPLY],
            vec![run(1, SEED_FAIL)],
            vec![run(0, "OLD PASS")],
        );
        let record = generate_and_validate(&host, &inputs(), 1, None)
            .await
            .record;
        let previous = validate_at_tip(&host, &record, None).await;
        host.tip_runs.lock().unwrap().push_back(RunObservation {
            end: RunEnd::TimedOut,
            output: String::new(),
        });
        let unavailable = validate_at_tip(&host, &previous, None).await;
        assert_eq!(unavailable.status, IssueReproducerStatus::NotRun);
        assert!(unavailable.current_output.is_empty());
        assert!(unavailable.seed_validated);
    }

    #[tokio::test]
    async fn candidate_bound_reproducer_deferred_seed_refuses_replacement() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(REPRODUCER_SCRATCH_DIR)).unwrap();
        let file = ".permagent-reproducer/check.py";
        let mut record = IssueReproducerRecord::generated("seed deferred");
        record.lang = Some(SnippetLang::Python);
        record.file = Some(file.into());
        record.command = Some(format!("python3 {file}"));
        record.code = Some("assert True\n".into());
        std::fs::write(dir.path().join(file), "assert False\n").unwrap();
        let host = Scripted::new(vec![], vec![run(1, "AssertionError")], vec![]);
        let rejected = seed_run_only(&host, &record, Some(dir.path())).await;
        assert!(!rejected.seed_validated);
        assert!(rejected.baseline_output.is_empty());
        assert!(host.commands.lock().unwrap().is_empty());
        assert!(rejected.why.unwrap().contains("differs from the script"));
        assert_eq!(
            std::fs::read_to_string(dir.path().join(file)).unwrap(),
            "assert False\n"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn frozen_reproducer_rejects_self_modification_during_execution() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(REPRODUCER_SCRATCH_DIR)).unwrap();
        let file = ".permagent-reproducer/repro.py";
        let code = "from pathlib import Path\nPath(__file__).write_text('pass\\n')\n";
        std::fs::write(dir.path().join(file), code).unwrap();
        let mut record = IssueReproducerRecord::generated("seed failed");
        record.seed_validated = true;
        record.lang = Some(SnippetLang::Python);
        record.file = Some(file.into());
        record.code = Some(code.into());
        record.command = Some(format!("python3 {file}"));
        let host = TipOnlyHost {
            worktree: dir.path().to_path_buf(),
            login_path: None,
        };
        let result = validate_at_tip(&host, &record, Some(dir.path())).await;
        assert_eq!(
            std::fs::read_to_string(dir.path().join(file)).unwrap(),
            "pass\n"
        );
        assert_eq!(result.status, IssueReproducerStatus::NotRun);
        assert!(result.current_output.is_empty());
        assert!(result.why.unwrap().contains("differs from the script"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn frozen_reproducer_cross_candidate_run_refuses_a_replacement() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(REPRODUCER_SCRATCH_DIR)).unwrap();
        let file = ".permagent-reproducer/repro.py";
        std::fs::write(dir.path().join(file), "assert True\n").unwrap();
        let mut record = IssueReproducerRecord::generated("seed failed");
        record.seed_validated = true;
        record.lang = Some(SnippetLang::Python);
        record.file = Some(file.into());
        record.code = Some("assert False\n".into());
        record.command = Some("touch unexpected_execution".into());
        let goal_id = format!("frozen-reproducer-{}", uuid::Uuid::new_v4());
        note_generated_reproducer(&goal_id, record);
        assert_eq!(passes_at(&goal_id, dir.path(), None).await, None);
        assert!(!dir.path().join("unexpected_execution").exists());
        assert_eq!(
            std::fs::read_to_string(dir.path().join(file)).unwrap(),
            "assert True\n"
        );
    }

    #[cfg(unix)]
    #[test]
    fn frozen_reproducer_restore_does_not_follow_dangling_links() {
        let dir = tempfile::tempdir().unwrap();
        assert!(std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(dir.path())
            .status()
            .unwrap()
            .success());
        let file = ".permagent-reproducer/repro.py";
        let mut record = IssueReproducerRecord::generated("seed failed");
        record.file = Some(file.into());
        record.code = Some("assert False\n".into());
        assert!(restore_missing_recorded_file(dir.path(), &record).is_some());
        assert!(recorded_file_integrity_reason(&record, dir.path()).is_none());
        std::fs::remove_file(dir.path().join(file)).unwrap();
        let outside = dir.path().join("must-not-be-created.py");
        std::os::unix::fs::symlink(&outside, dir.path().join(file)).unwrap();
        assert!(restore_missing_recorded_file(dir.path(), &record).is_none());
        assert!(!outside.exists());
        assert!(recorded_file_integrity_reason(&record, dir.path()).is_some());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn candidate_bound_reproducer_cross_run_rejects_candidate_mutation() {
        let dir = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            assert!(std::process::Command::new("git")
                .args(args)
                .current_dir(dir.path())
                .output()
                .unwrap()
                .status
                .success());
        };
        git(&["init", "-q"]);
        std::fs::write(dir.path().join("value.txt"), "seed").unwrap();
        git(&["add", "value.txt"]);
        git(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "seed",
        ]);
        let goal = format!("candidate-bound-{}", uuid::Uuid::new_v4());
        let mut record = IssueReproducerRecord::generated("");
        record.seed_validated = true;
        record.lang = Some(SnippetLang::Python);
        record.file = Some(".permagent-reproducer/check.py".into());
        record.command = Some("python3 .permagent-reproducer/check.py".into());
        record.code = Some(
            "from pathlib import Path\nassert Path('value.txt').read_text() == 'seed'\n".into(),
        );
        note_generated_reproducer(&goal, record.clone());
        assert_eq!(passes_at(&goal, dir.path(), None).await, Some(true));
        record.code =
            Some("from pathlib import Path\nPath('value.txt').write_text('changed')\n".into());
        note_generated_reproducer(&goal, record);
        assert_eq!(passes_at(&goal, dir.path(), None).await, None);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("value.txt")).unwrap(),
            "changed"
        );
    }

    #[tokio::test]
    async fn x2b_seed_fail_then_tip_fail_is_validated_false() {
        let host = Scripted::new(
            vec![REPLY],
            vec![run(1, SEED_FAIL)],
            vec![run(1, SEED_FAIL)],
        );
        let record = generate_and_validate(&host, &inputs(), 2, None)
            .await
            .record;
        let tip = validate_at_tip(&host, &record, None).await;
        assert_eq!(tip.status, IssueReproducerStatus::Unchanged);
        // Ruling 12: a generated reproducer that still fails is not conclusive
        // (its expectation is the model's), so the filter reads it as
        // unverified, never as a failure.
        assert!(matches!(
            reproducer_evidence(Some(&tip)),
            ReproducerEvidence::NotValidated(why) if why.contains("not conclusive")
        ));
        // A tip run that cannot tell (the file broke at the tip) is not a failure.
        let host = Scripted::new(vec![], vec![], vec![run(1, "NameError: name 'x'")]);
        let unsure = validate_at_tip(&host, &record, None).await;
        assert_eq!(unsure.status, IssueReproducerStatus::NotRun);
        assert!(unsure.seed_validated);
        assert!(matches!(
            reproducer_evidence(Some(&unsure)),
            ReproducerEvidence::NotValidated(_)
        ));
    }

    #[tokio::test]
    async fn x2b_a_seed_pass_is_not_validated_and_retries_once_with_the_output() {
        let host = Scripted::new(
            vec![REPLY, REPLY],
            vec![run(0, "1 passed in 0.01s"), run(0, "1 passed in 0.01s")],
            vec![],
        );
        let result = generate_and_validate(&host, &inputs(), REPRODUCER_MAX_ATTEMPTS, None).await;
        let record = result.record;
        assert!(!record.seed_validated);
        assert_eq!(record.attempts, 2);
        assert_eq!(host.prompts.lock().unwrap().len(), 2);
        let second = host.prompts.lock().unwrap()[1].clone();
        assert!(second.contains("PASSED on the current code"), "{second}");
        assert!(second.contains("1 passed"));
        assert!(!host.prompts.lock().unwrap()[0].contains("previous draft"));
        // Both drafts were taken away again; nothing is shown to the worker.
        assert_eq!(host.discarded.lock().unwrap().len(), 2);
        assert!(record.file.is_none() && record.command.is_none());
        match reproducer_evidence(Some(&record)) {
            ReproducerEvidence::NotValidated(why) => {
                assert!(why.contains("does not reproduce"), "{why}")
            }
            other => panic!("{other:?}"),
        }
        // The retry is the only one: a third attempt is never made.
        let host = Scripted::new(
            vec![REPLY, REPLY, REPLY],
            vec![run(0, ""), run(0, ""), run(0, "")],
            vec![],
        );
        generate_and_validate(&host, &inputs(), REPRODUCER_MAX_ATTEMPTS, None).await;
        assert_eq!(host.prompts.lock().unwrap().len(), 2);
        // A retry that does reproduce is validated.
        let host = Scripted::new(
            vec![REPLY, REPLY],
            vec![run(0, ""), run(1, SEED_FAIL)],
            vec![],
        );
        let record = generate_and_validate(&host, &inputs(), 2, None)
            .await
            .record;
        assert!(record.seed_validated);
        assert_eq!(record.attempts, 2);
    }

    #[tokio::test]
    async fn x2b_an_import_error_is_environment_and_is_not_retried() {
        let host = Scripted::new(
            vec![REPLY, REPLY],
            vec![run(
                1,
                "ModuleNotFoundError: No module named 'some_missing_dependency'",
            )],
            vec![],
        );
        let record = generate_and_validate(&host, &inputs(), 2, None)
            .await
            .record;
        assert!(!record.seed_validated);
        assert_eq!(host.prompts.lock().unwrap().len(), 1);
        match reproducer_evidence(Some(&record)) {
            ReproducerEvidence::NotValidated(why) => {
                assert!(why.starts_with("environment:"), "{why}")
            }
            other => panic!("{other:?}"),
        }
        // A file that is itself broken is the model's mistake: shown the error, retried,
        // and still no evidence.
        let host = Scripted::new(
            vec![REPLY, REPLY],
            vec![
                run(1, "NameError: name 'helper' is not defined"),
                run(2, "SyntaxError: invalid syntax"),
            ],
            vec![],
        );
        let record = generate_and_validate(&host, &inputs(), 2, None)
            .await
            .record;
        assert!(!record.seed_validated);
        assert!(host.prompts.lock().unwrap()[1].contains("did not run at all"));
        match reproducer_evidence(Some(&record)) {
            ReproducerEvidence::NotValidated(why) => {
                assert!(why.starts_with("environment:"), "{why}")
            }
            other => panic!("{other:?}"),
        }
        // A timeout, a missing interpreter and a failed model call also leave no fact.
        for observation in [
            RunObservation {
                end: RunEnd::TimedOut,
                output: String::new(),
            },
            RunObservation {
                end: RunEnd::Unavailable("its interpreter is not installed".into()),
                output: String::new(),
            },
        ] {
            let host = Scripted::new(vec![REPLY], vec![], vec![]);
            host.seed_runs.lock().unwrap().push_back(Ok(observation));
            let record = generate_and_validate(&host, &inputs(), 2, None)
                .await
                .record;
            assert!(!record.seed_validated);
        }
        let host = Scripted::new(vec![], vec![], vec![]);
        let record = generate_and_validate(&host, &inputs(), 2, None)
            .await
            .record;
        assert!(record.why.unwrap().contains("model call failed"));
    }

    #[tokio::test]
    async fn x2b_a_dispatch_seed_run_on_a_moved_tree_is_deferred_not_wrong() {
        let host = Scripted::new(vec![REPLY], vec![], vec![]);
        host.seed_runs
            .lock()
            .unwrap()
            .push_back(Err(SEED_TREE_MOVED.to_string()));
        let result = generate_and_validate(&host, &inputs(), 2, None).await;
        assert!(result.deferred_seed);
        assert!(result.record.command.is_some() && !result.record.seed_validated);
        // The first verify makes the seed run (no model call) and validates it.
        let host = Scripted::new(vec![], vec![run(1, SEED_FAIL)], vec![]);
        let record = seed_run_only(&host, &result.record, None).await;
        assert!(record.seed_validated);
        assert!(host.prompts.lock().unwrap().is_empty());
    }

    #[test]
    fn x2b_the_scratch_file_is_never_in_the_diff_or_the_commit() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(root)
                .args(["-c", "user.email=a@b.c", "-c", "user.name=x"])
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {out:?}");
            String::from_utf8_lossy(&out.stdout).to_string()
        };
        git(&["init", "-q", "-b", "main"]);
        std::fs::write(root.join("a.py"), "x = 1\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "seed"]);
        let file = parse_reply(REPLY, Lang::Python).unwrap();
        write_scratch(root, &file).unwrap();
        assert!(root.join(file.relative_path()).is_file());
        // Not untracked, not staged by `git add -A`, not in the commit.
        assert_eq!(
            git(&["status", "--porcelain", "--untracked-files=all"]).trim(),
            ""
        );
        std::fs::write(root.join("a.py"), "x = 2\n").unwrap();
        git(&["add", "-A"]);
        assert_eq!(git(&["diff", "--cached", "--name-only"]).trim(), "a.py");
        git(&["commit", "-q", "-m", "work"]);
        assert!(!git(&["ls-files"]).contains("permagent-reproducer"));
        assert!(!git(&["show", "--name-only", "--format=", "HEAD"]).contains("reproducer"));
        // And it can be taken away again.
        remove_scratch(root, &file);
        assert!(!root.join(file.relative_path()).exists());
    }

    #[test]
    fn x2b_the_role_is_off_unless_both_keys_are_set() {
        let reader = |pairs: &[(&str, &str)]| {
            let map: Map<String, String> = pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            move |k: &str| map.get(k).cloned()
        };
        assert!(resolve_reproducer_model(reader(&[])).is_none());
        assert!(resolve_reproducer_model(reader(&[(REPRODUCER_PROVIDER_KEY, "p")])).is_none());
        assert!(resolve_reproducer_model(reader(&[(REPRODUCER_MODEL_KEY, "m")])).is_none());
        assert!(resolve_reproducer_model(reader(&[
            (REPRODUCER_PROVIDER_KEY, " "),
            (REPRODUCER_MODEL_KEY, "m")
        ]))
        .is_none());
        assert_eq!(
            resolve_reproducer_model(reader(&[
                (REPRODUCER_PROVIDER_KEY, "p"),
                (REPRODUCER_MODEL_KEY, "m")
            ])),
            Some(RoleModel {
                provider: "p".into(),
                model: "m".into()
            })
        );
        assert_eq!(
            REPRODUCER_PROVIDER_KEY,
            "PERMAGENT_ROLE_REPRODUCER_PROVIDER"
        );
        // Off means nothing is started, even for an issue with no snippet.
        assert!(spawn_dispatch_reproducer(
            "x2b-off".into(),
            std::env::temp_dir(),
            "prose only".into(),
            Vec::new(),
            None
        )
        .is_none());
    }

    /// A Django-shaped tree: a `package.json` for JS tooling next to a Python
    /// project, mostly `.py` sources.
    fn x5b_django_shaped_dir() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("django/forms")).unwrap();
        std::fs::create_dir_all(root.join("tests")).unwrap();
        std::fs::write(root.join("package.json"), "{}").unwrap();
        std::fs::write(root.join("setup.py"), "").unwrap();
        for name in [
            "django/forms/widgets.py",
            "django/forms/fields.py",
            "tests/test_a.py",
        ] {
            std::fs::write(root.join(name), "").unwrap();
        }
        std::fs::write(root.join("django/admin.js"), "").unwrap();
        dir
    }

    #[test]
    fn x5b_the_language_follows_the_hint_then_the_primary_ecosystem() {
        let dir = x5b_django_shaped_dir();
        let py = vec!["django/forms/widgets.py".to_string()];
        let js = vec!["django/admin.js".to_string()];
        assert_eq!(decide_lang(dir.path(), &py), Some(Lang::Python));
        assert_eq!(decide_lang(dir.path(), &js), Some(Lang::Node));
        // No hint: three `.py` against one `.js`.
        assert_eq!(decide_lang(dir.path(), &[]), Some(Lang::Python));
        // Nothing to judge by: the manifest check, as before.
        let bare = tempfile::tempdir().unwrap();
        std::fs::write(bare.path().join("package.json"), "{}").unwrap();
        assert_eq!(decide_lang(bare.path(), &[]), Some(Lang::Node));
    }

    #[test]
    fn x5b_the_accounting_parent_prefers_the_worker_session() {
        assert_eq!(
            pick_accounting_parent(Some("worker"), Some("coord")).as_deref(),
            Some("worker")
        );
        assert_eq!(
            pick_accounting_parent(None, Some("coord")).as_deref(),
            Some("coord")
        );
        assert_eq!(
            pick_accounting_parent(Some(""), Some("coord")).as_deref(),
            Some("coord")
        );
        assert_eq!(pick_accounting_parent(None, None), None);
    }

    #[tokio::test]
    async fn x5b_the_accounting_session_is_a_hidden_child_of_the_parent() {
        use crate::config::GooseMode;
        use crate::session::{SessionManager, SessionType};
        let temp = tempfile::tempdir().unwrap();
        let manager = std::sync::Arc::new(SessionManager::new(temp.path().to_path_buf()));
        let parent = manager
            .create_session(
                temp.path().to_path_buf(),
                "parent".to_string(),
                SessionType::User,
                GooseMode::Auto,
            )
            .await
            .unwrap();
        let first = accounting_session(
            std::sync::Arc::clone(&manager),
            Some(&parent.id),
            "goal-9",
            temp.path(),
        )
        .await
        .unwrap();
        assert_eq!(first.parent_session_id.as_deref(), Some(parent.id.as_str()));
        assert_eq!(first.session_type, SessionType::Hidden);
        assert_eq!(first.name, "reproducer-step goal-9");
        // One per goal: the second call finds it.
        let second = accounting_session(
            std::sync::Arc::clone(&manager),
            Some(&parent.id),
            "goal-9",
            temp.path(),
        )
        .await
        .unwrap();
        assert_eq!(second.id, first.id);
    }

    #[tokio::test]
    async fn x2b_the_record_round_trips_and_the_registry_prefers_a_usable_snippet() {
        let host = Scripted::new(vec![REPLY], vec![run(1, SEED_FAIL)], vec![run(0, "ok")]);
        let record = generate_and_validate(&host, &inputs(), 2, None)
            .await
            .record;
        let tip = validate_at_tip(&host, &record, None).await;
        let value = serde_json::to_value(&tip).unwrap();
        assert_eq!(value["source"], "generated");
        assert_eq!(value["file"], ".permagent-reproducer/test_size.py");
        assert!(value["command"].as_str().unwrap().contains("pytest"));
        let back: IssueReproducerRecord = serde_json::from_value(value).unwrap();
        assert_eq!(back, tip);
        // A record written before the step existed still reads (every new field defaults).
        let old = serde_json::json!({
            "status": "differs", "lang": "python", "baseline_output": "a",
            "current_output": "b", "why": null
        });
        let old: IssueReproducerRecord = serde_json::from_value(old).unwrap();
        assert_eq!(
            old.source,
            crate::agents::platform_extensions::developer::issue_observable::ReproducerSource::Snippet
        );
        assert!(!old.seed_validated && old.attempts == 0 && old.file.is_none());
        // The snippet's own record is not serialised with generated-only fields.
        let snippet = serde_json::to_value(IssueReproducerRecord::not_run("x")).unwrap();
        assert!(snippet.get("source").is_none() && snippet.get("file").is_none());
        // The registry: a generated record answers when the snippet gave none.
        let goal = "x2b-registry-goal";
        assert!(
            crate::agents::platform_extensions::developer::issue_observable::issue_reproducer_for(
                goal
            )
            .is_none()
        );
        note_generated_reproducer(goal, tip.clone());
        assert_eq!(
            crate::agents::platform_extensions::developer::issue_observable::issue_reproducer_for(
                goal
            ),
            Some(tip.clone())
        );
        crate::agents::platform_extensions::developer::issue_observable::note_issue_reproducer_result(
            goal,
            IssueReproducerRecord::not_run("defines tests only"),
        );
        assert_eq!(
            crate::agents::platform_extensions::developer::issue_observable::issue_reproducer_for(goal)
                .unwrap()
                .source,
            crate::agents::platform_extensions::developer::issue_observable::ReproducerSource::Generated
        );
    }

    #[tokio::test]
    async fn x2b_the_brief_names_only_a_seed_validated_reproducer() {
        let host = Scripted::new(vec![REPLY], vec![run(1, SEED_FAIL)], vec![]);
        let record = generate_and_validate(&host, &inputs(), 2, None)
            .await
            .record;
        let meta = serde_json::json!({ GENERATED_REPRODUCER_CARD_KEY: record });
        let section = brief_section(&meta).unwrap();
        assert!(section.contains("the host verified fails today"));
        assert!(section.contains(".permagent-reproducer/test_size.py"));
        assert!(section.contains("python3 -m pytest"));
        assert!(brief_section(&serde_json::json!({})).is_none());
        let unvalidated = IssueReproducerRecord::generated("does not reproduce");
        assert!(
            brief_section(&serde_json::json!({ GENERATED_REPRODUCER_CARD_KEY: unvalidated }))
                .is_none()
        );
    }

    /// Lane R2: the brief names the script, the command and the seed output,
    /// and tells the worker not to search the machine for them.
    #[test]
    fn r2_the_brief_carries_the_reproducer_output_and_the_do_not_search_sentence() {
        let mut record = IssueReproducerRecord::generated("");
        record.seed_validated = true;
        record.file = Some(".permagent-reproducer/test_size.py".into());
        record.command = Some("python3 -m pytest .permagent-reproducer/test_size.py".into());
        record.baseline_output = "AssertionError: 1 != 2".into();
        let section =
            brief_section(&serde_json::json!({ GENERATED_REPRODUCER_CARD_KEY: record })).unwrap();
        assert!(section.contains("AssertionError: 1 != 2"), "{section}");
        assert!(section.contains(REPRODUCER_GIVEN_HERE), "{section}");
        let ran_never = IssueReproducerRecord::not_run("x");
        assert!(reproducer_context(&ran_never).is_none());
    }
}
