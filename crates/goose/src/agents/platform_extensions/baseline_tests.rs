//! X1: the regression baseline, recorded BEFORE the worker edits.
//!
//! Acceptance must reject only tests the change NEWLY broke. To say which ones
//! those are, the failing-test set of the related suite has to be known on the
//! pre-fix tree. At dispatch this module runs the tests related to the files
//! the map/scout/planner named ONCE, in the background, and stores the result
//! on the goal card under [`BASELINE_CARD_KEY`]:
//!
//! ```json
//! {"recorded_at": "...", "command": "pytest -q ...", "scope": "related",
//!  "runner": "pytest", "failing_ids": ["t.py::a"], "passing_count": 12,
//!  "status": "ok", "reason": "", "duration_secs": 9, "tree_hash": "..."}
//! ```
//!
//! An environment error (bootstrap failed, the repository's own package does
//! not import, the runner would not start, exit 126/127, a timeout) is recorded
//! as `status: "unverified"` with the reason, NEVER as a list of failures.
//! [`newly_failing`] is the pure comparison the acceptance filter and the eval
//! replay call; [`compute_baseline_offline`] computes the same record for a kept
//! run at its seed commit.
//!
//! Lane T2 (research lane 1, `RESEARCH_FAILURE_MECHANISMS_2026-10-05.md`
//! classes 1/3/5): the same record also carries a `touched_file_tests` fact. At
//! dispatch the repo's EXISTING tests that call the symbols the goal names are
//! found ([`discover_touched_tests`]), their WHOLE files are run on the seed,
//! and the failing ids join the baseline's; at the filter the same files run on
//! the tip ([`run_recorded_on_candidate`]) and a test that passes at the seed
//! and fails at the tip is a `newly_failing` exactly like any other (the X2c
//! penalty). The brief shows the worker the closest tests up front
//! (`dispatch_brief::touched_tests_section`) and the send-back carries the
//! failing test's name, source and assertion output ([`newly_failing_send_back`]).
//!
//! H5: the T2 run drives only Python runners, so a vitest/jest repository had
//! no regression check. [`js_touched_on_candidate`] selects on the candidate's
//! final tree (the test files it touched and the tests beside the source files
//! it touched), runs them with the repository's own vitest or jest and a JSON
//! reporter, reruns what fails on the goal's base commit, and
//! [`fold_js_touched`] puts the result into the same filter evidence.
//!
//! Switches: `PERMAGENT_BASELINE_TESTS=0` turns the dispatch hook off;
//! `PERMAGENT_TOUCHED_TESTS=0` turns the T2 additions off.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::analyze::languages::lang_for_ext;
use super::analyze::parser::Parser;
use super::developer::shell::child_process_env;
use super::developer::verify::{
    detect_check_labels, environment_block_reason, failing_test_ids, isolate_bytecode,
    lead_own_process_group, output_cap_reason, wait_bounded_in_group, BoundedRun,
    CHECK_OUTPUT_CAP_BYTES,
};
use super::ecosystem_pick::{
    check_command_ecosystem, has_python_project_marker, preferred_ecosystems,
};
use super::goal_engine::NO_PROJECT_HOOKS;
use super::worktree_env::{self, EnvironmentReadiness};

/// The card metadata key the record is written under and read from.
pub const BASELINE_CARD_KEY: &str = "baseline_tests";

/// Seconds the baseline run may take. b7/b8/b9 forensics: a whole-suite run on
/// a large repository outlived the worker's own patience, so the run is scoped
/// to the related tests and cut off here; a cut-off run is `unverified`
/// (timeout), never a partial list of failures.
pub const BASELINE_TIME_BOX_SECS: u64 = 300;

/// Most failing ids a trustworthy baseline may name. b8/b9 forensics: whole-suite
/// runs reported about 900 failures, which is a broken environment and not 900
/// regressions; past this the record is `unverified`.
pub const BASELINE_MAX_IDS: usize = 200;

/// Seconds to wait for a still-running environment bootstrap before recording
/// `bootstrap_pending` and leaving the run to the first verify.
pub const BASELINE_BOOTSTRAP_GRACE_SECS: u64 = 120;
/// H8: how long a dispatch baseline left `bootstrap_pending` keeps waiting
/// for the bootstrap in the background before it leaves the work to the
/// first verify.
pub const BASELINE_BOOTSTRAP_LATE_SECS: u64 = 1_800;

/// Seconds between readiness polls while waiting for the bootstrap.
const BOOTSTRAP_POLL_SECS: u64 = 2;

/// Most related test files named on one command line.
pub const BASELINE_MAX_RELATED_FILES: usize = 12;

/// Reason text of a record made while the bootstrap was still running.
pub const REASON_BOOTSTRAP_PENDING: &str = "bootstrap_pending";
/// Reason text of a run during which the worker changed the tree.
pub const REASON_TREE_CHANGED: &str = "tree_changed_during_run";

/// `BaselineTests::tree` of a run on a detached checkout of the seed.
pub const TREE_DETACHED: &str = "detached";
/// `BaselineTests::tree` of a run in the worker's own tree (the fallback).
pub const TREE_WORKER: &str = "worker";
/// Prefix of the detached baseline checkout's directory name, which sits
/// beside the worker's worktree under `.permagent-goal-worktrees`. Code that
/// lists that namespace for candidates (`goal_tips`) skips names with it.
pub const BASELINE_DIR_PREFIX: &str = ".baseline-";

/// How much of the suite the baseline ran.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BaselineScope {
    /// The tests related to the files the map/scout/planner named.
    #[serde(rename = "related")]
    Related,
    /// The ecosystem's default test command, time-boxed.
    #[serde(rename = "suite")]
    Suite,
    /// Nothing was run.
    #[serde(rename = "none")]
    NoScope,
}

/// Whether the record can be compared against.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BaselineStatus {
    /// The run reached the tests; `failing_ids` is the real pre-fix failure set.
    #[serde(rename = "ok")]
    Verified,
    /// The run says nothing about the code (environment error); `reason` why.
    #[serde(rename = "unverified")]
    Unverified,
}

/// The `baseline_tests` card record (fixed interface, DAG X ruling 3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BaselineTests {
    pub recorded_at: String,
    pub command: String,
    pub scope: BaselineScope,
    pub runner: String,
    pub failing_ids: Vec<String>,
    #[serde(default)]
    pub passing_count: Option<u64>,
    pub status: BaselineStatus,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub duration_secs: u64,
    #[serde(default)]
    pub tree_hash: String,
    /// Lane X1b: where the command ran: `"detached"` (a detached checkout of
    /// the seed, the worker's edits cannot reach it), `"worker"` (the worker's
    /// own tree: no seed commit known or the checkout failed), or empty (an
    /// older record, or one made on a candidate's tree).
    #[serde(default)]
    pub tree: String,
    /// Lane T2: the whole-file run of the existing tests that exercise the
    /// symbols the goal names. Its `failing_ids_before` are already part of
    /// `failing_ids`, so every consumer of this record compares against them;
    /// on a candidate's record `failing_ids` include the tip's. Absent on an
    /// older record and when no such test was found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub touched_file_tests: Option<TouchedFileTests>,
}

impl BaselineTests {
    /// An `unverified` record with only a reason.
    pub fn unverified(reason: impl Into<String>) -> Self {
        Self {
            recorded_at: chrono::Utc::now().to_rfc3339(),
            command: String::new(),
            scope: BaselineScope::NoScope,
            runner: String::new(),
            failing_ids: Vec::new(),
            passing_count: None,
            status: BaselineStatus::Unverified,
            reason: reason.into(),
            duration_secs: 0,
            tree_hash: String::new(),
            tree: String::new(),
            touched_file_tests: None,
        }
    }

    /// True when the failing set is a real pre-fix measurement.
    pub fn is_ok(&self) -> bool {
        self.status == BaselineStatus::Verified
    }

    /// The JSON stored under [`BASELINE_CARD_KEY`].
    pub fn to_value(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
    }

    /// The record on a card's metadata, when there is a readable one.
    pub fn from_card_metadata(metadata: &serde_json::Value) -> Option<Self> {
        serde_json::from_value(metadata.get(BASELINE_CARD_KEY)?.clone()).ok()
    }
}

/// [`newly_failing`]'s answer.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NewlyFailing {
    /// Failing after the change and not in the baseline's failing set.
    pub new: Vec<String>,
    /// Failing after the change and already failing in the baseline.
    pub pre_existing: Vec<String>,
    /// False when the baseline is `unverified`: both lists are then empty and
    /// the caller must not treat the change as clean or as broken on this basis.
    pub comparable: bool,
}

/// Split the tests failing `after` the change into newly failing and
/// pre-existing ones. Pure; both lists are sorted and de-duplicated.
pub fn newly_failing(baseline: &BaselineTests, after: &[String]) -> NewlyFailing {
    if !baseline.is_ok() {
        return NewlyFailing::default();
    }
    let known: BTreeSet<&str> = baseline.failing_ids.iter().map(String::as_str).collect();
    let mut new = BTreeSet::new();
    let mut pre_existing = BTreeSet::new();
    for id in after {
        if known.contains(id.as_str()) {
            pre_existing.insert(id.clone());
        } else {
            new.insert(id.clone());
        }
    }
    NewlyFailing {
        new: new.into_iter().collect(),
        pre_existing: pre_existing.into_iter().collect(),
        comparable: true,
    }
}

/// Whether the dispatch hook is on (`PERMAGENT_BASELINE_TESTS`, default on).
pub fn enabled() -> bool {
    !matches!(
        std::env::var("PERMAGENT_BASELINE_TESTS")
            .map(|v| v.trim().to_ascii_lowercase())
            .as_deref(),
        Ok("0") | Ok("off") | Ok("false") | Ok("no")
    )
}

/// Whether an existing record makes a new run pointless: a measured one, or an
/// unmeasurable one for this same tree whose reason a retry would not change.
pub fn reusable(existing: &BaselineTests, tree_hash: &str) -> bool {
    if existing.is_ok() {
        return true;
    }
    let transient = existing.reason.starts_with(REASON_BOOTSTRAP_PENDING)
        || existing.reason.starts_with(REASON_TREE_CHANGED);
    !transient && !tree_hash.is_empty() && existing.tree_hash == tree_hash
}

// --- the tree ---------------------------------------------------------------

fn git_output(dir: &Path, args: &[&str]) -> Option<String> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// A fingerprint of the tree in `dir`: HEAD's tree id, plus a short hash of the
/// uncommitted state when there is any. Empty when `dir` is not a git tree.
pub fn tree_hash(dir: &Path) -> String {
    let Some(tree) = git_output(dir, &["rev-parse", "HEAD^{tree}"]) else {
        return String::new();
    };
    let tree = tree.trim().to_string();
    let [flag, no_hooks] = NO_PROJECT_HOOKS;
    let status = git_output(
        dir,
        &[
            flag,
            no_hooks,
            "status",
            "--porcelain",
            "--untracked-files=all",
        ],
    )
    .unwrap_or_default();
    if status.trim().is_empty() {
        return tree;
    }
    let digest = Sha256::digest(status.as_bytes());
    let short: String = digest.iter().take(4).map(|b| format!("{b:02x}")).collect();
    format!("{tree}+{short}")
}

// --- the runner and the scope ------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RunnerKind {
    Pytest,
    Cargo,
    Go,
    Node,
    /// Lane V1 (b12): `python tests/runtests.py`, the unittest-based runner
    /// Django ships; it takes test LABELS (dotted modules), not file paths.
    Runtests,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Plan {
    command: String,
    scope: BaselineScope,
    runner: String,
    program: String,
    kind: RunnerKind,
    /// The detected label the command was built from (`python tests/runtests.py`).
    base: String,
}

fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// The repository's test command, by the same detection verify runs. X5b
/// (b11: Django's `package.json` made `npm run test` the baseline of every
/// Python goal, `unverified` on a missing `eslint`): among the detected
/// labels, prefer the ones whose runner ecosystem is the hint paths' (the
/// map/scout files), else the repo's primary ecosystem by source-file count;
/// within that, the first label naming a test; with no ecosystem signal, the
/// old choice (first label naming a test, else the first label).
fn detect_runner(dir: &Path, hint: &[String]) -> Option<(RunnerKind, String)> {
    let mut labels = detect_check_labels(dir);
    let ecosystems = preferred_ecosystems(dir, hint);
    // `detect_checks` lets `package.json` shadow every Python marker, so in a
    // Django-shaped repo no Python label is ever detected: offer pytest when
    // the preferred ecosystem is Python and the project is a Python project.
    if ecosystems.contains(&worktree_env::Ecosystem::Python)
        && !labels
            .iter()
            .any(|l| check_command_ecosystem(l) == Some(worktree_env::Ecosystem::Python))
        && has_python_project_marker(dir)
    {
        labels.push("pytest".to_string());
    }
    let label = pick_label(&labels, &ecosystems)?;
    Some(runner_of_label(label))
}

/// The label to run among `labels` for `ecosystems`. Pure.
fn pick_label(labels: &[String], ecosystems: &BTreeSet<worktree_env::Ecosystem>) -> Option<String> {
    let names_a_test = |label: &&String| label.split_whitespace().any(|word| word.contains("test"));
    let matching: Vec<&String> = labels
        .iter()
        .filter(|label| check_command_ecosystem(label).is_some_and(|eco| ecosystems.contains(&eco)))
        .collect();
    matching
        .iter()
        .copied()
        .find(names_a_test)
        .or_else(|| matching.first().copied())
        .or_else(|| labels.iter().find(names_a_test))
        .or_else(|| labels.first())
        .cloned()
}

fn runner_of_label(label: String) -> (RunnerKind, String) {
    let first = label.split_whitespace().next().unwrap_or("").to_string();
    let second = label.split_whitespace().nth(1).unwrap_or("");
    let kind = if first == "pytest"
        || (["python", "python3"].contains(&first.as_str())
            && label
                .split_whitespace()
                .skip(1)
                .take(2)
                .eq(["-m", "pytest"]))
    {
        RunnerKind::Pytest
    } else if ["python", "python3"].contains(&first.as_str())
        && (second == "tests/runtests.py" || second == "runtests.py")
    {
        RunnerKind::Runtests
    } else if first == "cargo" {
        RunnerKind::Cargo
    } else if first == "go" {
        RunnerKind::Go
    } else if ["npm", "pnpm", "yarn", "corepack", "bun"].contains(&first.as_str()) {
        RunnerKind::Node
    } else {
        RunnerKind::Other
    };
    (kind, label)
}

fn is_test_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase().replace('\\', "/");
    let parts: Vec<&str> = lower.split('/').collect();
    let name = parts.last().copied().unwrap_or("");
    // Astra review 2026-10-07: fixtures are inputs to tests, even when their
    // filenames resemble tests. In particular Sphinx roots and pytest's
    // example_scripts must never become explicit collection targets.
    if matches!(name, "conf.py" | "conftest.py" | "__init__.py")
        || parts.iter().any(|p| {
            matches!(
                *p,
                "roots"
                    | "fixtures"
                    | "fixture"
                    | "data"
                    | "testdata"
                    | "test_data"
                    | "example_scripts"
                    | "samples"
            )
        })
        || lower.starts_with("tests/functional/")
    {
        return false;
    }
    let named_test = name.starts_with("test_")
        || name.starts_with("unittest_")
        || name.contains("_test.")
        || name.contains(".test.")
        || name.contains(".spec.");
    // Python helper modules under tests/ are not implicitly collected.
    named_test
        || (!name.ends_with(".py")
            && parts
                .iter()
                .rev()
                .skip(1)
                .any(|p| matches!(*p, "test" | "tests" | "__tests__" | "spec" | "specs")))
}

fn accepts(kind: RunnerKind, path: &str) -> bool {
    let ext = path.rsplit('.').next().unwrap_or("");
    match kind {
        RunnerKind::Pytest | RunnerKind::Runtests => ext == "py",
        RunnerKind::Go => ext == "go",
        RunnerKind::Node => ["js", "jsx", "ts", "tsx", "mjs", "cjs"].contains(&ext),
        RunnerKind::Cargo | RunnerKind::Other => false,
    }
}

/// A file's name with test decoration removed, for matching `foo.py` to
/// `test_foo.py`, `foo_test.py` and `foo.test.ts`.
fn core_stem(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    let stem = name.split('.').next().unwrap_or(name);
    let stem = stem.strip_prefix("test_").unwrap_or(stem);
    stem.strip_suffix("_test").unwrap_or(stem).to_string()
}

/// Whether a test file's core stem names the source file's: equal, or the
/// source stem as its last `_`-separated part (sphinx: `docstring.py` ↔
/// `test_ext_napoleon_docstring.py`; X5d).
fn stem_matches(test_stem: &str, source_stem: &str) -> bool {
    test_stem == source_stem
        || test_stem
            .strip_suffix(source_stem)
            .is_some_and(|head| head.ends_with('_'))
}

/// The test files related to the named files: a named test file itself, and
/// the tracked tests whose name matches a named source file.
fn related_test_files(kind: RunnerKind, dir: &Path, hint: &[String]) -> Vec<String> {
    if !matches!(kind, RunnerKind::Pytest | RunnerKind::Node) {
        return Vec::new();
    }
    let tracked: Vec<String> = git_output(dir, &["ls-files"])
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect();
    related_test_files_in(kind, &tracked, hint, |path| dir.join(path).is_file())
}

/// X5d: the pure core of [`related_test_files`]: `tracked` is the repo's file
/// list and `exists` says whether a NAMED test file is on disk (the baseline
/// asks the filesystem, so an untracked new test counts; the criterion
/// grounder, which has only `RepoFacts.files`, passes a list lookup). One rule
/// for the baseline and for the grounded criterion, so they cannot drift.
fn related_test_files_in(
    kind: RunnerKind,
    tracked: &[String],
    hint: &[String],
    exists: impl Fn(&str) -> bool,
) -> Vec<String> {
    if !matches!(kind, RunnerKind::Pytest | RunnerKind::Node) {
        return Vec::new();
    }
    let mut out: Vec<String> = Vec::new();
    for raw in hint {
        let path = raw.trim().trim_start_matches("./").to_string();
        if !accepts(kind, &path) {
            continue;
        }
        if is_test_path(&path) {
            if exists(&path) && !out.contains(&path) {
                out.push(path);
            }
            continue;
        }
        let stem = core_stem(&path);
        if stem.is_empty() {
            continue;
        }
        for candidate in tracked {
            if accepts(kind, candidate)
                && is_test_path(candidate)
                && stem_matches(&core_stem(candidate), &stem)
                && !out.contains(candidate)
            {
                out.push(candidate.clone());
            }
        }
    }
    out.truncate(BASELINE_MAX_RELATED_FILES);
    out
}

/// X5d (b13: the X5a-grounded criterion "run `python tests/runtests.py`" made
/// a Django worker run the WHOLE suite, 10+ minutes a run): the tests related
/// to `hint` (the goal's named paths) for a detected check `label`, by the
/// baseline's own rules. Pure: `files` is `RepoFacts.files`. `None` when the
/// label's runner is neither pytest nor runtests (those only get scoped);
/// `Some(vec![])` when it is but nothing relates. Otherwise at most `max`
/// selections: dotted runtests labels, or pytest test-file paths.
pub(crate) fn scoped_check_selection(
    label: &str,
    hint: &[String],
    files: &[String],
    max: usize,
) -> Option<Vec<String>> {
    let (kind, _) = runner_of_label(label.to_string());
    let mut picks: Vec<String> = match kind {
        RunnerKind::Pytest => {
            related_test_files_in(kind, files, hint, |p| files.iter().any(|f| f == p))
        }
        RunnerKind::Runtests => {
            // The directories directly under `tests/`, as `tests_dir_entries`
            // reads them from disk.
            let mut dirs: Vec<String> = Vec::new();
            for file in files {
                let top = file
                    .strip_prefix("tests/")
                    .and_then(|rest| rest.split_once('/'))
                    .map(|(top, _)| top);
                if let Some(top) = top {
                    if !top.starts_with('.')
                        && top != "__pycache__"
                        && !dirs.iter().any(|d| d == top)
                    {
                        dirs.push(top.to_string());
                    }
                }
            }
            runtests_labels(hint, &dirs)
        }
        _ => return None,
    };
    picks.truncate(max);
    Some(picks)
}

/// Lane V1 (b12): the `tests/runtests.py` labels related to the hint paths.
/// Pure. `tests_dir_entries` are the names of the directories directly under
/// `tests/`. A hint under `tests/` names its own module (`tests/a/b/test_c.py`
/// is `a.b.test_c`). A source hint (`django/forms/widgets.py`) is matched
/// through its package directories, deepest first, to the first that names
/// a `tests/` directory: equal (`django/db/migrations/...` is
/// `migrations`), else `<segment>_*` (`forms` is `forms_tests`), else any
/// name starting with the segment. The first segment is the project package
/// and is never matched. Capped at [`BASELINE_MAX_RELATED_FILES`]; empty when
/// nothing relates, in which case the caller must not run the whole suite.
fn runtests_labels(hint: &[String], tests_dir_entries: &[String]) -> Vec<String> {
    let mut entries: Vec<&str> = tests_dir_entries.iter().map(String::as_str).collect();
    entries.sort_unstable();
    let mut out: Vec<String> = Vec::new();
    let add = |label: String, out: &mut Vec<String>| {
        if !label.is_empty() && !out.contains(&label) {
            out.push(label);
        }
    };
    for raw in hint {
        let path = raw.trim().trim_start_matches("./");
        if !accepts(RunnerKind::Runtests, path) {
            continue;
        }
        if let Some(rest) = path.strip_prefix("tests/") {
            let module = rest.trim_end_matches(".py").replace('/', ".");
            let module = module.trim_end_matches(".__init__");
            // `tests/runtests.py` itself is the runner, not a test module.
            if module != "runtests" {
                add(module.to_string(), &mut out);
            }
            continue;
        }
        let mut segments: Vec<&str> = path.split('/').collect();
        segments.pop(); // the file name
        let packages = segments.get(1..).unwrap_or(&[]);
        for segment in packages.iter().rev() {
            let exact: Vec<&str> = entries.iter().copied().filter(|e| e == segment).collect();
            let underscored = format!("{segment}_");
            let pick: Vec<&str> = if !exact.is_empty() {
                exact
            } else {
                let under: Vec<&str> = entries
                    .iter()
                    .copied()
                    .filter(|e| e.starts_with(&underscored))
                    .collect();
                if !under.is_empty() {
                    under
                } else {
                    entries
                        .iter()
                        .copied()
                        .filter(|e| e.starts_with(segment))
                        .collect()
                }
            };
            if !pick.is_empty() {
                // A broad prefix (`db` -> `db_functions`, `dbshell`) is
                // bounded so one hint cannot fan out to dozens of packages.
                for label in pick.into_iter().take(3) {
                    add(label.to_string(), &mut out);
                }
                break;
            }
        }
    }
    out.truncate(BASELINE_MAX_RELATED_FILES);
    out
}

/// The package directories directly under `dir/tests`.
fn tests_dir_entries(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir.join("tests"))
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter(|e| e.path().is_dir())
                .filter_map(|e| e.file_name().into_string().ok())
                .filter(|name| !name.starts_with('.') && name != "__pycache__")
                .collect()
        })
        .unwrap_or_default()
}

/// The packages (directories) of the named Go files.
fn related_go_dirs(hint: &[String]) -> Vec<String> {
    let mut dirs: Vec<String> = Vec::new();
    for raw in hint {
        let path = raw.trim().trim_start_matches("./");
        if !accepts(RunnerKind::Go, path) {
            continue;
        }
        let dir = match path.rsplit_once('/') {
            Some((dir, _)) => format!("./{dir}"),
            None => ".".to_string(),
        };
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    dirs.truncate(BASELINE_MAX_RELATED_FILES);
    dirs
}

/// What to run in `dir` for the named files, or `None` without a test runner.
fn plan(dir: &Path, hint: &[String]) -> Option<Plan> {
    let (kind, base) = detect_runner(dir, hint)?;
    let program = base.split_whitespace().next().unwrap_or("").to_string();
    let (command, scope, runner) = match kind {
        RunnerKind::Pytest => {
            let files = related_test_files(kind, dir, hint);
            let head = "pytest -q -p no:cacheprovider";
            if files.is_empty() {
                (head.to_string(), BaselineScope::Suite, "pytest")
            } else {
                let quoted: Vec<String> = files.iter().map(|f| shell_quote(f)).collect();
                (
                    format!("{head} {}", quoted.join(" ")),
                    BaselineScope::Related,
                    "pytest",
                )
            }
        }
        RunnerKind::Go => {
            let dirs = related_go_dirs(hint);
            if dirs.is_empty() {
                (base.clone(), BaselineScope::Suite, "go")
            } else {
                (
                    format!("go test {}", dirs.join(" ")),
                    BaselineScope::Related,
                    "go",
                )
            }
        }
        RunnerKind::Node => {
            let files = related_test_files(kind, dir, hint);
            if files.is_empty() {
                (base.clone(), BaselineScope::Suite, "node")
            } else {
                let quoted: Vec<String> = files.iter().map(|f| shell_quote(f)).collect();
                (
                    format!("{base} -- {}", quoted.join(" ")),
                    BaselineScope::Related,
                    "node",
                )
            }
        }
        RunnerKind::Runtests => {
            let labels = runtests_labels(hint, &tests_dir_entries(dir));
            if labels.is_empty() {
                // Empty command: [`compute_in`] records `unverified`. The whole
                // suite is never the baseline (Django's takes over 10 minutes).
                (String::new(), BaselineScope::NoScope, "runtests")
            } else {
                let quoted: Vec<String> = labels.iter().map(|l| shell_quote(l)).collect();
                (
                    format!("{base} {}", quoted.join(" ")),
                    BaselineScope::Related,
                    "runtests",
                )
            }
        }
        RunnerKind::Cargo => (base.clone(), BaselineScope::Suite, "cargo"),
        RunnerKind::Other => (base.clone(), BaselineScope::Suite, program.as_str()),
    };
    Some(Plan {
        command,
        scope,
        runner: runner.to_string(),
        program,
        kind,
        base,
    })
}

// --- H8: related tests from the goal's own symbols ------------------------------
//
// Benchmark r44: every Django goal recorded `no related test labels for
// tests/runtests.py` and every sympy goal ran (and timed out on) the whole
// suite, because the goal named no file path (the issue text names classes and
// functions, not files) or named one whose test file is not called like it
// (`matrices/common.py` is tested by `test_commonmatrix.py`). The symbols the
// goal text names are found where they are DEFINED in the repo's source
// files, and the existing touched-test discovery finds the test files that
// call them. Only the repository and the goal text are read.

/// A pytest suite with at least this many test files is not run whole when
/// the goal's related tests can be found instead (sympy has ~700; a whole run
/// does not fit [`BASELINE_TIME_BOX_SECS`]).
pub const LARGE_SUITE_TEST_FILES: usize = 300;
/// At most this many goal identifiers are looked up.
const GOAL_MAX_IDENTIFIERS: usize = 40;
/// At most this many tracked source files are scanned for their definitions.
const GOAL_MAX_SCANNED_SOURCES: usize = 8_000;
/// At most this many defining source files are taken.
const GOAL_MAX_SOURCES: usize = 3;

static GOAL_IDENT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[A-Za-z_][A-Za-z0-9_]*").expect("static regex"));

/// The code-shaped identifiers in `goal_text`, in order of appearance: a word
/// of at least [`TOUCHED_MIN_SYMBOL_LEN`] characters that is camel-cased
/// (`AuthenticationForm`), snake-cased (`get_field`), called (`hstack(`),
/// accessed as an attribute (`.hstack`) or quoted in backticks. Plain prose
/// words never qualify. Pure.
fn goal_identifiers(goal_text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for found in GOAL_IDENT_RE.find_iter(goal_text) {
        let word = found.as_str();
        if word.len() < TOUCHED_MIN_SYMBOL_LEN
            || (word.starts_with("__") && word.ends_with("__"))
            || !word.chars().any(|c| c.is_ascii_alphabetic())
        {
            continue;
        }
        // Match bounds are char boundaries, so `get` always succeeds here.
        let before = goal_text
            .get(..found.start())
            .and_then(|s| s.chars().next_back());
        let after = goal_text.get(found.end()..).and_then(|s| s.chars().next());
        let core = word.trim_matches('_');
        let snake = core.contains('_');
        let camel = word
            .chars()
            .zip(word.chars().skip(1))
            .any(|(a, b)| a.is_ascii_lowercase() && b.is_ascii_uppercase());
        let code_context = before == Some('.')
            || after == Some('(')
            || (before == Some('`') && after == Some('`'));
        if (snake || camel || code_context) && !out.iter().any(|w| w == word) {
            out.push(word.to_string());
            if out.len() >= GOAL_MAX_IDENTIFIERS {
                break;
            }
        }
    }
    out
}

/// Whether `path` lies under a directory that holds tests, fixtures,
/// documentation or examples (never the definition the goal means).
fn under_non_source_dir(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let mut parts: Vec<&str> = lower.split('/').collect();
    parts.pop();
    parts.iter().any(|p| {
        matches!(
            *p,
            "test"
                | "tests"
                | "testing"
                | "__tests__"
                | "spec"
                | "specs"
                | "fixtures"
                | "doc"
                | "docs"
                | "examples"
                | "example"
                | "benchmarks"
                | "bench"
        )
    })
}

/// The tracked source files (of `tracked`, read through `read`) that DEFINE
/// one of `identifiers` (`def`, `class`, `function`, `fn`, `func`, ...), most
/// distinct definitions first, at most [`GOAL_MAX_SOURCES`]. Test files and
/// files under test/doc/example directories are never candidates.
fn goal_source_files_in(
    tracked: &[String],
    identifiers: &[String],
    read: impl Fn(&str) -> Option<String>,
) -> Vec<String> {
    if identifiers.is_empty() {
        return Vec::new();
    }
    let alternation: Vec<String> = identifiers.iter().map(|i| regex::escape(i)).collect();
    let Ok(definition) = Regex::new(&format!(
        r"(?m)^[ \t]*(?:export[ \t]+)?(?:pub(?:\([^)\n]*\))?[ \t]+)?(?:async[ \t]+)?(?:def|class|function|fn|func|struct|interface|enum|trait)[ \t]+({})\b",
        alternation.join("|")
    )) else {
        return Vec::new();
    };
    let mut hits: Vec<(String, usize)> = Vec::new();
    for path in tracked
        .iter()
        .filter(|p| {
            lang_for_ext(ext_of(p)).is_some() && !is_test_path(p) && !under_non_source_dir(p)
        })
        .take(GOAL_MAX_SCANNED_SOURCES)
    {
        let Some(text) = read(path) else { continue };
        let defined: BTreeSet<&str> = definition
            .captures_iter(&text)
            .filter_map(|c| c.get(1).map(|m| m.as_str()))
            .collect();
        if !defined.is_empty() {
            hits.push((path.clone(), defined.len()));
        }
    }
    hits.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| a.0.matches('/').count().cmp(&b.0.matches('/').count()))
            .then_with(|| a.0.cmp(&b.0))
    });
    hits.into_iter()
        .take(GOAL_MAX_SOURCES)
        .map(|(path, _)| path)
        .collect()
}

/// The files the touched-test discovery starts from: `hint`, and — when the
/// hint names no source file of a known language — the source files that
/// define the identifiers the goal text names. Reads only tracked files inside
/// `root`. Blocking.
fn goal_named_files(root: &Path, hint: &[String], goal_text: &str) -> Vec<String> {
    let mut named: Vec<String> = hint.to_vec();
    let hint_has_source = hint
        .iter()
        .any(|p| lang_for_ext(ext_of(p.trim())).is_some());
    if hint_has_source || goal_text.trim().is_empty() {
        return named;
    }
    let identifiers = goal_identifiers(goal_text);
    if identifiers.is_empty() {
        return named;
    }
    let Ok(canon_root) = std::fs::canonicalize(root) else {
        return named;
    };
    let tracked: Vec<String> = git_output(root, &["ls-files"])
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect();
    let read = |rel: &str| -> Option<String> {
        let file = checkout_file(&canon_root, rel)?;
        if std::fs::metadata(&file).ok()?.len() > TOUCHED_MAX_FILE_BYTES {
            return None;
        }
        std::fs::read_to_string(file).ok()
    };
    for source in goal_source_files_in(&tracked, &identifiers, read) {
        if !named.contains(&source) {
            named.push(source);
        }
    }
    named
}

/// The related selections for `kind` found from the goal: pytest test-file
/// paths, or `tests/runtests.py` labels (the test modules that call the goal's
/// symbols, converted to dotted labels; else the test packages of the
/// defining source files). Empty for other runners or when nothing relates.
/// Blocking.
fn discovered_selection(
    dir: &Path,
    kind: RunnerKind,
    hint: &[String],
    goal_text: &str,
) -> Vec<String> {
    if !matches!(kind, RunnerKind::Pytest | RunnerKind::Runtests) {
        return Vec::new();
    }
    let named = goal_named_files(dir, hint, goal_text);
    if named.is_empty() {
        return Vec::new();
    }
    let discovered: Vec<String> = discover_touched_tests(dir, &named, goal_text)
        .files
        .into_iter()
        .filter(|f| accepts(kind, f))
        .collect();
    match kind {
        RunnerKind::Pytest => {
            let mut files = discovered;
            for file in related_test_files(kind, dir, &named) {
                if !files.contains(&file) {
                    files.push(file);
                }
            }
            files.truncate(BASELINE_MAX_RELATED_FILES);
            files
        }
        RunnerKind::Runtests => {
            let entries = tests_dir_entries(dir);
            let modules = runtests_labels(&discovered, &entries);
            if modules.is_empty() {
                runtests_labels(&named, &entries)
            } else {
                modules
            }
        }
        _ => Vec::new(),
    }
}

/// `plan` re-scoped to `selections` (pytest files or runtests labels). `None`
/// for another runner or no selection. Pure.
fn related_plan(plan: &Plan, selections: &[String]) -> Option<Plan> {
    if selections.is_empty() {
        return None;
    }
    let quoted: Vec<String> = selections.iter().map(|s| shell_quote(s)).collect();
    let command = match plan.kind {
        RunnerKind::Pytest => format!("pytest -q -p no:cacheprovider {}", quoted.join(" ")),
        RunnerKind::Runtests => format!("{} {}", plan.base, quoted.join(" ")),
        _ => return None,
    };
    Some(Plan {
        command,
        scope: BaselineScope::Related,
        ..plan.clone()
    })
}

/// How many tracked pytest test files `dir` has.
fn pytest_test_file_count(dir: &Path) -> usize {
    git_output(dir, &["ls-files"])
        .unwrap_or_default()
        .lines()
        .filter(|p| accepts(RunnerKind::Pytest, p) && is_test_path(p))
        .count()
}

/// Whether `plan` should be re-scoped from the goal before it runs: a runtests
/// plan with no label from the named files, or a whole-suite pytest plan in a
/// repository with [`LARGE_SUITE_TEST_FILES`] or more test files.
fn wants_discovery(plan: &Plan, test_files: impl FnOnce() -> usize) -> bool {
    match plan.kind {
        RunnerKind::Runtests => plan.command.is_empty(),
        RunnerKind::Pytest => {
            plan.scope == BaselineScope::Suite && test_files() >= LARGE_SUITE_TEST_FILES
        }
        _ => false,
    }
}

/// Whether a whole-suite record gave up for want of time (the run or its
/// collection timed out), so a related run is worth a second try.
fn suite_ran_out_of_time(record: &BaselineTests) -> bool {
    record.scope == BaselineScope::Suite
        && !record.is_ok()
        && (record.reason.starts_with("timeout:") || record.reason.contains("collection_timeout"))
}

/// `plan` re-scoped to the goal's related tests, when any are found.
async fn rescoped_plan(cwd: &Path, plan: &Plan, hint: &[String], goal_text: &str) -> Option<Plan> {
    let selections = {
        let (dir, kind, hint, text) = (
            cwd.to_path_buf(),
            plan.kind,
            hint.to_vec(),
            goal_text.to_string(),
        );
        tokio::task::spawn_blocking(move || discovered_selection(&dir, kind, &hint, &text))
            .await
            .unwrap_or_default()
    };
    related_plan(plan, &selections)
}

/// [`plan`], re-scoped from the goal when [`wants_discovery`] says so.
async fn plan_with_goal(cwd: &Path, hint: &[String], goal_text: &str) -> Option<Plan> {
    let planned = plan(cwd, hint)?;
    let wanted = {
        let (dir, planned) = (cwd.to_path_buf(), planned.clone());
        tokio::task::spawn_blocking(move || {
            wants_discovery(&planned, || pytest_test_file_count(&dir))
        })
        .await
        .unwrap_or(false)
    };
    if wanted {
        if let Some(rescoped) = rescoped_plan(cwd, &planned, hint, goal_text).await {
            return Some(rescoped);
        }
    }
    Some(planned)
}

// --- running ------------------------------------------------------------------

#[derive(Debug)]
enum RunEnd {
    Exited,
    TimedOut,
    SpawnError(String),
}

struct RunResult {
    exit: Option<i32>,
    output: String,
    end: RunEnd,
}

impl RunResult {
    /// The command ran to an exit (its output is its own, not a harness note).
    fn end_is_exit(&self) -> bool {
        matches!(self.end, RunEnd::Exited)
    }
}

/// Run `command` through `sh -c` in `cwd` with `env` on top of the inherited
/// environment and the per-run bytecode isolation verify gives every check.
async fn run_command(
    command: &str,
    cwd: &Path,
    env: &[(String, String)],
    time_box_secs: u64,
) -> RunResult {
    let mut cmd = tokio::process::Command::new("sh");
    cmd.arg("-c")
        .arg(command)
        .current_dir(cwd)
        .envs(env.iter().cloned());
    let _bytecode_dir = isolate_bytecode(&mut cmd);
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    // b19: the baseline run is a `sh -c` over pytest too; kill its whole group
    // on timeout or runaway output, not just the shell.
    lead_own_process_group(&mut cmd);
    // permagent-dispatch: seam=verifier_command_v1 class=excluded reason=deterministic_local authority=verification_contract
    let child = match cmd.spawn() {
        Ok(child) => child,
        Err(error) => {
            return RunResult {
                exit: None,
                output: String::new(),
                end: RunEnd::SpawnError(error.to_string()),
            }
        }
    };
    let result = match wait_bounded_in_group(child, time_box_secs, CHECK_OUTPUT_CAP_BYTES).await {
        BoundedRun::Exited(output) => {
            let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
            text.push_str(&String::from_utf8_lossy(&output.stderr));
            RunResult {
                exit: output.status.code(),
                output: text,
                end: RunEnd::Exited,
            }
        }
        BoundedRun::Io(error) => RunResult {
            exit: None,
            output: String::new(),
            end: RunEnd::SpawnError(error),
        },
        BoundedRun::TimedOut => RunResult {
            exit: None,
            output: String::new(),
            end: RunEnd::TimedOut,
        },
        // A baseline that floods output is an unusable baseline, not a verified
        // one; `TimedOut` is the existing "no usable result" end, with the real
        // reason kept in the output for the log.
        BoundedRun::OutputCapExceeded => RunResult {
            exit: None,
            output: output_cap_reason(CHECK_OUTPUT_CAP_BYTES),
            end: RunEnd::TimedOut,
        },
    };
    // Audit evidence belongs beside bootstrap.log, outside the checkout. Keep
    // completed failures too; IDs alone cannot distinguish seed and service errors.
    if let Some((_, directory)) = env
        .iter()
        .rev()
        .find(|(key, _)| key == "PERMAGENT_AUDIT_LOG_DIR")
    {
        use std::io::Write;
        let name = if command.contains(COLLECTION_PREFIX) {
            "collection.log"
        } else {
            "smoke.log"
        };
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(Path::new(directory).join(name))
        {
            let _ = writeln!(
                file,
                "$ {command}\nexit={:?}; end={:?}\n{}",
                result.exit, result.end, result.output
            );
        }
    }
    result
}

static PASSED_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(\d+) passed\b").expect("static regex"));
// Cargo emits one result line per target, often followed by a zero-test
// doc-test summary. Aggregate all target summaries so the final empty target
// cannot erase real unit/integration test counts.
static CARGO_TEST_RESULT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^test result: (?:ok|FAILED)\. (\d+) passed; (\d+) failed(?:;|$)")
        .expect("static regex")
});
static IMPORT_ERROR_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)no module named|ModuleNotFoundError|ImportError|cannot find module")
        .expect("static regex")
});

static ANSI_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]").unwrap());
static UNITTEST_SUMMARY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^Ran (\d+) tests? in [^\n]+\n\s*\n(OK|FAILED)(?: \(([^\n]*)\))?").unwrap()
});
static UNITTEST_OUTCOME_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(failures|errors|skipped|expected failures|unexpected successes)=(\d+)").unwrap()
});
static PYTEST_OUTCOME_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(\d+) (passed|failed|errors?|skipped|xfailed|xpassed)\b").unwrap()
});

// A missing summary stays unknown. Skips and expected failures are not passes;
// unittest subtest failures can exceed testsRun, so arithmetic saturates.
fn outcome_counts(output: &str) -> (Option<u64>, Option<u64>) {
    let clean = ANSI_RE.replace_all(output, "");
    let cargo_results: Vec<_> = CARGO_TEST_RESULT_RE.captures_iter(&clean).collect();
    if !cargo_results.is_empty() {
        let (passed, failed) = cargo_results.iter().fold((0_u64, 0_u64), |totals, caps| {
            (
                totals.0.saturating_add(caps[1].parse().unwrap_or(0)),
                totals.1.saturating_add(caps[2].parse().unwrap_or(0)),
            )
        });
        return (Some(passed), Some(failed));
    }
    if let Some(caps) = UNITTEST_SUMMARY_RE.captures_iter(&clean).last() {
        let total: u64 = caps[1].parse().unwrap_or(0);
        let mut not_passed = 0;
        let mut failed = 0;
        for item in UNITTEST_OUTCOME_RE.captures_iter(caps.get(3).map_or("", |c| c.as_str())) {
            let n: u64 = item[2].parse().unwrap_or(0);
            not_passed += n;
            if matches!(&item[1], "failures" | "errors" | "unexpected successes") {
                failed += n;
            }
        }
        return (Some(total.saturating_sub(not_passed)), Some(failed));
    }
    // The last pytest summary wins; do not add mentions from tracebacks or
    // nested runner invocations. ANSI escapes can split the count and label.
    for line in clean.lines().rev() {
        if !line.contains(" in ") {
            continue;
        }
        let counts: Vec<_> = PYTEST_OUTCOME_RE.captures_iter(line).collect();
        if !counts.is_empty() {
            let mut passed = 0;
            let mut failed = 0;
            for caps in counts {
                let n: u64 = caps[1].parse().unwrap_or(0);
                match &caps[2] {
                    "passed" => passed += n,
                    "failed" | "error" | "errors" => failed += n,
                    _ => {}
                }
            }
            return (Some(passed), Some(failed));
        }
    }
    // Keep support for terse summaries from other adapters and test doubles.
    (
        PASSED_RE
            .captures_iter(&clean)
            .last()
            .and_then(|c| c[1].parse().ok()),
        None,
    )
}

fn passing_count(output: &str) -> Option<u64> {
    outcome_counts(output).0
}

/// Turn a finished run into a record. Environment errors are `unverified`.
fn classify(
    run: &RunResult,
    plan_program: &str,
    dir: &Path,
    time_box_secs: u64,
) -> (BaselineStatus, String, Vec<String>, Option<u64>) {
    let unverified = |reason: String| (BaselineStatus::Unverified, reason, Vec::new(), None);
    match &run.end {
        RunEnd::TimedOut => {
            return unverified(format!(
                "timeout: the baseline run did not finish in {time_box_secs}s"
            ))
        }
        RunEnd::SpawnError(error) => {
            return unverified(format!(
                "runner_unavailable: the runner did not start: {error}"
            ))
        }
        RunEnd::Exited => {}
    }
    let passing = passing_count(&run.output);
    if run.output.contains("ERROR collecting ")
        || run.output.contains("errors during collection")
        || run.output.contains("error during collection")
    {
        return unverified("environment: collection_failed during the test run".into());
    }
    if run.exit == Some(0) {
        return (BaselineStatus::Verified, String::new(), Vec::new(), passing);
    }
    if let Some(reason) =
        environment_block_reason(run.exit, &run.output, Some(plan_program), Some(dir))
    {
        return unverified(format!("environment: {reason}"));
    }
    let ids: Vec<String> = failing_test_ids(&run.output).into_iter().collect();
    if ids.is_empty() {
        let why = if run.exit == Some(5) {
            "no tests were collected".to_string()
        } else {
            format!(
                "the runner failed without naming a failing test (exit {})",
                run.exit.map_or("signal".to_string(), |c| c.to_string())
            )
        };
        let tail: String = run
            .output
            .chars()
            .rev()
            .take(2000)
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        return unverified(format!("runner_failed: {why}: {tail}"));
    }
    if IMPORT_ERROR_RE.is_match(&run.output) && ids.iter().all(|id| !id.contains("::")) {
        return unverified(
            "environment: test modules failed to import (collection errors), which says nothing \
             about the code under test"
                .to_string(),
        );
    }
    if ids.len() > BASELINE_MAX_IDS {
        return unverified(format!(
            "too_many_failures: {} failing ids (more than {BASELINE_MAX_IDS}) points at the \
             environment, not at the code",
            ids.len()
        ));
    }
    (BaselineStatus::Verified, String::new(), ids, passing)
}

// Astra review 2026-10-07: runner collection is an environment measurement,
// shared by dispatch, candidate checks, touched tests and the model-free audit.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CollectionReport {
    pub ok: bool,
    pub selected_tests: Vec<String>,
    pub reason: String,
}

const COLLECTION_PREFIX: &str = "PERMAGENT_COLLECTION=";
const PYTEST_COLLECTION: &str = r#"import json, os, sys, pytest
class Collection:
    def pytest_collectstart(self, collector):
        directory = os.environ.get('PERMAGENT_AUDIT_LOG_DIR')
        if directory:
            with open(os.path.join(directory, 'collection-progress.log'), 'a') as log:
                log.write(collector.nodeid + '\n')
    def pytest_collection_finish(self, session):
        print('PERMAGENT_COLLECTION=' + json.dumps([item.nodeid for item in session.items]))
raise SystemExit(pytest.main(sys.argv[1:] + ['--collect-only'], plugins=[Collection()]))
"#;
const DJANGO_COLLECTION: &str = r#"import json, runpy, sys
from django.test.runner import DiscoverRunner
def collect(self, test_labels, extra_tests=None, **kwargs):
    if extra_tests is not None:
        kwargs['extra_tests'] = extra_tests
    suite = self.build_suite(test_labels, **kwargs)
    def ids(suite):
        for test in suite:
            if test.__class__.__name__ in ('_FailedTest', 'ModuleImportFailure'):
                raise RuntimeError('collection_failed: ' + str(getattr(test, '_exception', test)))
            if hasattr(test, 'id'):
                yield test.id()
            else:
                yield from ids(test)
    print('PERMAGENT_COLLECTION=' + json.dumps(list(ids(suite))))
    return 0
DiscoverRunner.run_tests = collect
script = sys.argv[1]
sys.argv = sys.argv[1:]
sys.path.insert(0, 'tests')
runpy.run_path(script, run_name='__main__')
"#;

fn test_interpreter(env: &[(String, String)]) -> String {
    env.iter()
        .rev()
        .find(|(k, _)| k == "VIRTUAL_ENV")
        .map(|(_, v)| Path::new(v).join("bin/python").display().to_string())
        .unwrap_or_else(|| "python3".into())
}

fn python_test_tail(command: &str) -> Option<(&str, bool)> {
    if let Some(tail) = command
        .strip_prefix("pytest")
        .filter(|tail| tail.is_empty() || tail.starts_with(char::is_whitespace))
    {
        return Some((tail, true));
    }
    for python in ["python3 ", "python "] {
        if let Some(tail) = command.strip_prefix(python) {
            if let Some(args) = tail.strip_prefix("-m pytest") {
                return Some((args, true));
            }
            if tail.starts_with("tests/runtests.py") || tail.starts_with("runtests.py") {
                return Some((tail, false));
            }
        }
    }
    None
}

fn bound_test_command(command: &str, env: &[(String, String)]) -> String {
    match python_test_tail(command) {
        Some((tail, true)) => format!("{} -m pytest{tail}", shell_quote(&test_interpreter(env))),
        Some((tail, false)) => format!("{} {tail}", shell_quote(&test_interpreter(env))),
        None => command.to_string(),
    }
}

fn collection_command(command: &str, env: &[(String, String)]) -> Option<String> {
    let (tail, pytest) = python_test_tail(command)?;
    let script = if pytest {
        PYTEST_COLLECTION
    } else {
        DJANGO_COLLECTION
    };
    Some(format!(
        "{} -c {} {}",
        shell_quote(&test_interpreter(env)),
        shell_quote(script),
        tail
    ))
}

fn classify_collection(run: &RunResult) -> CollectionReport {
    let selected_tests: Vec<String> = run
        .output
        .lines()
        .filter_map(|line| line.strip_prefix(COLLECTION_PREFIX))
        .filter_map(|line| serde_json::from_str::<Vec<String>>(line).ok())
        .next_back()
        .unwrap_or_default();
    let reason = match &run.end {
        RunEnd::TimedOut => "collection_timeout".to_string(),
        RunEnd::SpawnError(error) => format!("collection_runner_unavailable: {error}"),
        RunEnd::Exited if run.exit != Some(0) => format!(
            "collection_failed: exit {:?}: {}",
            run.exit,
            run.output
                .chars()
                .rev()
                .take(2000)
                .collect::<String>()
                .chars()
                .rev()
                .collect::<String>()
        ),
        RunEnd::Exited if selected_tests.is_empty() => {
            "collection_empty: no tests collected".into()
        }
        RunEnd::Exited => String::new(),
    };
    CollectionReport {
        ok: reason.is_empty(),
        selected_tests,
        reason,
    }
}

async fn collect_tests(
    command: &str,
    cwd: &Path,
    env: &[(String, String)],
    secs: u64,
) -> Option<CollectionReport> {
    let command = collection_command(command, env)?;
    let started = Instant::now();
    let mut attempted = BTreeSet::new();
    loop {
        let remaining = secs.saturating_sub(started.elapsed().as_secs());
        if remaining == 0 {
            return Some(CollectionReport {
                ok: false,
                selected_tests: Vec::new(),
                reason: "collection_timeout".into(),
            });
        }
        let run = run_command(&command, cwd, env, remaining).await;
        let report = classify_collection(&run);
        let pins = worktree_env::legacy_findings(&run.output).pins;
        if report.ok
            || !matches!(run.end, RunEnd::Exited)
            || pins.is_empty()
            || attempted.len() >= 4
            || !attempted.insert(pins.join(","))
        {
            return Some(report);
        }
        let remaining = secs.saturating_sub(started.elapsed().as_secs());
        let root = cwd.to_path_buf();
        let repair_env = env.to_vec();
        let output = run.output;
        let repaired = tokio::task::spawn_blocking(move || {
            worktree_env::repair_collection_dependencies(&root, &repair_env, &output, remaining)
        })
        .await
        .unwrap_or(false);
        if !repaired {
            return Some(report);
        }
    }
}

async fn run_collected_command(
    command: &str,
    cwd: &Path,
    env: &[(String, String)],
    secs: u64,
) -> (RunResult, Option<CollectionReport>) {
    let started = Instant::now();
    let collection = collect_tests(command, cwd, env, secs).await;
    if let Some(failed) = collection.as_ref().filter(|c| !c.ok) {
        return (
            RunResult {
                exit: None,
                output: failed.reason.clone(),
                end: RunEnd::SpawnError(failed.reason.clone()),
            },
            collection,
        );
    }
    let remaining = secs.saturating_sub(started.elapsed().as_secs());
    if remaining == 0 {
        return (
            RunResult {
                exit: None,
                output: String::new(),
                end: RunEnd::TimedOut,
            },
            collection,
        );
    }
    (
        run_command(&bound_test_command(command, env), cwd, env, remaining).await,
        collection,
    )
}

/// Run `command` and build the record for it.
#[allow(clippy::too_many_arguments)]
async fn execute_baseline(
    command: &str,
    scope: BaselineScope,
    runner: &str,
    program: &str,
    cwd: &Path,
    env: &[(String, String)],
    tree: &str,
    time_box_secs: u64,
) -> BaselineTests {
    execute_baseline_with_collection(
        command,
        scope,
        runner,
        program,
        cwd,
        env,
        tree,
        time_box_secs,
    )
    .await
    .0
}

#[allow(clippy::too_many_arguments)]
async fn execute_baseline_with_collection(
    command: &str,
    scope: BaselineScope,
    runner: &str,
    program: &str,
    cwd: &Path,
    env: &[(String, String)],
    tree: &str,
    time_box_secs: u64,
) -> (BaselineTests, Option<CollectionReport>) {
    let started = Instant::now();
    let (run, collection) = run_collected_command(command, cwd, env, time_box_secs).await;
    let (status, mut reason, failing_ids, passing) = classify(&run, program, cwd, time_box_secs);
    if let Some(failed) = collection.as_ref().filter(|c| !c.ok) {
        reason = format!("environment: {}", failed.reason);
    }
    let record = BaselineTests {
        recorded_at: chrono::Utc::now().to_rfc3339(),
        command: command.to_string(),
        scope,
        runner: runner.to_string(),
        failing_ids,
        passing_count: passing,
        status,
        reason,
        duration_secs: started.elapsed().as_secs(),
        tree_hash: tree.to_string(),
        tree: String::new(),
        touched_file_tests: None,
    };
    (record, collection)
}

/// The environment of a run in `cwd`, taken from `env_source` (the worker's
/// worktree, whose prepared environment it is). For Python the checkout being
/// tested goes first on `PYTHONPATH`, so an editable install pointing at
/// another tree does not answer for it.
fn run_env(cwd: &Path, env_source: &Path, kind: RunnerKind) -> Vec<(String, String)> {
    let mut env = child_process_env(Some(env_source), None);
    if matches!(kind, RunnerKind::Pytest | RunnerKind::Runtests) {
        let old = env
            .iter()
            .rev()
            .find(|(k, _)| k == "PYTHONPATH")
            .map(|(_, v)| v.clone())
            .or_else(|| std::env::var("PYTHONPATH").ok())
            .filter(|v| !v.is_empty());
        let mut path = cwd.display().to_string();
        let src = cwd.join("src");
        if src.is_dir() {
            path = format!("{path}:{}", src.display());
        }
        if let Some(old) = old {
            path = format!("{path}:{old}");
        }
        env.push(("PYTHONPATH".to_string(), path));
    }
    env
}

/// Plan and run the baseline in `cwd`. `goal_text` (the issue text; may be
/// empty) scopes the run when the hint does not (H8): a runtests repo gets
/// the labels of the test modules that call the goal's symbols, a large
/// pytest suite gets the related test files instead of the whole suite, and a
/// whole-suite run that runs out of time is retried on the related files.
async fn compute_in(
    cwd: &Path,
    env_source: &Path,
    hint: &[String],
    goal_text: &str,
    tree: &str,
    time_box_secs: u64,
) -> BaselineTests {
    let Some(plan) = plan_with_goal(cwd, hint, goal_text).await else {
        let mut record = BaselineTests::unverified("no_runner: no test command could be detected");
        record.tree_hash = tree.to_string();
        return record;
    };
    if plan.command.is_empty() {
        let mut record = BaselineTests::unverified(
            "no related test labels for tests/runtests.py (none from the named files or from the \
             symbols the goal names)",
        );
        record.tree_hash = tree.to_string();
        return record;
    }
    let env = run_env(cwd, env_source, plan.kind);
    let record = execute_baseline(
        &plan.command,
        plan.scope,
        &plan.runner,
        &plan.program,
        cwd,
        &env,
        tree,
        time_box_secs,
    )
    .await;
    if !suite_ran_out_of_time(&record) {
        return record;
    }
    let Some(related) = rescoped_plan(cwd, &plan, hint, goal_text).await else {
        return record;
    };
    let mut retried = execute_baseline(
        &related.command,
        related.scope,
        &related.runner,
        &related.program,
        cwd,
        &env,
        tree,
        time_box_secs,
    )
    .await;
    retried.duration_secs += record.duration_secs;
    retried
}

/// X4a: the same test command the baseline recorded, run on a candidate's tree.
/// The returned record's `failing_ids` are the tests failing AFTER the change;
/// an `unverified` record (the baseline was not measured, the runner did not
/// start, a timeout, an environment error) says nothing and the acceptance
/// filter treats it as "tests not run". Never a failure on its own.
pub async fn run_recorded_on_candidate(
    worktree: &Path,
    baseline: &BaselineTests,
    time_box_secs: u64,
) -> BaselineTests {
    run_recorded_on_candidate_with_wall(
        worktree,
        baseline,
        time_box_secs,
        super::goal_engine::remaining_run_wall(),
        super::goal_engine::run_wall_reserve(),
    )
    .await
}

fn candidate_check_wall(remaining_wall: Option<Duration>, reserve: Duration) -> Option<Duration> {
    super::goal_engine::check_time_box(None, remaining_wall, reserve)
}

fn phase_time_box(configured: Duration, shared_left: Duration) -> Duration {
    configured.min(shared_left)
}

fn timeout_secs_left(deadline: Instant, configured_secs: u64) -> u64 {
    let left = phase_time_box(
        Duration::from_secs(configured_secs),
        deadline.saturating_duration_since(Instant::now()),
    );
    left.as_secs()
        .saturating_add(u64::from(left.subsec_nanos() != 0))
}

fn candidate_wall_timeout(reason: &str) -> BaselineTests {
    BaselineTests::unverified(format!(
        "timeout: {reason}; preserving wall time for review and landing"
    ))
}

async fn run_recorded_on_candidate_with_wall(
    worktree: &Path,
    baseline: &BaselineTests,
    time_box_secs: u64,
    remaining_wall: Option<Duration>,
    reserve: Duration,
) -> BaselineTests {
    if !baseline.is_ok() || baseline.command.trim().is_empty() {
        return BaselineTests::unverified(
            "no_baseline: there is no measured baseline command to re-run on the candidate",
        );
    }
    // A bounded headless run gets one deadline for the primary and touched-file
    // checks together. Interactive/unbounded runs retain their existing
    // independent 300 s and 240 s boxes.
    let deadline =
        candidate_check_wall(remaining_wall, reserve).map(|available| Instant::now() + available);
    let primary_secs = deadline.map_or(time_box_secs, |deadline| {
        timeout_secs_left(deadline, time_box_secs)
    });
    if primary_secs == 0 {
        return candidate_wall_timeout("no run wall remains for candidate baseline checks");
    }
    let kind = match baseline.runner.as_str() {
        "pytest" => RunnerKind::Pytest,
        "runtests" => RunnerKind::Runtests,
        "cargo" => RunnerKind::Cargo,
        "go" => RunnerKind::Go,
        "node" => RunnerKind::Node,
        _ => RunnerKind::Other,
    };
    let program = baseline
        .command
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_string();
    let tree = {
        let dir = worktree.to_path_buf();
        tokio::task::spawn_blocking(move || tree_hash(&dir))
            .await
            .unwrap_or_default()
    };
    let primary_secs = deadline.map_or(time_box_secs, |deadline| {
        timeout_secs_left(deadline, time_box_secs)
    });
    if primary_secs == 0 {
        return candidate_wall_timeout("no run wall remains for the primary candidate check");
    }
    let env = run_env(worktree, worktree, kind);
    let mut after = execute_baseline(
        &baseline.command,
        baseline.scope,
        &baseline.runner,
        &program,
        worktree,
        &env,
        &tree,
        primary_secs,
    )
    .await;
    // Lane T2: the whole files of the tests that exercise the touched symbols,
    // on the same tree. Interactive runs keep their own time box; bounded runs
    // use what remains of the shared candidate deadline. Their failing ids
    // join the after-change set, so the comparison every consumer already
    // makes (the baseline's `failing_ids` carry the seed's) sees a test that
    // passed at the seed and fails here as newly failing.
    if after.is_ok() {
        // A newly failing primary test is already a conclusive Fail. Returning
        // it now both preserves that evidence and avoids replacing it with an
        // Unverified result if the secondary touched-file run hits the wall.
        if deadline.is_some() && !newly_failing(baseline, &after.failing_ids).new.is_empty() {
            return after;
        }
        if let Some(before) = baseline
            .touched_file_tests
            .as_ref()
            .filter(|t| t.is_ok() && !t.files.is_empty() && touched_enabled())
        {
            let touched_secs = deadline.map_or(TOUCHED_TIME_BOX_SECS, |deadline| {
                timeout_secs_left(deadline, TOUCHED_TIME_BOX_SECS)
            });
            if touched_secs == 0 {
                let mut touched = before.clone();
                touched.status_after = Some(BaselineStatus::Unverified);
                touched.reason_after =
                    "timeout: no shared candidate-check wall remains for touched-file tests".into();
                after.touched_file_tests = Some(touched);
                after.status = BaselineStatus::Unverified;
                after.reason = "timeout: the primary candidate check completed, but touched-file \
                    tests did not run before the review and landing reserve"
                    .into();
                after.failing_ids.clear();
                after.passing_count = None;
                return after;
            }
            let ran = run_touched_after(worktree, kind, &program, before, touched_secs).await;
            if ran.status_after == Some(BaselineStatus::Verified) {
                let mut ids: BTreeSet<String> = after.failing_ids.iter().cloned().collect();
                ids.extend(ran.failing_ids_after.iter().flatten().cloned());
                after.failing_ids = ids.into_iter().collect();
            }
            // Astra review 2026-10-07: a failed collection of relevant touched
            // tests cannot leave the parent baseline marked OK.
            if ran.reason_after.contains("collection_") {
                after.status = BaselineStatus::Unverified;
                after.reason = ran.reason_after.clone();
                after.failing_ids.clear();
                after.passing_count = None;
            }
            // A timed-out touched-file check is only a partial candidate
            // measurement. It must not be represented as a full pass.
            if deadline.is_some() && ran.reason_after.starts_with("timeout:") {
                after.status = BaselineStatus::Unverified;
                after.reason = ran.reason_after.clone();
                after.failing_ids.clear();
                after.passing_count = None;
            }
            after.touched_file_tests = Some(ran);
        }
    }
    after
}

// Audit coverage is deliberately independent of the real-run touched-file
// selector. Collect the configured whole suite, then execute at most ten IDs.
const AUDIT_COLLECTION_SECS: u64 = 300;
const AUDIT_SMOKE_SECS: u64 = 180;
const AUDIT_SMOKE_TESTS: usize = 10;

fn audit_suite_command(workspace: &Path, hint: &[String]) -> Option<(&'static str, RunnerKind)> {
    if workspace.join("tests/runtests.py").is_file() {
        Some((
            "python tests/runtests.py --parallel 1 --noinput",
            RunnerKind::Runtests,
        ))
    } else if detect_runner(workspace, hint)?.0 == RunnerKind::Pytest {
        Some(("pytest -q -p no:cacheprovider", RunnerKind::Pytest))
    } else {
        None
    }
}

// Whole-suite collection still covers these tests. A short environment smoke
// prefers ordinary tests to explicitly named benchmark/performance workloads.
fn expensive_smoke_id(id: &str) -> bool {
    id.split(|c: char| !c.is_ascii_alphanumeric()).any(|part| {
        matches!(
            part.to_ascii_lowercase().as_str(),
            "benchmark" | "benchmarks" | "performance" | "slow"
        )
    })
}

fn audit_smoke_sample(
    workspace: &Path,
    kind: RunnerKind,
    hint: &[String],
    collected: &[String],
) -> Vec<String> {
    let related = match kind {
        RunnerKind::Runtests => runtests_labels(hint, &tests_dir_entries(workspace)),
        _ => related_test_files(kind, workspace, hint),
    };
    let matches_hint = |id: &str| {
        related.iter().any(|path| {
            id == path
                || id.starts_with(&format!("{path}::"))
                || id.starts_with(&format!("{path}."))
        })
    };
    let mut ids = collected.to_vec();
    ids.sort();
    ids.dedup();
    // Prefer relevant collected IDs, then fill the bounded sample in stable order.
    ids.sort_by_key(|id| (expensive_smoke_id(id), !matches_hint(id)));
    ids.truncate(AUDIT_SMOKE_TESTS);
    ids
}

async fn audit_collection_and_smoke(
    workspace: &Path,
    hint: &[String],
    env: &[(String, String)],
) -> (BaselineTests, Option<CollectionReport>, Vec<String>) {
    let Some((command, kind)) = audit_suite_command(workspace, hint) else {
        return (
            BaselineTests::unverified("collection_unsupported: no audit collection adapter"),
            None,
            Vec::new(),
        );
    };
    let collection = collect_tests(command, workspace, env, AUDIT_COLLECTION_SECS).await;
    let Some(collected) = collection.as_ref().filter(|c| c.ok) else {
        let reason = collection
            .as_ref()
            .map(|c| c.reason.as_str())
            .unwrap_or("collection_unsupported");
        return (
            BaselineTests::unverified(format!("environment: {reason}")),
            collection,
            Vec::new(),
        );
    };
    let sample = audit_smoke_sample(workspace, kind, hint, &collected.selected_tests);
    let smoke = format!(
        "{command} {}",
        sample
            .iter()
            .map(|id| shell_quote(id))
            .collect::<Vec<_>>()
            .join(" ")
    );
    let runner = if kind == RunnerKind::Runtests {
        "runtests"
    } else {
        "pytest"
    };
    let record = execute_baseline(
        &smoke,
        BaselineScope::Related,
        runner,
        runner,
        workspace,
        env,
        &tree_hash(workspace),
        AUDIT_SMOKE_SECS,
    )
    .await;
    (record, collection, sample)
}

fn audit_interpreter_ok(
    probe: &serde_json::Value,
    env: &[(String, String)],
    runtime: Option<&str>,
) -> bool {
    let venv = env
        .iter()
        .rev()
        .find(|(key, _)| key == "VIRTUAL_ENV")
        .map(|(_, value)| value.as_str());
    venv.is_some()
        && probe["executable"].as_str() == Some(test_interpreter(env).as_str())
        && probe["prefix"].as_str() == venv
        && runtime
            .and_then(|r| r.strip_prefix("Python "))
            .and_then(|r| r.split_whitespace().next())
            .is_some_and(|version| probe["version"].as_str() == Some(version))
}

/// Model-free environment gate: real bootstrap and runner adapters, whole-suite
/// collection, bounded smoke; the real-run selection plan is reported separately.
pub async fn audit_environment(
    workspace: &Path,
    prompt: &str,
) -> anyhow::Result<serde_json::Value> {
    let workspace = std::fs::canonicalize(workspace)?;
    let parent = workspace.parent().unwrap_or(&workspace);
    let layout = worktree_env::EnvLayout::at(
        if parent
            .file_name()
            .is_some_and(|n| n == ".permagent-env-audit")
        {
            parent.to_path_buf()
        } else {
            parent.join(".permagent-env-audit")
        },
    );
    #[cfg(not(windows))]
    let path = super::developer::shell::shared_login_path()
        .get()
        .await
        .map(|path| path.to_string());
    #[cfg(windows)]
    let path = std::env::var("PATH").ok();
    let run_id = format!(
        "audit-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
    );
    let bootstrap_run_id = run_id.clone();
    let root = workspace.clone();
    let bootstrap_layout = layout.clone();
    let bootstrap = tokio::task::spawn_blocking(move || {
        worktree_env::bootstrap_with(
            &root,
            &bootstrap_run_id,
            &bootstrap_layout,
            &worktree_env::SystemRunner { path },
            worktree_env::BootstrapOptions {
                timeout: Duration::from_secs(worktree_env::DEFAULT_BOOTSTRAP_TIMEOUT_SECS),
                policy: worktree_env::BootstrapPolicy::Allowed,
            },
        )
    })
    .await?;
    let tracked = git_output(&workspace, &["ls-files"]).unwrap_or_default();
    let hint: Vec<String> = tracked
        .lines()
        .filter(|p| {
            prompt.contains(*p)
                || Path::new(p)
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.ends_with(".py") && prompt.contains(name))
        })
        .map(str::to_string)
        .collect();
    let ecosystems = preferred_ecosystems(&workspace, &hint);
    let readiness = worktree_env::environment_readiness_in(&layout, &run_id, Some(&ecosystems));
    let bootstrap_ok = matches!(readiness, EnvironmentReadiness::Ready);
    let activation: worktree_env::Activation =
        serde_json::from_str(&std::fs::read_to_string(layout.activation_path(&run_id))?)?;
    let base_path = std::env::var("PATH").ok();
    let mut env = run_env(&workspace, &workspace, RunnerKind::Pytest);
    env.extend(activation.child_env(base_path.as_deref()));
    let interpreter_probe = run_command(
        &format!(
            "{} -c {}",
            shell_quote(&test_interpreter(&env)),
            shell_quote("import json, sys; print(json.dumps(dict(executable=sys.executable, prefix=sys.prefix, version='.'.join(map(str, sys.version_info[:3])))))")
        ),
        &workspace,
        &env,
        15,
    )
    .await;
    let probe: serde_json::Value =
        serde_json::from_str(interpreter_probe.output.trim()).unwrap_or_default();
    let runtime = bootstrap
        .projects
        .iter()
        .find(|p| p.ecosystem == worktree_env::Ecosystem::Python)
        .and_then(|p| p.runtime.as_deref());
    let interpreter_ok =
        interpreter_probe.exit == Some(0) && audit_interpreter_ok(&probe, &env, runtime);
    let real_plan = plan(&workspace, &hint);
    let real_run_selection = real_plan.as_ref().map(|p| {
        serde_json::json!({
            "hint_files": hint, "hint_source": "issue_text",
            "command": p.command, "scope": p.scope, "runner": p.runner,
            "status": if p.command.is_empty() { "no_related_tests" } else { "planned" },
            "executed": false,
        })
    });
    let audit_log_dir = layout.run_dir(&run_id);
    env.push((
        "PERMAGENT_AUDIT_LOG_DIR".into(),
        audit_log_dir.display().to_string(),
    ));
    let (mut record, collection, selected) = if !bootstrap_ok {
        (
            BaselineTests::unverified(format!("bootstrap_failed: {readiness:?}")),
            None,
            Vec::new(),
        )
    } else if !interpreter_ok {
        (
            BaselineTests::unverified(
                "interpreter_mismatch: probe does not match the prepared environment",
            ),
            None,
            Vec::new(),
        )
    } else {
        audit_collection_and_smoke(&workspace, &hint, &env).await
    };
    let smoke_output = std::fs::read_to_string(audit_log_dir.join("smoke.log")).unwrap_or_default();
    if record.is_ok() && !record.failing_ids.is_empty() && smoke_service_failure(&smoke_output) {
        record.status = BaselineStatus::Unverified;
        record.reason = "external_service_failure: smoke output contains a transport or TLS failure; see smoke_log".into();
    }
    if record.is_ok() && record.passing_count.is_none() {
        record.status = BaselineStatus::Unverified;
        record.reason = "missing_counts: smoke completed without a recognized summary".into();
    } else if record.is_ok() && record.passing_count == Some(0) && record.failing_ids.is_empty() {
        record.status = BaselineStatus::Unverified;
        record.reason = "smoke_no_passes: the sample produced no passing or failing tests".into();
    }
    let status = if !record.is_ok() {
        "unverified"
    } else if record.failing_ids.is_empty() {
        "passed"
    } else {
        "failed"
    };
    let (_, failed_count) = outcome_counts(&smoke_output);
    let failed_count =
        failed_count.or_else(|| record.is_ok().then_some(record.failing_ids.len() as u64));
    let mut baseline = serde_json::to_value(&record)?;
    baseline["failing_count"] = serde_json::json!(failed_count);
    Ok(serde_json::json!({
        "bootstrap_ok": bootstrap_ok,
        "bootstrap_log": bootstrap.log_path,
        "interpreter_used": probe["executable"],
        "interpreter_version": probe["version"],
        "interpreter_ok": interpreter_ok,
        "real_run_selection": real_run_selection,
        "selected_tests": selected,
        "collection_scope": "whole_suite",
        "collection_timeout_secs": AUDIT_COLLECTION_SECS,
        "smoke_timeout_secs": AUDIT_SMOKE_SECS,
        "smoke_max_tests": AUDIT_SMOKE_TESTS,
        "collection_ok": collection.as_ref().map(|c| c.ok),
        "baseline_run_status": status,
        "failure_class": audit_failure_class(&record.reason, &record.failing_ids),
        "baseline": baseline,
        "baseline_failure_provenance": if record.failing_ids.is_empty() { "none" } else { "observed_on_seed; causality_not_inferred" },
        "collection_log": audit_log_dir.join("collection.log"),
        "collection_progress_log": audit_log_dir.join("collection-progress.log"),
        "smoke_log": audit_log_dir.join("smoke.log"),
        "collection": collection,
    }))
}

fn smoke_service_failure(output: &str) -> bool {
    static TRANSPORT_ERROR: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"(?m)(?:ConnectionError|ConnectionRefusedError|ConnectionResetError|NameResolutionError|socket\.gaierror):|Network is unreachable|CERTIFICATE_VERIFY_FAILED",
    ).unwrap()
    });
    TRANSPORT_ERROR.is_match(output)
}

fn audit_failure_class(reason: &str, failing: &[String]) -> &'static str {
    if reason.starts_with("external_service_failure") {
        "external_service_failure"
    } else if reason.starts_with("interpreter_mismatch") {
        "interpreter_mismatch"
    } else if reason.contains("pkg_resources") {
        "missing_pkg_resources"
    } else if reason.contains("collection_empty") {
        "no_tests_collected"
    } else if reason.contains("collection_timeout") {
        "collection_timeout"
    } else if reason.contains("collection_unsupported") {
        "collection_unsupported"
    } else if reason.contains("collection_") {
        "collection_failed"
    } else if reason.starts_with("bootstrap_") {
        "bootstrap_failed"
    } else if reason.contains("timeout") {
        "baseline_timeout"
    } else if reason.starts_with("no_runner") {
        "no_runner_or_related_tests"
    } else if !reason.is_empty() {
        "environment_or_runner_failed"
    } else if !failing.is_empty() {
        "baseline_test_failures"
    } else {
        "none"
    }
}

// --- offline (replay) ----------------------------------------------------------

/// The baseline of a kept run's workspace at its seed commit: the seed is
/// checked out in a detached temporary worktree of the same repository (the
/// kept workspace is never touched), the related tests run there with the
/// kept workspace's prepared environment, and the temporary worktree is
/// removed. Async form of [`compute_baseline_offline`].
pub async fn compute_baseline_at_commit(
    worktree: &Path,
    seed_commit: &str,
    scope_hint: &[String],
) -> BaselineTests {
    compute_baseline_at_commit_for_goal(worktree, seed_commit, scope_hint, "").await
}

/// [`compute_baseline_at_commit`] with the goal's text, which scopes the run
/// when the hint does not (H8).
async fn compute_baseline_at_commit_for_goal(
    worktree: &Path,
    seed_commit: &str,
    scope_hint: &[String],
    goal_text: &str,
) -> BaselineTests {
    let temp = match tempfile::Builder::new()
        .prefix("permagent-baseline-")
        .tempdir()
    {
        Ok(temp) => temp,
        Err(error) => return BaselineTests::unverified(format!("seed_checkout_failed: {error}")),
    };
    let seed_dir = temp.path().join("seed");
    let added = tokio::process::Command::new("git")
        .arg("-C")
        .arg(worktree)
        .args(NO_PROJECT_HOOKS)
        .args(["worktree", "add", "--detach"])
        .arg(&seed_dir)
        .arg(seed_commit)
        .stdin(std::process::Stdio::null())
        .output()
        .await;
    match added {
        Ok(output) if output.status.success() => {}
        Ok(output) => {
            return BaselineTests::unverified(format!(
                "seed_checkout_failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ))
        }
        Err(error) => return BaselineTests::unverified(format!("seed_checkout_failed: {error}")),
    }
    mirror_generated(worktree, &seed_dir).await;
    let tree = {
        let dir = seed_dir.clone();
        tokio::task::spawn_blocking(move || tree_hash(&dir))
            .await
            .unwrap_or_default()
    };
    let mut record = compute_in(
        &seed_dir,
        worktree,
        scope_hint,
        goal_text,
        &tree,
        BASELINE_TIME_BOX_SECS,
    )
    .await;
    // Lane T2: the same seed checkout answers for the touched tests' whole files.
    if let Some(touched) = touched_at_seed(
        &seed_dir,
        worktree,
        scope_hint,
        goal_text,
        TOUCHED_TIME_BOX_SECS,
    )
    .await
    {
        merge_touched_before(&mut record, touched);
    }
    record.tree = TREE_DETACHED.to_string();
    let _ = tokio::process::Command::new("git")
        .arg("-C")
        .arg(worktree)
        .args(["worktree", "remove", "--force"])
        .arg(&seed_dir)
        .stdin(std::process::Stdio::null())
        .output()
        .await;
    let _ = tokio::process::Command::new("git")
        .arg("-C")
        .arg(worktree)
        .args(["worktree", "prune"])
        .stdin(std::process::Stdio::null())
        .output()
        .await;
    record
}

/// X1c: the baseline of `worktree`'s repository at `seed_commit`, for the eval
/// replay to re-score recorded candidates with a real baseline. Blocking; safe
/// to call from inside or outside an async runtime (it runs on its own thread).
pub fn compute_baseline_offline(
    worktree: &Path,
    seed_commit: &str,
    scope_hint: &[String],
) -> BaselineTests {
    let worktree = worktree.to_path_buf();
    let seed = seed_commit.to_string();
    let hint = scope_hint.to_vec();
    let joined = std::thread::spawn(move || {
        crate::icloud::thread_start_hook();
        match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .on_thread_start(crate::icloud::thread_start_hook)
            .build()
        {
            Ok(runtime) => runtime.block_on(compute_baseline_at_commit(&worktree, &seed, &hint)),
            Err(error) => BaselineTests::unverified(format!("runtime_unavailable: {error}")),
        }
    })
    .join();
    joined.unwrap_or_else(|_| BaselineTests::unverified("baseline_panicked"))
}

// --- the card -------------------------------------------------------------------

async fn existing_record(pool: &sqlx::Pool<sqlx::Sqlite>, card_id: &str) -> Option<BaselineTests> {
    let card = crate::cards::get_card(pool, card_id).await.ok()??;
    BaselineTests::from_card_metadata(&card.metadata_json)
}

/// Write `record` under its own key with `merge_card_metadata`, unless the card
/// already holds an `ok` record. `true` when written.
pub async fn write_record(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card_id: &str,
    record: &BaselineTests,
) -> bool {
    if existing_record(pool, card_id)
        .await
        .is_some_and(|e| e.is_ok())
    {
        return false;
    }
    let patch = serde_json::json!({ BASELINE_CARD_KEY: record.to_value() });
    match crate::cards::merge_card_metadata(pool, card_id, patch, false).await {
        Ok(Some(_)) => true,
        Ok(None) => false,
        Err(error) => {
            tracing::warn!(
                target: "permagentd::brain",
                goal_id = %card_id,
                "the baseline_tests record could not be written: {error}"
            );
            false
        }
    }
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
    let ecosystems = preferred_ecosystems(worktree, &[]);
    let deadline = Instant::now() + Duration::from_secs(grace_secs);
    loop {
        match worktree_env::environment_readiness(&run_id, Some(&ecosystems)) {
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

/// A dispatch whose baseline waits for the first verify.
struct Pending {
    pool: sqlx::Pool<sqlx::Sqlite>,
    card_id: String,
    baseline_commit: String,
    hint: Vec<String>,
    goal_text: String,
}

static PENDING: LazyLock<Mutex<HashMap<PathBuf, Pending>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Start `future` without waiting for it.
fn detach<F>(future: F) -> tokio::task::JoinHandle<()>
where
    F: Future<Output = ()> + Send + 'static,
{
    tokio::spawn(future)
}

/// X1a: at goal dispatch, record the baseline of the pre-fix tree in the
/// background. Returns at once; the run, its bootstrap wait and the card write
/// happen on the spawned task. No-op when the switch is off.
pub fn spawn_dispatch_baseline(
    pool: sqlx::Pool<sqlx::Sqlite>,
    card_id: String,
    worktree: PathBuf,
    baseline_commit: Option<String>,
    hint: Vec<String>,
) -> Option<tokio::task::JoinHandle<()>> {
    if !enabled() {
        return None;
    }
    Some(detach(async move {
        record_at_dispatch(pool, card_id, worktree, baseline_commit, hint).await;
    }))
}

/// Lane X1b (benchmark b12: 4 of 30 goals): the worker has started editing
/// by the time the dispatch baseline runs, so a run in its own tree came back
/// `tree_changed_during_run` and the `no_newly_failing_tests` filter was
/// unverified. Check the seed out detached beside the worker's worktree
/// (`<namespace>/.baseline-<run id>`, inside the goal-worktree namespace the
/// write jail already covers), run there with the worker tree's prepared
/// environment (`run_env` puts the detached tree first on `PYTHONPATH`, so
/// the pre-fix sources are imported even though an editable install points at
/// the worker's tree; H8: because of that, the bootstrap's git-ignored
/// generated files — a setuptools_scm `_version.py`, in-place compiled
/// extensions — are copied from the worker's tree first, see
/// [`mirror_generated`]), and remove the checkout again on every path. When
/// the checkout cannot be made the run falls back to the worker's tree (`tree: "worker"`) with the
/// old tree-hash sanity check.
async fn baseline_for_dispatch(
    worktree: &Path,
    baseline_commit: Option<&str>,
    hint: &[String],
    goal_text: &str,
    tree: &str,
    time_box_secs: u64,
) -> BaselineTests {
    if let Some(commit) = baseline_commit {
        if let Some(dest) = detached_dir_for(worktree) {
            if add_detached(worktree, &dest, commit).await.is_ok() {
                let record =
                    run_on_detached(worktree, &dest, hint, goal_text, tree, time_box_secs).await;
                remove_detached(worktree, &dest).await;
                return record;
            }
            // A failed add can leave a half-made directory behind.
            remove_detached(worktree, &dest).await;
        }
    }
    let mut record = compute_in(worktree, worktree, hint, goal_text, tree, time_box_secs).await;
    let after = hash_of(worktree).await;
    if after != tree {
        record = BaselineTests::unverified(format!(
            "{REASON_TREE_CHANGED}: the worker edited the tree before the baseline run finished"
        ));
        record.tree_hash = tree.to_string();
    }
    record.tree = TREE_WORKER.to_string();
    record
}

async fn run_on_detached(
    worktree: &Path,
    detached: &Path,
    hint: &[String],
    goal_text: &str,
    tree: &str,
    time_box_secs: u64,
) -> BaselineTests {
    let before = hash_of(detached).await;
    let mut record = compute_in(detached, worktree, hint, goal_text, tree, time_box_secs).await;
    // The seed checkout nobody edits should never change; if a test run
    // rewrote tracked files, the measurement is still suspect.
    if hash_of(detached).await != before {
        record = BaselineTests::unverified(format!(
            "{REASON_TREE_CHANGED}: the baseline run changed its own detached checkout"
        ));
        record.tree_hash = tree.to_string();
    }
    record.tree = TREE_DETACHED.to_string();
    record
}

async fn hash_of(dir: &Path) -> String {
    let dir = dir.to_path_buf();
    tokio::task::spawn_blocking(move || tree_hash(&dir))
        .await
        .unwrap_or_default()
}

/// `<worktree's parent>/.baseline-<worktree name>`.
fn detached_dir_for(worktree: &Path) -> Option<PathBuf> {
    let name = worktree.file_name()?.to_string_lossy().into_owned();
    Some(
        worktree
            .parent()?
            .join(format!("{BASELINE_DIR_PREFIX}{name}")),
    )
}

async fn git_in(worktree: &Path, args: &[&str], extra: Option<&Path>) -> Result<(), String> {
    let mut command = tokio::process::Command::new("git");
    command.arg("-C").arg(worktree).args(args);
    if let Some(extra) = extra {
        command.arg(extra);
    }
    let output = command
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .map_err(|e| e.to_string())?;
    if output.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_string())
    }
}

/// `git worktree add --detach <dest> <commit>`, clearing a stale `dest` first.
async fn add_detached(worktree: &Path, dest: &Path, commit: &str) -> Result<(), String> {
    if dest.exists() {
        remove_detached(worktree, dest).await;
    }
    let output = tokio::process::Command::new("git")
        .arg("-C")
        .arg(worktree)
        .args(NO_PROJECT_HOOKS)
        .args(["worktree", "add", "--detach"])
        .arg(dest)
        .arg(commit)
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_string());
    }
    mirror_generated(worktree, dest).await;
    Ok(())
}

/// H8: the worker's bootstrap-generated, git-ignored files (a setuptools_scm
/// `_version.py`, in-place compiled extensions) copied into the seed checkout
/// `dest`, so it imports like the worker's tree
/// ([`worktree_env::mirror_generated_files`]); and a view of each installed
/// `node_modules`, so a Node run there finds its packages
/// ([`worktree_env::link_dependency_dirs`]).
async fn mirror_generated(worktree: &Path, dest: &Path) {
    let (from, to) = (worktree.to_path_buf(), dest.to_path_buf());
    let (copied, views) = tokio::task::spawn_blocking(move || {
        (
            worktree_env::mirror_generated_files(&from, &to),
            worktree_env::link_dependency_dirs(&from, &to),
        )
    })
    .await
    .unwrap_or((0, 0));
    if copied > 0 || views > 0 {
        tracing::debug!(
            target: "permagentd::brain",
            dest = %dest.display(),
            "mirrored {copied} generated file(s) and {views} node_modules view(s) into the seed checkout"
        );
    }
}

/// Remove the detached checkout and its admin entry; never fails the caller.
async fn remove_detached(worktree: &Path, dest: &Path) {
    let _ = git_in(worktree, &["worktree", "remove", "--force"], Some(dest)).await;
    if dest.exists() {
        let _ = tokio::fs::remove_dir_all(dest).await;
    }
    let _ = git_in(worktree, &["worktree", "prune"], None).await;
}

async fn record_at_dispatch(
    pool: sqlx::Pool<sqlx::Sqlite>,
    card_id: String,
    worktree: PathBuf,
    baseline_commit: Option<String>,
    hint: Vec<String>,
) {
    let tree = {
        let dir = worktree.clone();
        tokio::task::spawn_blocking(move || tree_hash(&dir))
            .await
            .unwrap_or_default()
    };
    if existing_record(&pool, &card_id)
        .await
        .is_some_and(|existing| reusable(&existing, &tree))
    {
        return;
    }
    let goal_text = goal_text_of(&pool, &card_id).await;
    let record = match wait_for_bootstrap(&worktree, BASELINE_BOOTSTRAP_GRACE_SECS).await {
        BootstrapState::Failed(why) => {
            let mut record = BaselineTests::unverified(format!("bootstrap_failed: {why}"));
            record.tree_hash = tree;
            record
        }
        BootstrapState::Pending => {
            let mut record = BaselineTests::unverified(REASON_BOOTSTRAP_PENDING);
            record.tree_hash = tree;
            let Some(commit) = baseline_commit else {
                write_record(&pool, &card_id, &record).await;
                return;
            };
            if let Ok(mut pending) = PENDING.lock() {
                pending.insert(
                    worktree.clone(),
                    Pending {
                        pool: pool.clone(),
                        card_id: card_id.clone(),
                        baseline_commit: commit,
                        hint,
                        goal_text,
                    },
                );
            }
            write_record(&pool, &card_id, &record).await;
            finish_after_bootstrap(&worktree).await;
            return;
        }
        BootstrapState::Ready => {
            let record = baseline_for_dispatch(
                &worktree,
                baseline_commit.as_deref(),
                &hint,
                &goal_text,
                &tree,
                BASELINE_TIME_BOX_SECS,
            )
            .await;
            // Lane T2: the X1 record is written first (the first verify may
            // read it any moment); the touched files' whole-file run, which
            // has its own time box, joins it afterwards.
            write_record(&pool, &card_id, &record).await;
            if let Some(commit) = baseline_commit.as_deref() {
                record_touched_at_dispatch(&pool, &card_id, &worktree, commit, &hint).await;
            }
            return;
        }
    };
    write_record(&pool, &card_id, &record).await;
}

/// The goal's text for discovery (the issue text and the planner's
/// identifiers; never test expectations), empty when the card is unreadable.
async fn goal_text_of(pool: &sqlx::Pool<sqlx::Sqlite>, card_id: &str) -> String {
    match crate::cards::get_card(pool, card_id).await {
        Ok(Some(card)) => super::dispatch_brief::touched_goal_text(&card),
        _ => String::new(),
    }
}

/// H8 (benchmark r44, astropy-13453: the build outlasted the
/// [`BASELINE_BOOTSTRAP_GRACE_SECS`] grace and the worker never ran a verify,
/// so the record stayed `bootstrap_pending`): keep waiting for the bootstrap,
/// up to [`BASELINE_BOOTSTRAP_LATE_SECS`], and compute the baseline at the seed
/// as soon as it is ready — unless the first verify ([`on_check_ran`]) has
/// already taken the pending entry. Still pending at the cap: the entry is
/// left for the first verify.
async fn finish_after_bootstrap(worktree: &Path) {
    let state = wait_for_bootstrap(worktree, BASELINE_BOOTSTRAP_LATE_SECS).await;
    if matches!(state, BootstrapState::Pending) {
        return;
    }
    let taken = PENDING.lock().ok().and_then(|mut p| p.remove(worktree));
    let Some(pending) = taken else {
        return;
    };
    let record = match state {
        BootstrapState::Failed(why) => {
            BaselineTests::unverified(format!("bootstrap_failed: {why}"))
        }
        _ if !worktree.is_dir() => return,
        _ => {
            compute_baseline_at_commit_for_goal(
                worktree,
                &pending.baseline_commit,
                &pending.hint,
                &pending.goal_text,
            )
            .await
        }
    };
    write_record(&pending.pool, &pending.card_id, &record).await;
}

/// The second chance: called when the harness runs a check in `dir` (the
/// worker's first verify). When that worktree's baseline was left
/// `bootstrap_pending`, it is computed now at the baseline commit in a
/// detached worktree (the worker has edited by then) and filled in.
pub fn on_check_ran(dir: &Path) {
    let taken = match PENDING.lock() {
        Ok(mut pending) if !pending.is_empty() => {
            let key = pending.keys().find(|key| dir.starts_with(key)).cloned();
            key.and_then(|key| pending.remove(&key).map(|p| (key, p)))
        }
        _ => None,
    };
    let Some((worktree, pending)) = taken else {
        return;
    };
    if tokio::runtime::Handle::try_current().is_err() {
        return;
    }
    detach(async move {
        let record = compute_baseline_at_commit_for_goal(
            &worktree,
            &pending.baseline_commit,
            &pending.hint,
            &pending.goal_text,
        )
        .await;
        write_record(&pending.pool, &pending.card_id, &record).await;
    });
}

// --- Lane T2: the tests that exercise the touched symbols -----------------------

/// Whether the T2 additions are on (`PERMAGENT_TOUCHED_TESTS`, default on; they
/// also need [`enabled`]'s baseline for the dispatch half).
pub fn touched_enabled() -> bool {
    !matches!(
        std::env::var("PERMAGENT_TOUCHED_TESTS")
            .map(|v| v.trim().to_ascii_lowercase())
            .as_deref(),
        Ok("0") | Ok("off") | Ok("false") | Ok("no")
    )
}

/// Whether the worker's brief shows the touched tests up front
/// (`PERMAGENT_TOUCHED_TESTS_BRIEF`, default on; needs [`touched_enabled`]).
///
/// 2026-11-06: benchmark arms had set `PERMAGENT_TOUCHED_TESTS=0` because the
/// brief section ("Existing tests … keep that behaviour", ~1.5k tokens, often
/// irrelevant) pushed django-11815 off the right fix — which also switched off
/// the seed-vs-tip run of those tests at the filter. The failure analysis
/// then found three landed patches that broke existing tests (django-13297,
/// -11532, -16950). This switch lets a run keep the regression check and drop
/// only the brief text.
pub fn touched_brief_enabled() -> bool {
    touched_enabled()
        && !matches!(
            std::env::var("PERMAGENT_TOUCHED_TESTS_BRIEF")
                .map(|v| v.trim().to_ascii_lowercase())
                .as_deref(),
            Ok("0") | Ok("off") | Ok("false") | Ok("no")
        )
}

/// Seconds the whole-file run of the touched tests may take, at the seed and at
/// the tip, separate from the X1 box so a slow file cannot cost the baseline.
pub const TOUCHED_TIME_BOX_SECS: u64 = 240;
/// Most whole test files one touched-tests run names.
pub const TOUCHED_MAX_FILES: usize = 4;
/// Most symbols the discovery searches for.
pub const TOUCHED_MAX_SYMBOLS: usize = 200;
/// Shortest symbol name searched for; shorter names (`get`, `run`) match
/// everything and say nothing.
const TOUCHED_MIN_SYMBOL_LEN: usize = 4;
/// Most test files read as text while looking for a symbol.
const TOUCHED_MAX_SCANNED_FILES: usize = 4_000;
/// Most test files parsed with tree-sitter (the best candidates by name and
/// by how many touched symbols they mention).
const TOUCHED_MAX_PARSED_FILES: usize = 40;
/// Largest test file read, in bytes.
const TOUCHED_MAX_FILE_BYTES: u64 = 400_000;
/// Lines of test source the dispatch brief section may carry in all.
pub const TOUCHED_BRIEF_MAX_LINES: usize = 120;
/// Characters of the dispatch brief section (about 1,750 tokens).
pub const TOUCHED_BRIEF_MAX_CHARS: usize = 7_000;
/// Most test functions the dispatch brief section shows.
pub const TOUCHED_BRIEF_MAX_TESTS: usize = 5;
/// Most lines of one test function the brief shows.
pub const TOUCHED_TEST_MAX_LINES: usize = 30;
/// Most lines of a failing test's source the send-back carries.
pub const FAILURE_SOURCE_MAX_LINES: usize = 40;
/// Most lines of a failing test's output the send-back carries (the end of it,
/// where the assertion is).
pub const FAILURE_OUTPUT_MAX_LINES: usize = 25;
/// Most failing tests the send-back details.
pub const FAILURE_MAX_TESTS: usize = 3;
/// The sentence the send-back carries so the worker never goes looking.
pub const FAILURE_GIVEN_HERE: &str =
    "The failing test's name, source and output are given here; do not search the repository \
     for them.";

/// One test that fails with the change and passed at the seed, in the words
/// the send-back needs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailureContext {
    pub id: String,
    pub name: String,
    /// The test function's text (at most [`FAILURE_SOURCE_MAX_LINES`] lines).
    pub source: String,
    /// The end of the runner's report for it (at most
    /// [`FAILURE_OUTPUT_MAX_LINES`] lines).
    pub output: String,
}

/// The `touched_file_tests` fact: the whole test files that contain the
/// existing tests exercising the symbols the goal names, run at the seed and
/// at the tip. Same shape as the X1 record where it overlaps (`status`,
/// `reason`, `command`, `runner`, failing ids), so [`TouchedFileTests::as_baseline`]
/// feeds [`newly_failing`] and the eval replay's `newly_failing_tests` alike.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TouchedFileTests {
    pub files: Vec<String>,
    /// The symbols the tests were found by.
    #[serde(default)]
    pub symbols: Vec<String>,
    /// Failing at the seed (the baseline run of these files).
    pub failing_ids_before: Vec<String>,
    /// Failing at the tip; `None` until a candidate was run.
    #[serde(default)]
    pub failing_ids_after: Option<Vec<String>>,
    pub command: String,
    pub runner: String,
    /// Status of the seed run (`ok` or `unverified`).
    pub status: BaselineStatus,
    #[serde(default)]
    pub reason: String,
    /// Status of the tip run; `None` until a candidate was run.
    #[serde(default)]
    pub status_after: Option<BaselineStatus>,
    #[serde(default)]
    pub reason_after: String,
    #[serde(default)]
    pub duration_secs: u64,
    /// The newly failing tests at the tip, detailed for the send-back.
    #[serde(default)]
    pub failures: Vec<FailureContext>,
    /// H5: how the JS selection was made smaller than what matched (empty
    /// when nothing was cut).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub selection_note: String,
}

impl TouchedFileTests {
    pub fn unverified(files: Vec<String>, reason: impl Into<String>) -> Self {
        Self {
            files,
            symbols: Vec::new(),
            failing_ids_before: Vec::new(),
            failing_ids_after: None,
            command: String::new(),
            runner: String::new(),
            status: BaselineStatus::Unverified,
            reason: reason.into(),
            status_after: None,
            reason_after: String::new(),
            duration_secs: 0,
            failures: Vec::new(),
            selection_note: String::new(),
        }
    }

    /// True when the seed run reached the tests.
    pub fn is_ok(&self) -> bool {
        self.status == BaselineStatus::Verified
    }

    /// The seed run as an X1 record, for [`newly_failing`].
    pub fn as_baseline(&self) -> BaselineTests {
        let mut record = BaselineTests::unverified(self.reason.clone());
        record.command = self.command.clone();
        record.scope = BaselineScope::Related;
        record.runner = self.runner.clone();
        record.failing_ids = self.failing_ids_before.clone();
        record.status = self.status;
        record.duration_secs = self.duration_secs;
        record
    }

    /// Tests failing at the tip that did not fail at the seed. Not comparable
    /// (both lists empty) unless both runs reached the tests.
    pub fn newly_failing(&self) -> NewlyFailing {
        match (&self.failing_ids_after, self.status_after) {
            (Some(after), Some(BaselineStatus::Verified)) => {
                newly_failing(&self.as_baseline(), after)
            }
            _ => NewlyFailing::default(),
        }
    }
}

/// One existing test function that calls a touched symbol.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TouchedTest {
    /// Path relative to the checkout.
    pub file: String,
    pub name: String,
    /// 1-based line of the `def`.
    pub line: usize,
    /// The touched symbols this test calls (empty for a by-name fallback).
    pub calls: Vec<String>,
    /// The function text, decorators first, at most
    /// [`TOUCHED_TEST_MAX_LINES`] lines.
    pub text: String,
}

/// What [`discover_touched_tests`] found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TouchedDiscovery {
    /// The symbols searched for.
    pub symbols: Vec<String>,
    /// The closest tests, best first (at most [`TOUCHED_BRIEF_MAX_TESTS`],
    /// within [`TOUCHED_BRIEF_MAX_LINES`] lines in all).
    pub tests: Vec<TouchedTest>,
    /// The whole test files to run (at most [`TOUCHED_MAX_FILES`]).
    pub files: Vec<String>,
    /// No test calls the symbols; the files are the ones named like the module.
    pub by_name_only: bool,
}

/// `rel` inside `canon_root` as an existing regular file, resolved through
/// symlinks. `None` for an absolute path, a `..` segment, or anything that
/// leaves the checkout: nothing outside the checkout is ever read.
fn checkout_file(canon_root: &Path, rel: &str) -> Option<PathBuf> {
    if rel.is_empty()
        || rel.starts_with('/')
        || rel.contains('\0')
        || rel.split('/').any(|part| part == "..")
    {
        return None;
    }
    let canon = std::fs::canonicalize(canon_root.join(rel)).ok()?;
    (canon.starts_with(canon_root) && canon.is_file()).then_some(canon)
}

fn ext_of(path: &str) -> &str {
    path.rsplit('.').next().unwrap_or("")
}

fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Whether `text` mentions `word` as a whole identifier.
fn contains_word(text: &str, word: &str) -> bool {
    let mut from = 0;
    while let Some(found) = text.get(from..).and_then(|s| s.find(word)) {
        let start = from + found;
        let end = start + word.len();
        let before_ok = text
            .get(..start)
            .and_then(|s| s.chars().next_back())
            .is_none_or(|c| !is_ident_char(c));
        let after_ok = text
            .get(end..)
            .and_then(|s| s.chars().next())
            .is_none_or(|c| !is_ident_char(c));
        if before_ok && after_ok {
            return true;
        }
        from = end;
    }
    false
}

fn indent_of(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

/// The text of the definition starting at 1-based `start`: up to three
/// decorators above it (`@mock.patch`, `@pytest.mark.parametrize` are the
/// idiom), then the body by indentation (Python) or up to the next definition.
/// At most `max_lines`; a longer one is cut with a marker. Pure.
fn definition_text(
    lines: &[&str],
    start: usize,
    next_starts: &[usize],
    indent_based: bool,
    max_lines: usize,
) -> String {
    if start == 0 || start > lines.len() {
        return String::new();
    }
    let idx = start - 1;
    let mut first = idx;
    while first > 0 && idx - first < 3 && lines[first - 1].trim_start().starts_with('@') {
        first -= 1;
    }
    let mut end = idx + 1;
    if indent_based {
        let indent = indent_of(lines[idx]);
        while end < lines.len() {
            let line = lines[end];
            let trimmed = line.trim();
            // A multi-line signature's closing `)` sits at the `def`'s indent.
            if trimmed.is_empty() || trimmed.starts_with(')') || indent_of(line) > indent {
                end += 1;
                continue;
            }
            break;
        }
    } else {
        end = next_starts
            .iter()
            .copied()
            .filter(|n| *n > start)
            .min()
            .map_or(lines.len(), |n| n - 1)
            .max(idx + 1);
    }
    while end > idx + 1 && lines[end - 1].trim().is_empty() {
        end -= 1;
    }
    let body = &lines[first..end];
    if body.len() > max_lines {
        let mut out = body[..max_lines].join("\n");
        out.push_str(&format!(
            "\n    ... ({} more lines)",
            body.len() - max_lines
        ));
        out
    } else {
        body.join("\n")
    }
}

fn is_test_function_name(name: &str) -> bool {
    name.to_ascii_lowercase().starts_with("test")
}

/// The existing tests that exercise the symbols a goal names, and the whole
/// test files to run. Lane T2a, with no model in it.
///
/// Symbols: the functions and classes DEFINED in the named source files (parsed
/// with the analyzer's tree-sitter), narrowed to the ones the goal text names
/// when it names any. Tests: tracked test files that mention a symbol as a
/// whole word, parsed with the same analyzer; a test is a function whose name
/// starts with `test` and that CALLS a symbol (`FileAnalysis::calls`, the
/// reference data the code map is built from). Ranked by how many distinct
/// symbols a test calls, then by a file name that matches the module's. Falls
/// back to test files whose stem matches a named module (`by_name_only`).
/// Named test files are run whole too.
///
/// Reads only tracked files that resolve inside `root` ([`checkout_file`]);
/// blocking, so callers on the runtime use `spawn_blocking`.
pub fn discover_touched_tests(root: &Path, named: &[String], goal_text: &str) -> TouchedDiscovery {
    let empty = TouchedDiscovery::default();
    let Ok(canon_root) = std::fs::canonicalize(root) else {
        return empty;
    };
    let tracked: Vec<String> = git_output(root, &["ls-files"])
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect();
    if tracked.is_empty() {
        return empty;
    }
    let tracked_set: BTreeSet<&str> = tracked.iter().map(String::as_str).collect();
    let parser = Parser::new();
    let read = |rel: &str| -> Option<String> {
        let file = checkout_file(&canon_root, rel)?;
        if std::fs::metadata(&file).ok()?.len() > TOUCHED_MAX_FILE_BYTES {
            return None;
        }
        std::fs::read_to_string(file).ok()
    };

    let mut sources: Vec<String> = Vec::new();
    let mut named_tests: Vec<String> = Vec::new();
    for raw in named {
        let path = raw.trim().trim_start_matches("./").to_string();
        if path.is_empty()
            || lang_for_ext(ext_of(&path)).is_none()
            || !tracked_set.contains(path.as_str())
        {
            continue;
        }
        let list = if is_test_path(&path) {
            &mut named_tests
        } else {
            &mut sources
        };
        if !list.contains(&path) {
            list.push(path);
        }
    }

    // The symbols: what the named source files define.
    let terms: BTreeSet<&str> = goal_text
        .split(|c: char| !is_ident_char(c))
        .filter(|t| !t.is_empty())
        .collect();
    let mut named_symbols: BTreeSet<String> = BTreeSet::new();
    let mut other_symbols: BTreeSet<String> = BTreeSet::new();
    for source in &sources {
        let Some(text) = read(source) else { continue };
        let Some(analysis) = parser.analyze_file(Path::new(source), &text) else {
            continue;
        };
        for symbol in analysis.functions.iter().chain(analysis.classes.iter()) {
            let name = symbol.name.as_str();
            if name.len() < TOUCHED_MIN_SYMBOL_LEN
                || name.starts_with("__")
                || is_test_function_name(name)
            {
                continue;
            }
            if terms.contains(name) {
                named_symbols.insert(name.to_string());
            } else if !name.starts_with('_') {
                other_symbols.insert(name.to_string());
            }
        }
    }
    let symbols: Vec<String> = if named_symbols.is_empty() {
        other_symbols
    } else {
        named_symbols
    }
    .into_iter()
    .take(TOUCHED_MAX_SYMBOLS)
    .collect();
    let source_stems: Vec<String> = sources.iter().map(|s| core_stem(s)).collect();
    let stem_hit = |path: &str| -> bool {
        let stem = core_stem(path);
        source_stems
            .iter()
            .any(|s| !s.is_empty() && stem_matches(&stem, s))
    };

    // Candidate test files: tracked, test-shaped, mentioning a symbol.
    let mut scanned: Vec<(String, String, usize)> = Vec::new();
    if !symbols.is_empty() {
        for path in tracked
            .iter()
            .filter(|p| is_test_path(p) && lang_for_ext(ext_of(p)).is_some())
            .take(TOUCHED_MAX_SCANNED_FILES)
        {
            let Some(text) = read(path) else { continue };
            let distinct = symbols.iter().filter(|s| contains_word(&text, s)).count();
            if distinct > 0 {
                scanned.push((path.clone(), text, distinct));
            }
        }
    }
    scanned.sort_by(|a, b| {
        stem_hit(&b.0)
            .cmp(&stem_hit(&a.0))
            .then_with(|| b.2.cmp(&a.2))
            .then_with(|| a.0.cmp(&b.0))
    });
    scanned.truncate(TOUCHED_MAX_PARSED_FILES);

    let symbol_set: BTreeSet<&str> = symbols.iter().map(String::as_str).collect();
    let mut tests: Vec<(bool, TouchedTest)> = Vec::new();
    for (path, text, _) in &scanned {
        let Some(analysis) = parser.analyze_file(Path::new(path), text) else {
            continue;
        };
        let lines: Vec<&str> = text.lines().collect();
        let starts: Vec<usize> = analysis
            .functions
            .iter()
            .chain(analysis.classes.iter())
            .map(|s| s.line)
            .collect();
        let indent_based = ext_of(path) == "py";
        // def line -> (name, symbols it calls)
        let mut by_def: BTreeMap<usize, (String, BTreeSet<String>)> = BTreeMap::new();
        for call in &analysis.calls {
            if !symbol_set.contains(call.callee.as_str()) || !is_test_function_name(&call.caller) {
                continue;
            }
            let def = analysis
                .functions
                .iter()
                .filter(|f| f.name == call.caller && f.line <= call.line)
                .map(|f| f.line)
                .max();
            if let Some(line) = def {
                by_def
                    .entry(line)
                    .or_insert_with(|| (call.caller.clone(), BTreeSet::new()))
                    .1
                    .insert(call.callee.clone());
            }
        }
        for (line, (name, called)) in by_def {
            tests.push((
                stem_hit(path),
                TouchedTest {
                    file: path.clone(),
                    name,
                    line,
                    calls: called.into_iter().collect(),
                    text: definition_text(
                        &lines,
                        line,
                        &starts,
                        indent_based,
                        TOUCHED_TEST_MAX_LINES,
                    ),
                },
            ));
        }
    }
    tests.sort_by(|a, b| {
        b.1.calls
            .len()
            .cmp(&a.1.calls.len())
            .then_with(|| b.0.cmp(&a.0))
            .then_with(|| a.1.file.cmp(&b.1.file))
            .then_with(|| a.1.line.cmp(&b.1.line))
    });
    let mut chosen: Vec<TouchedTest> = Vec::new();
    let mut used_lines = 0usize;
    for (_, test) in tests {
        let lines = test.text.lines().count();
        if chosen.len() >= TOUCHED_BRIEF_MAX_TESTS
            || (!chosen.is_empty() && used_lines + lines > TOUCHED_BRIEF_MAX_LINES)
        {
            break;
        }
        used_lines += lines;
        chosen.push(test);
    }

    let mut files: Vec<String> = named_tests;
    for test in &chosen {
        if !files.contains(&test.file) {
            files.push(test.file.clone());
        }
    }
    let mut by_name_only = false;
    if chosen.is_empty() {
        // No test calls them: the test files named like the module, and their
        // first test functions as the idiom.
        let mut stemmed: Vec<&String> = tracked
            .iter()
            .filter(|p| is_test_path(p) && lang_for_ext(ext_of(p)).is_some() && stem_hit(p))
            .collect();
        stemmed.sort();
        for path in stemmed.into_iter().take(2) {
            by_name_only = true;
            if !files.contains(path) {
                files.push(path.clone());
            }
            let Some(text) = read(path) else { continue };
            let Some(analysis) = parser.analyze_file(Path::new(path), &text) else {
                continue;
            };
            let lines: Vec<&str> = text.lines().collect();
            let starts: Vec<usize> = analysis.functions.iter().map(|s| s.line).collect();
            for function in analysis
                .functions
                .iter()
                .filter(|f| is_test_function_name(&f.name))
                .take(2)
            {
                let body = definition_text(
                    &lines,
                    function.line,
                    &starts,
                    ext_of(path) == "py",
                    TOUCHED_TEST_MAX_LINES,
                );
                let n = body.lines().count();
                if used_lines + n > TOUCHED_BRIEF_MAX_LINES {
                    break;
                }
                used_lines += n;
                chosen.push(TouchedTest {
                    file: path.clone(),
                    name: function.name.clone(),
                    line: function.line,
                    calls: Vec::new(),
                    text: body,
                });
            }
        }
    }
    files.truncate(TOUCHED_MAX_FILES);
    TouchedDiscovery {
        symbols,
        tests: chosen,
        files,
        by_name_only,
    }
}

// --- the run ----------------------------------------------------------------------

/// The command that runs `files` whole, for the runner `kind`. `None` for a
/// runner this does not scope (cargo, go, node and unknown ones are left to the
/// X1 baseline).
fn touched_command(
    kind: RunnerKind,
    base: &str,
    files: &[String],
) -> Option<(String, &'static str)> {
    if files.is_empty() {
        return None;
    }
    match kind {
        RunnerKind::Pytest => {
            let quoted: Vec<String> = files.iter().map(|f| shell_quote(f)).collect();
            Some((
                format!("pytest -q -p no:cacheprovider {}", quoted.join(" ")),
                "pytest",
            ))
        }
        RunnerKind::Runtests => {
            let labels: Vec<String> = files
                .iter()
                .filter_map(|f| f.strip_prefix("tests/"))
                .map(|f| f.trim_end_matches(".py").replace('/', "."))
                .map(|l| shell_quote(&l))
                .collect();
            (!labels.is_empty()).then(|| (format!("{base} {}", labels.join(" ")), "runtests"))
        }
        _ => None,
    }
}

struct TouchedRun {
    status: BaselineStatus,
    reason: String,
    ids: Vec<String>,
    duration_secs: u64,
    output: String,
}

async fn run_touched_command(
    command: &str,
    program: &str,
    cwd: &Path,
    env: &[(String, String)],
    time_box_secs: u64,
) -> TouchedRun {
    let started = Instant::now();
    let (run, collection) = run_collected_command(command, cwd, env, time_box_secs).await;
    let (status, mut reason, ids, _) = classify(&run, program, cwd, time_box_secs);
    if let Some(failed) = collection.filter(|c| !c.ok) {
        reason = format!("environment: {}", failed.reason);
    }
    TouchedRun {
        status,
        reason,
        ids,
        duration_secs: started.elapsed().as_secs(),
        output: run.output,
    }
}

/// Discover the touched tests in the seed checkout `seed_dir` and run their
/// whole files there, with `env_source`'s prepared environment. `None` when the
/// switch is off or no test file was found (nothing to say).
async fn touched_at_seed(
    seed_dir: &Path,
    env_source: &Path,
    hint: &[String],
    goal_text: &str,
    time_box_secs: u64,
) -> Option<TouchedFileTests> {
    if !touched_enabled() {
        return None;
    }
    let discovery = {
        let (dir, hint, text) = (seed_dir.to_path_buf(), hint.to_vec(), goal_text.to_string());
        tokio::task::spawn_blocking(move || {
            // H8: a goal that names no file still names its symbols.
            let named = goal_named_files(&dir, &hint, &text);
            discover_touched_tests(&dir, &named, &text)
        })
        .await
        .ok()?
    };
    if discovery.files.is_empty() {
        return None;
    }
    let files = discovery.files.clone();
    let Some((kind, base)) = detect_runner(seed_dir, hint) else {
        return Some(TouchedFileTests::unverified(
            files,
            "no_runner: no test command could be detected",
        ));
    };
    let (command, runner) = touched_command(kind, &base, &files)?;
    let program = base.split_whitespace().next().unwrap_or("").to_string();
    let env = run_env(seed_dir, env_source, kind);
    let run = run_touched_command(&command, &program, seed_dir, &env, time_box_secs).await;
    Some(TouchedFileTests {
        files,
        symbols: discovery.symbols,
        failing_ids_before: run.ids,
        failing_ids_after: None,
        command,
        runner: runner.to_string(),
        status: run.status,
        reason: run.reason,
        status_after: None,
        reason_after: String::new(),
        duration_secs: run.duration_secs,
        failures: Vec::new(),
        selection_note: String::new(),
    })
}

/// Put a seed run of the touched files on an X1 record: its failing ids join
/// `failing_ids` (so every consumer compares against them), and the fact itself
/// is kept under `touched_file_tests`. A seed run that is `unverified`, or an
/// X1 record that is, joins nothing.
fn merge_touched_before(record: &mut BaselineTests, mut touched: TouchedFileTests) {
    if record.is_ok() && touched.is_ok() {
        let mut ids: BTreeSet<String> = record.failing_ids.iter().cloned().collect();
        ids.extend(touched.failing_ids_before.iter().cloned());
        if ids.len() > BASELINE_MAX_IDS {
            touched.status = BaselineStatus::Unverified;
            touched.reason = format!(
                "too_many_failures: {} failing ids with the touched files points at the \
                 environment, not at the code",
                ids.len()
            );
            touched.failing_ids_before.clear();
        } else {
            record.failing_ids = ids.into_iter().collect();
        }
    }
    if !touched.is_ok() && touched.reason.contains("collection_") {
        record.status = BaselineStatus::Unverified;
        record.reason = touched.reason.clone();
        record.failing_ids.clear();
        record.passing_count = None;
    }
    record.touched_file_tests = Some(touched);
}

/// Run the touched files recorded at the seed on a candidate's tree (the same
/// command), and say which of their tests newly fail, with the text the
/// send-back needs.
async fn run_touched_after(
    cwd: &Path,
    kind: RunnerKind,
    program: &str,
    before: &TouchedFileTests,
    time_box_secs: u64,
) -> TouchedFileTests {
    let env = run_env(cwd, cwd, kind);
    let run = run_touched_command(&before.command, program, cwd, &env, time_box_secs).await;
    let mut out = before.clone();
    out.status_after = Some(run.status);
    out.reason_after = run.reason.clone();
    out.failures = Vec::new();
    if run.status == BaselineStatus::Verified {
        out.failing_ids_after = Some(run.ids.clone());
        let newly = newly_failing(&before.as_baseline(), &run.ids);
        out.failures = newly
            .new
            .iter()
            .take(FAILURE_MAX_TESTS)
            .map(|id| failure_context(cwd, id, &run.output))
            .collect();
    } else {
        out.failing_ids_after = None;
    }
    out
}

/// The seed run of the touched files for the goal at dispatch, merged onto the
/// card's baseline record (written first by the caller).
async fn record_touched_at_dispatch(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card_id: &str,
    worktree: &Path,
    commit: &str,
    hint: &[String],
) {
    if !touched_enabled() {
        return;
    }
    if existing_record(pool, card_id)
        .await
        .is_none_or(|e| e.touched_file_tests.is_some())
    {
        return;
    }
    let goal_text = goal_text_of(pool, card_id).await;
    let Some(dest) = detached_dir_for(worktree) else {
        return;
    };
    if add_detached(worktree, &dest, commit).await.is_err() {
        remove_detached(worktree, &dest).await;
        return;
    }
    let touched = touched_at_seed(&dest, worktree, hint, &goal_text, TOUCHED_TIME_BOX_SECS).await;
    remove_detached(worktree, &dest).await;
    let Some(touched) = touched else { return };
    let Some(mut record) = existing_record(pool, card_id).await else {
        return;
    };
    if record.touched_file_tests.is_some() {
        return;
    }
    merge_touched_before(&mut record, touched);
    let patch = serde_json::json!({ BASELINE_CARD_KEY: record.to_value() });
    if let Err(error) = crate::cards::merge_card_metadata(pool, card_id, patch, false).await {
        tracing::warn!(
            target: "permagentd::brain",
            goal_id = %card_id,
            "the touched_file_tests fact could not be written: {error}"
        );
    }
}

/// Lane T2c: keep the candidate's touched-file run (with the newly failing
/// tests' names, sources and outputs) on the card's baseline record, so a
/// later brief (the escalated attempt's preamble) can carry it. The seed's
/// fields and `failing_ids` are untouched. No-op without a touched run on
/// `after`, and, unless that run is an H5 JS one, without a measured record.
pub async fn store_candidate_touched(
    pool: &sqlx::Pool<sqlx::Sqlite>,
    card_id: &str,
    after: &BaselineTests,
) -> bool {
    let Some(touched) = after.touched_file_tests.clone() else {
        return false;
    };
    // H5: a JS record may be the only measurement the goal has, so it is kept
    // on an unmeasured X1 record too, or on a new one.
    let js = is_js_touched(&touched);
    let mut record = match existing_record(pool, card_id).await {
        Some(record) => record,
        None if js => BaselineTests::unverified("no_baseline: only the JS touched-tests check ran"),
        None => return false,
    };
    if !record.is_ok() && !js {
        return false;
    }
    record.touched_file_tests = Some(touched);
    let patch = serde_json::json!({ BASELINE_CARD_KEY: record.to_value() });
    matches!(
        crate::cards::merge_card_metadata(pool, card_id, patch, false).await,
        Ok(Some(_))
    )
}

// --- the failing test's own words (T2c) -------------------------------------------

static PYTEST_HEADER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^_{2,}\s+(.+?)\s+_{2,}\s*$").expect("static regex"));
static UNITTEST_HEADER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:FAIL|ERROR):\s+(\w+)\s+\(").expect("static regex"));

/// The bare test name of a failing id: `a/t.py::Cls::test_x[p]` and
/// `test_x (mod.Cls.test_x)`-style dotted ids both give `test_x`.
fn test_name_of(id: &str) -> String {
    let last = id.rsplit("::").next().unwrap_or(id);
    let last = last.split('[').next().unwrap_or(last);
    let last = last.split_whitespace().next().unwrap_or(last);
    last.rsplit('.').next().unwrap_or(last).trim().to_string()
}

/// The class a pytest id names, when it has one (`file::Cls::name`).
fn test_class_of(id: &str) -> Option<String> {
    let parts: Vec<&str> = id.split("::").collect();
    (parts.len() >= 3).then(|| parts[parts.len() - 2].to_string())
}

/// The end of the runner's report for the test `id` out of the whole `output`:
/// the section a pytest `____ name ____` header or a unittest `FAIL: name (`
/// header opens, its last [`FAILURE_OUTPUT_MAX_LINES`] lines; else the `FAILED`
/// summary line. Pure.
pub fn failure_output_for(output: &str, id: &str) -> String {
    let plain = ANSI_RE.replace_all(output, "");
    let lines: Vec<&str> = plain.lines().collect();
    let name = test_name_of(id);
    let last_part = id.rsplit("::").next().unwrap_or(id).trim();
    let header_name = |line: &str| -> Option<String> {
        if let Some(caps) = PYTEST_HEADER_RE.captures(line) {
            return Some(caps[1].to_string());
        }
        UNITTEST_HEADER_RE.captures(line).map(|c| c[1].to_string())
    };
    let matches_name = |header: &str| -> bool {
        let bare = header.split('[').next().unwrap_or(header);
        let bare = bare.rsplit('.').next().unwrap_or(bare);
        bare == name
    };
    let mut starts: Vec<usize> = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if header_name(line).is_some_and(|h| matches_name(&h)) {
            starts.push(i);
        }
    }
    // A parametrized id prefers the header that carries its parameters.
    let start = starts
        .iter()
        .copied()
        .find(|i| lines[*i].contains(last_part))
        .or_else(|| starts.first().copied());
    if let Some(start) = start {
        let mut end = start + 1;
        while end < lines.len()
            && header_name(lines[end]).is_none()
            && !lines[end].starts_with("=====")
            && !lines[end].starts_with("Ran ")
        {
            end += 1;
        }
        let body: Vec<&str> = lines[start + 1..end]
            .iter()
            .copied()
            .skip_while(|l| l.trim().is_empty() || l.trim_start().starts_with("-----"))
            .collect();
        let skip = body.len().saturating_sub(FAILURE_OUTPUT_MAX_LINES);
        let mut text = body[skip..].join("\n").trim_end().to_string();
        if text.chars().count() > 3_000 {
            let cut: String = text
                .chars()
                .rev()
                .take(3_000)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            text = format!("...{cut}");
        }
        return text;
    }
    lines
        .iter()
        .find(|l| l.contains("FAILED") && l.contains(last_part))
        .map(|l| l.trim().to_string())
        .unwrap_or_default()
}

/// The source of the failing test `id` in the checkout `cwd`: the `def` named
/// like the id (inside the class the id names, when it names one), at most
/// [`FAILURE_SOURCE_MAX_LINES`] lines. Reads only a file that resolves inside
/// `cwd`. `None` when it cannot be found.
pub fn failure_source(cwd: &Path, id: &str) -> Option<String> {
    let file = id.split("::").next()?.trim();
    lang_for_ext(ext_of(file))?;
    let canon_root = std::fs::canonicalize(cwd).ok()?;
    let path = checkout_file(&canon_root, file)?;
    let text = std::fs::read_to_string(path).ok()?;
    let lines: Vec<&str> = text.lines().collect();
    let name = test_name_of(id);
    let from = test_class_of(id)
        .and_then(|class| {
            lines.iter().position(|l| {
                let t = l.trim_start();
                t.strip_prefix("class ")
                    .is_some_and(|rest| rest.trim_start().starts_with(class.as_str()))
            })
        })
        .unwrap_or(0);
    let needle_a = format!("def {name}(");
    let at = lines.iter().enumerate().skip(from).find_map(|(i, l)| {
        let t = l.trim_start();
        let t = t.strip_prefix("async ").unwrap_or(t);
        t.starts_with(&needle_a).then_some(i + 1)
    })?;
    let text = definition_text(
        &lines,
        at,
        &[],
        ext_of(file) == "py",
        FAILURE_SOURCE_MAX_LINES,
    );
    (!text.is_empty()).then_some(text)
}

fn failure_context(cwd: &Path, id: &str, output: &str) -> FailureContext {
    FailureContext {
        id: id.to_string(),
        name: test_name_of(id),
        source: failure_source(cwd, id).unwrap_or_default(),
        output: failure_output_for(output, id),
    }
}

fn fence_of(content: &str) -> String {
    let mut longest = 0usize;
    let mut run = 0usize;
    for c in content.chars() {
        if c == '`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    "`".repeat(longest.max(2) + 1)
}

/// Lane T2c: the text a send-back carries for the tests a candidate newly
/// broke: each test's id and name, its source and the assertion output, and the
/// sentence that all of it is given here. `None` when the candidate's record
/// names no newly failing test of the touched files. Pure.
pub fn newly_failing_send_back(after: &BaselineTests) -> Option<String> {
    let touched = after.touched_file_tests.as_ref()?;
    if touched.failures.is_empty() {
        return None;
    }
    let js = is_js_touched(touched);
    let mut out = String::from(if js {
        "These tests fail on your final tree and did not fail on the base (the test files you \
         touched, and the tests beside the source files you touched, were re-run):"
    } else {
        "These existing tests pass on the unmodified code and fail with your change (the whole \
         test files that exercise the code you touched were re-run):"
    });
    for failure in &touched.failures {
        out.push_str(&format!("\n\n- `{}` (test `{}`)", failure.id, failure.name));
        if !failure.source.is_empty() {
            let fence = fence_of(&failure.source);
            out.push_str(&format!(
                "\n  its source:\n{fence}\n{}\n{fence}",
                failure.source
            ));
        }
        if !failure.output.is_empty() {
            let fence = fence_of(&failure.output);
            out.push_str(&format!(
                "\n  the assertion output:\n{fence}\n{}\n{fence}",
                failure.output
            ));
        }
    }
    if js {
        out.push_str(&format!(
            "\n\n{FAILURE_GIVEN_HERE} Rerun them on your final tree and make them pass: a test \
             file you added or edited must agree with the code you are landing."
        ));
    } else {
        out.push_str(&format!(
            "\n\n{FAILURE_GIVEN_HERE} What these tests assert is the behaviour the repository \
             already promises: change your fix so they pass again, and do not edit them."
        ));
    }
    Some(out)
}

// --- H5: the JS/TS tests the candidate touched ------------------------------------
//
// The T2 run above only drives Python runners. On a vitest/jest repository the
// candidate check had nothing: a worker could edit a test file, never rerun
// it, and land a tree where it fails. Here the selection is made on the
// candidate's FINAL tree (the test files it touched, and the tests beside the
// source files it touched), run there with a JSON reporter, and, only when
// something fails, run again on the goal's base commit. A test failing on both
// is not a regression; a test file that is new on the candidate has no base,
// so its failures are. No package manager is ever run (network fence): the
// repository's own `node_modules/.bin/<runner>` or nothing.

/// Most test files one JS touched-tests run names.
pub const JS_TOUCHED_MAX_FILES: usize = 12;
/// Reason prefix of a JS repository this check cannot drive (no vitest or
/// jest, or the runner is not installed). Such a record leaves the other
/// evidence as it is; it is never a pass.
pub const REASON_NO_JS_RUNNER: &str = "no_js_runner";
/// The id suffix of a test file that failed before any test in it ran.
const JS_SUITE_FAILED: &str = "(the test file failed to run)";
const JS_EXTS: &[&str] = &["js", "jsx", "ts", "tsx", "mjs", "cjs", "mts", "cts"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JsRunner {
    Vitest,
    Jest,
}

impl JsRunner {
    fn name(self) -> &'static str {
        match self {
            JsRunner::Vitest => "vitest",
            JsRunner::Jest => "jest",
        }
    }
}

fn is_js_path(path: &str) -> bool {
    JS_EXTS.contains(&ext_of(path)) && !path.split('/').any(|p| p == "node_modules")
}

/// `*.test.*`, `*.spec.*`, or any JS file under a `__tests__` directory.
fn is_js_test_file(path: &str) -> bool {
    if !is_js_path(path) {
        return false;
    }
    let name = path.rsplit('/').next().unwrap_or(path);
    name.contains(".test.")
        || name.contains(".spec.")
        || path.split('/').rev().skip(1).any(|p| p == "__tests__")
}

/// The runner `package.json` names: vitest (a dependency, or the `test`
/// script runs it), else jest the same way, else none. Pure.
fn js_runner_of_package(text: &str) -> Option<JsRunner> {
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    let has_dep = |name: &str| {
        [
            "dependencies",
            "devDependencies",
            "optionalDependencies",
            "peerDependencies",
        ]
        .iter()
        .any(|key| value.get(key).and_then(|deps| deps.get(name)).is_some())
    };
    let script = value
        .pointer("/scripts/test")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if has_dep("vitest") || script.contains("vitest") {
        Some(JsRunner::Vitest)
    } else if has_dep("jest") || script.contains("jest") {
        Some(JsRunner::Jest)
    } else {
        None
    }
}

/// The runner and its local binary in `dir`. `None` when `dir` has no root
/// `package.json` (not a JS repository: nothing to say); `Some(Err(reason))`
/// when it has one this check cannot drive.
fn detect_js_runner(dir: &Path) -> Option<Result<(JsRunner, PathBuf), String>> {
    let text = std::fs::read_to_string(dir.join("package.json")).ok()?;
    let Some(runner) = js_runner_of_package(&text) else {
        return Some(Err(format!(
            "{REASON_NO_JS_RUNNER}: package.json names neither vitest nor jest (no supported JS \
             runner)"
        )));
    };
    let bin = dir.join("node_modules/.bin").join(runner.name());
    if !bin.is_file() {
        return Some(Err(format!(
            "{REASON_NO_JS_RUNNER}: {name} is declared but node_modules/.bin/{name} is not \
             installed (nothing is installed here)",
            name = runner.name()
        )));
    }
    Some(Ok((runner, bin)))
}

fn split_dir(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}

/// The tests beside a touched source file `foo.jsx`: `foo*.test.*` and
/// `foo*.spec.*` in its directory, `foo*` in an adjacent `__tests__` directory,
/// and mirrored `test/` / `tests/` / `src/__tests__/` layouts (e.g.
/// `packages/core/src/orders.ts` → `packages/core/test/orders.test.ts` and
/// `src/lib/care.ts` → `src/__tests__/lib/care.test.ts`). Pure; sorted.
fn js_sibling_tests(source: &str, tree_files: &[String]) -> Vec<String> {
    let (dir, name) = split_dir(source);
    let stem = name.split('.').next().unwrap_or(name);
    if stem.is_empty() {
        return Vec::new();
    }
    let mut candidate_dirs: BTreeSet<String> = BTreeSet::new();
    candidate_dirs.insert(dir.to_string());
    if dir.is_empty() {
        candidate_dirs.insert("__tests__".to_string());
    } else {
        candidate_dirs.insert(format!("{dir}/__tests__"));
    }
    if dir == "src" {
        candidate_dirs.insert("test".to_string());
        candidate_dirs.insert("tests".to_string());
        candidate_dirs.insert("src/__tests__".to_string());
    } else if let Some(rest) = dir.strip_prefix("src/") {
        candidate_dirs.insert(format!("test/{rest}"));
        candidate_dirs.insert(format!("tests/{rest}"));
        candidate_dirs.insert("test".to_string());
        candidate_dirs.insert("tests".to_string());
        candidate_dirs.insert(format!("src/__tests__/{rest}"));
    } else if let Some(prefix) = dir.strip_suffix("/src") {
        candidate_dirs.insert(format!("{prefix}/test"));
        candidate_dirs.insert(format!("{prefix}/tests"));
        candidate_dirs.insert(format!("{prefix}/src/__tests__"));
    } else if let Some((prefix, rest)) = dir.split_once("/src/") {
        candidate_dirs.insert(format!("{prefix}/test/{rest}"));
        candidate_dirs.insert(format!("{prefix}/tests/{rest}"));
        candidate_dirs.insert(format!("{prefix}/test"));
        candidate_dirs.insert(format!("{prefix}/tests"));
        candidate_dirs.insert(format!("{prefix}/src/__tests__/{rest}"));
    }
    let mut out: Vec<String> = tree_files
        .iter()
        .filter(|f| is_js_test_file(f))
        .filter(|f| {
            let (fdir, fname) = split_dir(f);
            candidate_dirs.contains(fdir) && fname != name && fname.starts_with(stem)
        })
        .cloned()
        .collect();
    out.sort();
    out
}

/// The test files to run for a candidate that changed `changed`, on its tree
/// `tree_files`: the touched test files that still exist, then the siblings of
/// the touched source files. Pure. Returns the capped selection and how many
/// matched before the cap.
fn js_selection(changed: &[String], tree_files: &[String]) -> (Vec<String>, usize) {
    let on_tree: BTreeSet<&str> = tree_files.iter().map(String::as_str).collect();
    let mut out: Vec<String> = Vec::new();
    let add = |path: String, out: &mut Vec<String>| {
        if !out.contains(&path) {
            out.push(path);
        }
    };
    let cleaned: Vec<String> = changed
        .iter()
        .map(|p| p.trim().trim_start_matches("./").to_string())
        .collect();
    for path in &cleaned {
        if is_js_test_file(path) && on_tree.contains(path.as_str()) {
            add(path.clone(), &mut out);
        }
    }
    for path in &cleaned {
        if is_js_path(path) && !is_js_test_file(path) {
            for sibling in js_sibling_tests(path, tree_files) {
                add(sibling, &mut out);
            }
        }
    }
    let total = out.len();
    out.truncate(JS_TOUCHED_MAX_FILES);
    (out, total)
}

/// The command that runs `files` with `runner`'s JSON reporter into `report`.
fn js_command(runner: JsRunner, bin: &Path, report: &Path, files: &[String]) -> String {
    let bin = shell_quote(&bin.display().to_string());
    let report = shell_quote(&report.display().to_string());
    let quoted: Vec<String> = files.iter().map(|f| shell_quote(f)).collect();
    match runner {
        JsRunner::Vitest => format!(
            "{bin} run --reporter=json --outputFile={report} {}",
            quoted.join(" ")
        ),
        JsRunner::Jest => format!(
            "{bin} --ci --watchAll=false --json --outputFile={report} --runTestsByPath {}",
            quoted.join(" ")
        ),
    }
}

/// What a vitest or jest JSON report says.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct JsReport {
    /// `file > describe > test`, sorted and de-duplicated.
    failing: Vec<String>,
    /// Tests the report counted (any status).
    total: u64,
    /// The failure messages per failing id.
    outputs: BTreeMap<String, String>,
}

/// `path` relative to the first of `roots` it sits under, else as given.
fn relative_to(path: &str, roots: &[String]) -> String {
    for root in roots {
        let root = root.trim_end_matches('/');
        if let Some(rest) = path.strip_prefix(root).and_then(|r| r.strip_prefix('/')) {
            return rest.to_string();
        }
    }
    path.trim_start_matches("./").to_string()
}

/// Parse the jest-shaped JSON both vitest (`--reporter=json`) and jest
/// (`--json`) write. Pure: `roots` are the run's directory spellings, used to
/// make the report's absolute file names relative.
fn parse_js_report(text: &str, roots: &[String]) -> Result<JsReport, String> {
    let value: serde_json::Value =
        serde_json::from_str(text).map_err(|e| format!("the JSON report did not parse: {e}"))?;
    let files = value
        .get("testResults")
        .and_then(|v| v.as_array())
        .ok_or("the JSON report has no testResults")?;
    let mut report = JsReport::default();
    let mut failing: BTreeSet<String> = BTreeSet::new();
    let text_of = |v: Option<&serde_json::Value>| -> String {
        match v {
            Some(serde_json::Value::String(s)) => s.clone(),
            Some(serde_json::Value::Array(items)) => items
                .iter()
                .filter_map(|i| i.as_str())
                .collect::<Vec<_>>()
                .join("\n"),
            _ => String::new(),
        }
    };
    for file in files {
        let name = file.get("name").and_then(|v| v.as_str()).unwrap_or("");
        let rel = relative_to(name, roots);
        let tests = file
            .get("assertionResults")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let mut any_failed = false;
        for test in &tests {
            report.total += 1;
            if test.get("status").and_then(|v| v.as_str()) != Some("failed") {
                continue;
            }
            any_failed = true;
            let mut titles: Vec<String> = test
                .get("ancestorTitles")
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|t| t.as_str())
                        .filter(|t| !t.is_empty())
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            match test.get("title").and_then(|v| v.as_str()) {
                Some(title) => titles.push(title.to_string()),
                None => titles.push(text_of(test.get("fullName"))),
            }
            let id = format!("{rel} > {}", titles.join(" > "));
            report
                .outputs
                .insert(id.clone(), text_of(test.get("failureMessages")));
            failing.insert(id);
        }
        // A file that failed to load (syntax error, failed import) has no
        // failed test of its own; it still fails.
        if !any_failed && file.get("status").and_then(|v| v.as_str()) == Some("failed") {
            let id = format!("{rel} > {JS_SUITE_FAILED}");
            report
                .outputs
                .insert(id.clone(), text_of(file.get("message")));
            failing.insert(id);
        }
    }
    report.failing = failing.into_iter().collect();
    Ok(report)
}

/// The file part of a JS failing id.
fn js_file_of(id: &str) -> &str {
    id.split(" > ").next().unwrap_or(id)
}

/// The text of the test titled `title` in a JS test file: from the line that
/// calls `it`/`test` with that title to where its brackets close, at most
/// `max_lines`. Pure; `None` when no such call is found.
fn js_test_source(text: &str, title: &str, max_lines: usize) -> Option<String> {
    if title.is_empty() {
        return None;
    }
    let lines: Vec<&str> = text.lines().collect();
    let quoted = [
        format!("'{title}'"),
        format!("\"{title}\""),
        format!("`{title}`"),
    ];
    let start = lines.iter().position(|line| {
        let t = line.trim_start();
        (t.starts_with("it") || t.starts_with("test")) && quoted.iter().any(|q| t.contains(q))
    })?;
    let mut depth: i64 = 0;
    let mut end = start;
    for (i, line) in lines.iter().enumerate().skip(start) {
        for c in line.chars() {
            match c {
                '(' | '{' | '[' => depth += 1,
                ')' | '}' | ']' => depth -= 1,
                _ => {}
            }
        }
        end = i;
        if depth <= 0 {
            break;
        }
    }
    let body = &lines[start..=end];
    if body.len() > max_lines {
        let mut out = body[..max_lines].join("\n");
        out.push_str(&format!("\n  ... ({} more lines)", body.len() - max_lines));
        Some(out)
    } else {
        Some(body.join("\n"))
    }
}

fn js_failure_context(cwd: &Path, id: &str, outputs: &BTreeMap<String, String>) -> FailureContext {
    let name = id.rsplit(" > ").next().unwrap_or(id).to_string();
    let source = std::fs::canonicalize(cwd)
        .ok()
        .and_then(|root| checkout_file(&root, js_file_of(id)))
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|text| js_test_source(&text, &name, FAILURE_SOURCE_MAX_LINES))
        .unwrap_or_default();
    let plain = ANSI_RE.replace_all(outputs.get(id).map_or("", String::as_str), "");
    let lines: Vec<&str> = plain.lines().collect();
    let skip = lines.len().saturating_sub(FAILURE_OUTPUT_MAX_LINES);
    FailureContext {
        id: id.to_string(),
        name,
        source,
        output: lines[skip..].join("\n").trim_end().to_string(),
    }
}

/// One JS run's outcome.
struct JsRun {
    command: String,
    status: BaselineStatus,
    reason: String,
    ids: Vec<String>,
    outputs: BTreeMap<String, String>,
}

/// Turn a finished JS run and its report into an outcome. A timeout, a
/// runner that did not start, or a run without a readable report is
/// `unverified` (an environment outcome), never a pass or a failure. Pure.
fn classify_js(
    runner: JsRunner,
    run: &RunResult,
    report: Option<&str>,
    roots: &[String],
    secs: u64,
) -> (BaselineStatus, String, JsReport) {
    let unverified = |reason: String| (BaselineStatus::Unverified, reason, JsReport::default());
    let name = runner.name();
    match &run.end {
        RunEnd::TimedOut => {
            return unverified(format!("timeout: the {name} run did not finish in {secs}s"))
        }
        RunEnd::SpawnError(error) => {
            return unverified(format!("runner_unavailable: {name} did not start: {error}"))
        }
        RunEnd::Exited => {}
    }
    let tail: String = {
        let chars: Vec<char> = run.output.chars().collect();
        chars[chars.len().saturating_sub(2000)..].iter().collect()
    };
    let exit = run.exit.map_or("signal".to_string(), |c| c.to_string());
    let parsed = match report.map(|text| parse_js_report(text, roots)) {
        Some(Ok(parsed)) => parsed,
        Some(Err(why)) => return unverified(format!("runner_failed: {why} (exit {exit}): {tail}")),
        None => {
            return unverified(format!(
                "runner_failed: {name} wrote no JSON report (exit {exit}): {tail}"
            ))
        }
    };
    if parsed.failing.is_empty() && parsed.total == 0 {
        return unverified(format!(
            "runner_failed: no tests were collected (exit {exit})"
        ));
    }
    if parsed.failing.is_empty() && run.exit != Some(0) {
        return unverified(format!(
            "runner_failed: {name} exited {exit} but its report names no failing test: {tail}"
        ));
    }
    if parsed.failing.len() > BASELINE_MAX_IDS {
        return unverified(format!(
            "too_many_failures: {} failing ids (more than {BASELINE_MAX_IDS}) points at the \
             environment, not at the code",
            parsed.failing.len()
        ));
    }
    (BaselineStatus::Verified, String::new(), parsed)
}

/// Run `files` with `runner` in `cwd`, with `env_source`'s environment.
#[allow(clippy::too_many_arguments)]
async fn run_js(
    runner: JsRunner,
    bin: &Path,
    cwd: &Path,
    env_source: &Path,
    files: &[String],
    scratch: &Path,
    label: &str,
    secs: u64,
) -> JsRun {
    let report = scratch.join(format!("{label}-report.json"));
    let _ = std::fs::remove_file(&report);
    let command = js_command(runner, bin, &report, files);
    let mut env = run_env(cwd, env_source, RunnerKind::Node);
    env.push(("CI".to_string(), "1".to_string()));
    let run = run_command(&command, cwd, &env, secs).await;
    let text = std::fs::read_to_string(&report).ok();
    let mut roots = vec![cwd.display().to_string()];
    if let Ok(canon) = std::fs::canonicalize(cwd) {
        roots.push(canon.display().to_string());
    }
    let (status, reason, parsed) = classify_js(runner, &run, text.as_deref(), &roots, secs);
    JsRun {
        command,
        status,
        reason,
        ids: parsed.failing,
        outputs: parsed.outputs,
    }
}

/// Which of `files` exist at `commit` in `worktree`'s repository.
async fn files_at_commit(worktree: &Path, commit: &str, files: &[String]) -> Vec<String> {
    if files.is_empty() {
        return Vec::new();
    }
    let output = tokio::process::Command::new("git")
        .arg("-C")
        .arg(worktree)
        .args(["ls-tree", "-r", "--name-only", commit, "--"])
        .args(files)
        .stdin(std::process::Stdio::null())
        .output()
        .await;
    let listed: BTreeSet<String> = match output {
        Ok(out) if out.status.success() => String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(str::to_string)
            .collect(),
        _ => return Vec::new(),
    };
    files
        .iter()
        .filter(|f| listed.contains(*f))
        .cloned()
        .collect()
}

/// H5: the JS/TS touched-tests check of a candidate in `worktree` (its final
/// tree), against `base_commit`. `None` when there is nothing to say: the
/// switch is off, the repository has no root `package.json`, or no test file
/// is selected. Bounded runs share the candidate-check wall.
pub async fn js_touched_on_candidate(
    worktree: &Path,
    base_commit: &str,
    changed: &[String],
) -> Option<TouchedFileTests> {
    let deadline = candidate_check_wall(
        super::goal_engine::remaining_run_wall(),
        super::goal_engine::run_wall_reserve(),
    )
    .map(|available| Instant::now() + available);
    js_touched_with_deadline(
        worktree,
        base_commit,
        changed,
        TOUCHED_TIME_BOX_SECS,
        deadline,
    )
    .await
}

async fn js_touched_with_deadline(
    worktree: &Path,
    base_commit: &str,
    changed: &[String],
    time_box_secs: u64,
    deadline: Option<Instant>,
) -> Option<TouchedFileTests> {
    if !touched_enabled() {
        return None;
    }
    let detected = detect_js_runner(worktree)?;
    let tree_files: Vec<String> = {
        let dir = worktree.to_path_buf();
        tokio::task::spawn_blocking(move || {
            git_output(
                &dir,
                &["ls-files", "--cached", "--others", "--exclude-standard"],
            )
        })
        .await
        .ok()
        .flatten()
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
    };
    let (files, total) = js_selection(changed, &tree_files);
    if files.is_empty() {
        return None;
    }
    let note = if total > files.len() {
        format!(
            "selection capped: {} of {total} matching test files were run",
            files.len()
        )
    } else {
        String::new()
    };
    let unverified = |files: Vec<String>, reason: String, runner: &str| {
        let mut out = TouchedFileTests::unverified(files, reason);
        out.runner = runner.to_string();
        out.selection_note = note.clone();
        out
    };
    let (runner, bin) = match detected {
        Ok(found) => found,
        Err(reason) => return Some(unverified(files, reason, "")),
    };
    let secs_left = || deadline.map_or(time_box_secs, |d| timeout_secs_left(d, time_box_secs));
    let started = Instant::now();
    let scratch = match tempfile::Builder::new()
        .prefix("permagent-js-touched-")
        .tempdir()
    {
        Ok(scratch) => scratch,
        Err(error) => {
            return Some(unverified(
                files,
                format!("runner_unavailable: no scratch directory: {error}"),
                runner.name(),
            ))
        }
    };
    let secs = secs_left();
    if secs == 0 {
        return Some(unverified(
            files,
            "timeout: no candidate-check wall remains for the JS touched tests".into(),
            runner.name(),
        ));
    }
    let after = run_js(
        runner,
        &bin,
        worktree,
        worktree,
        &files,
        scratch.path(),
        "candidate",
        secs,
    )
    .await;
    let mut out = unverified(files.clone(), String::new(), runner.name());
    out.command = after.command.clone();
    out.status_after = Some(after.status);
    out.reason_after = after.reason.clone();
    if after.status != BaselineStatus::Verified {
        out.reason = format!(
            "not compared: the candidate run did not finish: {}",
            after.reason
        );
        out.duration_secs = started.elapsed().as_secs();
        return Some(out);
    }
    out.failing_ids_after = Some(after.ids.clone());
    // Only the files that fail on the candidate need a base run, and only the
    // ones that exist there; a file new on the candidate has no base.
    let failing_files: Vec<String> = files
        .iter()
        .filter(|f| after.ids.iter().any(|id| js_file_of(id) == f.as_str()))
        .cloned()
        .collect();
    let on_base = files_at_commit(worktree, base_commit, &failing_files).await;
    if after.ids.is_empty() {
        out.status = BaselineStatus::Verified;
        out.reason = "base not run: no selected test fails on the candidate".into();
    } else if on_base.is_empty() {
        out.status = BaselineStatus::Verified;
        out.reason = "base not run: every failing test file is new on the candidate".into();
    } else {
        let secs = secs_left();
        let dest = scratch.path().join("base");
        if secs == 0 {
            out.reason = "timeout: no candidate-check wall remains for the base run".into();
        } else if let Err(error) = add_detached(worktree, &dest, base_commit).await {
            remove_detached(worktree, &dest).await;
            out.reason = format!("base_checkout_failed: {error}");
        } else {
            // The base checkout uses the candidate's installed packages.
            let link = dest.join("node_modules");
            if !link.exists() {
                link_dir(&worktree.join("node_modules"), &link);
            }
            let base_bin = link.join(".bin").join(runner.name());
            let before = run_js(
                runner,
                &base_bin,
                &dest,
                worktree,
                &on_base,
                scratch.path(),
                "base",
                secs,
            )
            .await;
            if link.is_symlink() {
                let _ = std::fs::remove_file(&link);
            }
            remove_detached(worktree, &dest).await;
            out.status = before.status;
            out.reason = before.reason;
            out.failing_ids_before = before.ids;
        }
    }
    out.duration_secs = started.elapsed().as_secs();
    let newly = out.newly_failing();
    out.failures = newly
        .new
        .iter()
        .take(FAILURE_MAX_TESTS)
        .map(|id| js_failure_context(worktree, id, &after.outputs))
        .collect();
    Some(out)
}

// --- step 2b: checks an UNCERTAIN reviewer asked for --------------------------

/// Most checks one evidence round runs.
pub const REVIEW_EVIDENCE_MAX_CHECKS: usize = 3;
/// Longest one check may run.
pub const REVIEW_EVIDENCE_CHECK_SECS: u64 = 120;
/// Most characters of one check's output the reviewer is shown (the tail).
const REVIEW_EVIDENCE_OUTPUT_CHARS: usize = 3_000;

/// One check a reviewer asked the harness to run, and what came of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EvidenceRun {
    /// What the reviewer said the check would show.
    pub what: String,
    pub command: String,
    /// `exit <code>`, `timed out after <n>s`, `stopped: <why>`,
    /// `refused: <why>` or `not run: <why>`.
    pub outcome: String,
    /// The tail of its combined output; empty when it did not run.
    pub output: String,
}

impl EvidenceRun {
    fn not_run(what: &str, command: &str, outcome: String) -> Self {
        Self {
            what: what.to_string(),
            command: command.to_string(),
            outcome,
            output: String::new(),
        }
    }

    /// Whether the command ran to an exit.
    pub fn ran(&self) -> bool {
        self.outcome.starts_with("exit ")
    }
}

/// Step 2b (Astra 2026-11-08: "UNCERTAIN: collect the identified missing
/// evidence once; if unresolved, escalate"): run the checks an UNCERTAIN
/// reviewer named (`(what, command)` pairs, at most
/// [`REVIEW_EVIDENCE_MAX_CHECKS`]) on a throwaway detached checkout of `head`.
///
/// - **Environment:** the worker tree's prepared environment, its generated
///   files and `node_modules` views ([`mirror_generated`]), the checkout
///   first on `PYTHONPATH`.
/// - **Limits:** each check runs under the kernel network sandbox with
///   [`REVIEW_EVIDENCE_CHECK_SECS`], and all of them before `deadline`.
/// - **Refusals:** a check `write_jail::review_evidence_refusal` refuses is
///   recorded and never run.
/// - **Isolation:** the worker's tree is never touched, and the checkout is
///   removed on every path.
/// - **No sandbox on this platform:** nothing runs.
pub async fn run_review_evidence(
    worktree: &Path,
    head: &str,
    requests: &[(String, String)],
    deadline: Instant,
) -> Vec<EvidenceRun> {
    let requests = &requests[..requests.len().min(REVIEW_EVIDENCE_MAX_CHECKS)];
    let none_run = |why: &str| -> Vec<EvidenceRun> {
        requests
            .iter()
            .map(|(what, command)| EvidenceRun::not_run(what, command, format!("not run: {why}")))
            .collect()
    };
    if requests.is_empty() {
        return Vec::new();
    }
    let Some(sandbox) = super::developer::shell::network_sandbox_launcher() else {
        return none_run("this platform has no network sandbox to run it under");
    };
    let scratch = match tempfile::Builder::new()
        .prefix("permagent-review-evidence-")
        .tempdir()
    {
        Ok(scratch) => scratch,
        Err(error) => return none_run(&format!("no scratch directory: {error}")),
    };
    let dest = scratch.path().join("candidate");
    if let Err(error) = add_detached(worktree, &dest, head).await {
        remove_detached(worktree, &dest).await;
        return none_run(&format!("the candidate could not be checked out: {error}"));
    }
    let kind = if has_python_project_marker(&dest) {
        RunnerKind::Pytest
    } else {
        RunnerKind::Other
    };
    let mut env = run_env(&dest, worktree, kind);
    env.push(("PERMAGENT_EVIDENCE_SANDBOX".into(), sandbox.into()));
    env.push((
        "PERMAGENT_EVIDENCE_PROFILE".into(),
        super::developer::shell::NETWORK_FENCE_PROFILE.into(),
    ));
    let mut runs = Vec::with_capacity(requests.len());
    for (what, command) in requests {
        if let Some(why) =
            crate::security::write_jail::review_evidence_refusal(command, &dest, worktree)
        {
            runs.push(EvidenceRun::not_run(
                what,
                command,
                format!("refused: {why}"),
            ));
            continue;
        }
        let secs = deadline
            .saturating_duration_since(Instant::now())
            .as_secs()
            .min(REVIEW_EVIDENCE_CHECK_SECS);
        if secs == 0 {
            runs.push(EvidenceRun::not_run(
                what,
                command,
                "not run: no review time was left".into(),
            ));
            continue;
        }
        let mut env = env.clone();
        env.push(("PERMAGENT_EVIDENCE_COMMAND".into(), command.clone()));
        // The command travels in the environment, so no quoting can break
        // out of the sandboxed shell.
        let run = run_command(
            r#"exec "$PERMAGENT_EVIDENCE_SANDBOX" -p "$PERMAGENT_EVIDENCE_PROFILE" /bin/sh -c "$PERMAGENT_EVIDENCE_COMMAND""#,
            &dest,
            &env,
            secs,
        )
        .await;
        let outcome = match &run.end {
            RunEnd::Exited => match run.exit {
                Some(code) => format!("exit {code}"),
                None => "stopped: ended by a signal".to_string(),
            },
            RunEnd::TimedOut if run.output.is_empty() => format!("timed out after {secs}s"),
            RunEnd::TimedOut => format!("stopped: {}", run.output.lines().next().unwrap_or("")),
            RunEnd::SpawnError(error) => format!("not run: {error}"),
        };
        let output = if run.end_is_exit() {
            output_tail(
                &ANSI_RE.replace_all(&run.output, ""),
                REVIEW_EVIDENCE_OUTPUT_CHARS,
            )
        } else {
            String::new()
        };
        runs.push(EvidenceRun {
            what: what.clone(),
            command: command.clone(),
            outcome,
            output,
        });
    }
    remove_detached(worktree, &dest).await;
    runs
}

/// The last `max_chars` characters of `text`, marked when cut.
fn output_tail(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.trim_end().to_string();
    }
    let tail: String = text.chars().skip(count - max_chars).collect();
    format!(
        "[… {} earlier characters cut]\n{}",
        count - max_chars,
        tail.trim_end()
    )
}

/// The `REQUESTED_EVIDENCE` section body for the reviewer: each check, how it
/// ended and its output, stated as the harness's own run.
pub fn render_review_evidence(runs: &[EvidenceRun]) -> String {
    let mut out = String::from(
        "The harness ran these checks itself, once, on a throwaway checkout of the exact \
         candidate under review, with no network. Outputs are the commands' own.\n",
    );
    for (index, run) in runs.iter().enumerate() {
        out.push_str(&format!(
            "\nCHECK {n}: {what}\n$ {command}\nRESULT: {outcome}\n",
            n = index + 1,
            what = run.what,
            command = run.command,
            outcome = run.outcome,
        ));
        if !run.output.is_empty() {
            out.push_str(&format!("OUTPUT:\n{}\n", run.output));
        }
    }
    out
}

#[cfg(unix)]
fn link_dir(target: &Path, link: &Path) {
    let _ = std::os::unix::fs::symlink(target, link);
}

#[cfg(not(unix))]
fn link_dir(_target: &Path, _link: &Path) {}

/// Whether `touched` is an H5 JS record (its runner is vitest or jest).
fn is_js_touched(touched: &TouchedFileTests) -> bool {
    matches!(touched.runner.as_str(), "vitest" | "jest")
        || touched.reason.starts_with(REASON_NO_JS_RUNNER)
}

/// Put `js` on the candidate record unless that already carries failures.
fn attach_touched(after: &mut BaselineTests, js: TouchedFileTests) {
    if after
        .touched_file_tests
        .as_ref()
        .is_none_or(|t| t.failures.is_empty())
    {
        after.touched_file_tests = Some(js);
    }
}

/// H5: fold the JS touched-tests check into the evidence the acceptance filter
/// compares: `baseline` (the card's X1 record) and `after` (the X1 command
/// re-run on the candidate). Returns the pair the filter should use. Pure.
///
/// - both runs compared, X1 measured on both sides: the JS ids join each side;
/// - both runs compared and a test newly fails: that is conclusive on its own,
///   whatever X1 says;
/// - both runs compared and clean, X1 not measured and not another runner's
///   (empty or `node`) and its base record not `ok`: the JS check is the
///   repository's measurement;
/// - a timeout or a crash on either side: the candidate's check is not a pass,
///   unless X1 already found a newly failing test;
/// - no supported runner: nothing changes (never a pass on its own).
pub fn fold_js_touched(
    baseline: Option<BaselineTests>,
    after: Option<BaselineTests>,
    js: TouchedFileTests,
) -> (Option<BaselineTests>, Option<BaselineTests>) {
    let newly = js.newly_failing();
    let x1_measured = baseline.as_ref().is_some_and(BaselineTests::is_ok)
        && after.as_ref().is_some_and(BaselineTests::is_ok);
    if newly.comparable {
        if x1_measured {
            return match (baseline, after) {
                (Some(mut base), Some(mut cand)) => {
                    let mut ids: BTreeSet<String> = base.failing_ids.iter().cloned().collect();
                    ids.extend(js.failing_ids_before.iter().cloned());
                    base.failing_ids = ids.into_iter().collect();
                    let mut ids: BTreeSet<String> = cand.failing_ids.iter().cloned().collect();
                    ids.extend(js.failing_ids_after.iter().flatten().cloned());
                    cand.failing_ids = ids.into_iter().collect();
                    attach_touched(&mut cand, js);
                    (Some(base), Some(cand))
                }
                // Not reached: x1_measured means both runs are present.
                unchanged => unchanged,
            };
        }
        let x1_other_runner = baseline
            .as_ref()
            .is_some_and(|b| !b.runner.is_empty() && b.runner != "node");
        let x1_base_ok = baseline.as_ref().is_some_and(BaselineTests::is_ok);
        if !newly.new.is_empty() || (!x1_other_runner && !x1_base_ok) {
            let base = js.as_baseline();
            let mut cand = base.clone();
            cand.failing_ids = js.failing_ids_after.clone().unwrap_or_default();
            cand.reason = js.reason_after.clone();
            cand.touched_file_tests = Some(js);
            return (Some(base), Some(cand));
        }
        let mut after = after;
        if let Some(cand) = after.as_mut() {
            attach_touched(cand, js);
        }
        return (baseline, after);
    }
    let environment = !js.reason.starts_with(REASON_NO_JS_RUNNER);
    let mut after = after;
    if let Some(cand) = after.as_mut() {
        let primary_new = baseline
            .as_ref()
            .is_some_and(|b| !newly_failing(b, &cand.failing_ids).new.is_empty());
        if environment && cand.is_ok() && !primary_new {
            cand.status = BaselineStatus::Unverified;
            cand.reason = format!(
                "the {} touched-tests check did not complete: {}",
                if js.runner.is_empty() {
                    "JS"
                } else {
                    js.runner.as_str()
                },
                js.reason
            );
            cand.failing_ids.clear();
            cand.passing_count = None;
        }
        attach_touched(cand, js);
    }
    (baseline, after)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn x5b_django_shaped_dir() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("django/forms")).unwrap();
        std::fs::create_dir_all(root.join("tests")).unwrap();
        std::fs::write(
            root.join("package.json"),
            r#"{"scripts":{"test":"eslint ."}}"#,
        )
        .unwrap();
        std::fs::write(root.join("setup.py"), "").unwrap();
        for name in [
            "django/forms/widgets.py",
            "django/forms/fields.py",
            "tests/test_a.py",
        ] {
            std::fs::write(root.join(name), "").unwrap();
        }
        dir
    }

    #[test]
    fn x5b_the_runner_follows_the_hint_not_the_first_manifest() {
        let dir = x5b_django_shaped_dir();
        let hint = vec!["django/forms/widgets.py".to_string()];
        let (kind, label) = detect_runner(dir.path(), &hint).unwrap();
        assert_eq!(kind, RunnerKind::Pytest, "{label}");
        // No hint: the repo is mostly `.py`.
        let (kind, _) = detect_runner(dir.path(), &[]).unwrap();
        assert_eq!(kind, RunnerKind::Pytest);
    }

    fn v1_names(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn v1_runtests_labels_map_source_hints_to_test_packages() {
        let tests = v1_names(&[
            "forms_tests",
            "migrations",
            "utils_tests",
            "db_functions",
            "dbshell",
            "admin_views",
        ]);
        let labels = |hint: &[&str]| runtests_labels(&v1_names(hint), &tests);
        assert_eq!(labels(&["django/forms/widgets.py"]), vec!["forms_tests"]);
        assert_eq!(
            labels(&["django/db/migrations/serializer.py"]),
            vec!["migrations"]
        );
        assert_eq!(labels(&["django/utils/html.py"]), vec!["utils_tests"]);
        // Test files named in the hint become dotted labels.
        assert_eq!(
            labels(&["tests/forms_tests/tests/test_widgets.py"]),
            vec!["forms_tests.tests.test_widgets"]
        );
        assert_eq!(
            labels(&["./django/forms/a.py", "django/forms/b.py"]),
            vec!["forms_tests"]
        );
        // Nothing related: empty, never the whole suite; non-Python ignored.
        assert!(labels(&["django/nothing/x.py", "docs/a.txt", "setup.py"]).is_empty());
        assert!(labels(&["tests/runtests.py"]).is_empty());
    }

    #[test]
    fn v1_runtests_label_is_the_runtests_kind_and_accepts_python_only() {
        let (kind, _) = runner_of_label("python tests/runtests.py".to_string());
        assert_eq!(kind, RunnerKind::Runtests);
        let (kind, _) = runner_of_label("python other.py".to_string());
        assert_eq!(kind, RunnerKind::Other);
        assert!(accepts(RunnerKind::Runtests, "django/a.py"));
        assert!(!accepts(RunnerKind::Runtests, "django/a.js"));
    }

    #[test]
    fn v1_runtests_plan_scopes_to_labels_and_never_runs_the_suite() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("tests/forms_tests")).unwrap();
        std::fs::create_dir_all(root.join("django/forms")).unwrap();
        std::fs::write(root.join("setup.py"), "").unwrap();
        std::fs::write(root.join("tests/runtests.py"), "").unwrap();
        std::fs::write(root.join("django/forms/widgets.py"), "").unwrap();
        let planned = plan(root, &["django/forms/widgets.py".to_string()]).unwrap();
        assert_eq!(planned.kind, RunnerKind::Runtests);
        assert_eq!(planned.command, "python tests/runtests.py 'forms_tests'");
        assert_eq!(planned.scope, BaselineScope::Related);
        // No related label: an empty command, which `compute_in` turns into
        // `unverified`.
        let none = plan(root, &["django/zzz/x.py".to_string()]).unwrap();
        assert!(none.command.is_empty());
    }

    #[test]
    fn v1_runtests_output_parses_failing_ids() {
        let output = "FAIL: test_x (forms_tests.tests.test_widgets.WidgetTest)\n\
                      ERROR: test_y (migrations.test_writer.WriterTests)\n";
        let ids = failing_test_ids(output);
        assert!(ids.contains("test_x (forms_tests.tests.test_widgets.WidgetTest)"));
        assert_eq!(ids.len(), 2);
    }

    #[test]
    fn x5b_a_real_node_repo_keeps_the_node_runner() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("package.json"), r#"{"scripts":{"test":"jest"}}"#).unwrap();
        for name in ["a.js", "b.js", "c.ts", "tool.py"] {
            std::fs::write(root.join(name), "").unwrap();
        }
        let (kind, _) = detect_runner(root, &[]).unwrap();
        assert_eq!(kind, RunnerKind::Node);
        let (kind, _) = detect_runner(root, &["a.js".to_string()]).unwrap();
        assert_eq!(kind, RunnerKind::Node);
    }

    #[test]
    fn x5b_pick_label_prefers_the_matching_ecosystem_then_a_test_label() {
        let labels = vec!["npm run test".to_string(), "pytest".to_string()];
        let py: BTreeSet<_> = [worktree_env::Ecosystem::Python].into_iter().collect();
        assert_eq!(pick_label(&labels, &py).as_deref(), Some("pytest"));
        let none = BTreeSet::new();
        assert_eq!(pick_label(&labels, &none).as_deref(), Some("npm run test"));
    }

    fn ok_record(ids: &[&str]) -> BaselineTests {
        BaselineTests {
            recorded_at: "2026-10-02T00:00:00Z".into(),
            command: "pytest -q".into(),
            scope: BaselineScope::Related,
            runner: "pytest".into(),
            failing_ids: ids.iter().map(|s| s.to_string()).collect(),
            passing_count: Some(3),
            status: BaselineStatus::Verified,
            reason: String::new(),
            duration_secs: 1,
            tree_hash: "abc".into(),
            tree: String::new(),
            touched_file_tests: None,
        }
    }

    async fn run_fake(script: &str, time_box: u64) -> BaselineTests {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("fake_runner.sh"), script).unwrap();
        execute_baseline(
            "sh ./fake_runner.sh",
            BaselineScope::Related,
            "pytest",
            "pytest",
            dir.path(),
            &[],
            "tree1",
            time_box,
        )
        .await
    }

    #[test]
    fn x1_record_has_the_fixed_card_shape() {
        let value = ok_record(&["t.py::a"]).to_value();
        for key in [
            "recorded_at",
            "command",
            "scope",
            "runner",
            "failing_ids",
            "passing_count",
            "status",
            "reason",
            "duration_secs",
            "tree_hash",
        ] {
            assert!(value.get(key).is_some(), "missing key {key}");
        }
        assert_eq!(value["scope"], "related");
        assert_eq!(value["status"], "ok");
        let meta = serde_json::json!({ BASELINE_CARD_KEY: value });
        assert_eq!(
            BaselineTests::from_card_metadata(&meta),
            Some(ok_record(&["t.py::a"]))
        );
        assert_eq!(
            BaselineTests::unverified("x").to_value()["status"],
            "unverified"
        );
        assert_eq!(BaselineTests::unverified("x").to_value()["scope"], "none");
    }

    #[tokio::test]
    async fn x1_failures_are_recorded_ok_with_their_ids() {
        let record = run_fake(
            "printf 'FAILED t.py::a - x\\nFAILED t.py::b - y\\n1 passed, 2 failed in 1s\\n'\nexit 1\n",
            30,
        )
        .await;
        assert_eq!(record.status, BaselineStatus::Verified, "{record:?}");
        assert_eq!(record.failing_ids, vec!["t.py::a", "t.py::b"]);
        assert_eq!(record.passing_count, Some(1));
        assert_eq!(record.tree_hash, "tree1");
    }

    #[tokio::test]
    async fn x4_the_recorded_command_reruns_on_the_candidate_tree() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("fake_runner.sh"),
            "echo 'FAILED t.py::new - boom'\nexit 1\n",
        )
        .unwrap();
        let mut baseline = ok_record(&["t.py::old"]);
        baseline.command = "sh ./fake_runner.sh".to_string();
        let after = run_recorded_on_candidate(dir.path(), &baseline, 30).await;
        assert_eq!(after.status, BaselineStatus::Verified, "{after:?}");
        assert_eq!(after.failing_ids, vec!["t.py::new"]);
        // The comparison the acceptance filter makes: only t.py::new is new.
        let split = newly_failing(&baseline, &after.failing_ids);
        assert_eq!(split.new, vec!["t.py::new"]);
        // An unmeasured baseline never produces a failing set.
        let none = run_recorded_on_candidate(
            dir.path(),
            &BaselineTests::unverified("environment error"),
            30,
        )
        .await;
        assert_eq!(none.status, BaselineStatus::Unverified);
        assert!(none.failing_ids.is_empty());
    }

    fn candidate_touched(command: String) -> TouchedFileTests {
        TouchedFileTests {
            files: vec!["tests/t.py".into()],
            symbols: vec!["changed_symbol".into()],
            failing_ids_before: Vec::new(),
            failing_ids_after: None,
            command,
            runner: "other".into(),
            status: BaselineStatus::Verified,
            reason: String::new(),
            status_after: None,
            reason_after: String::new(),
            duration_secs: 0,
            failures: Vec::new(),
            selection_note: String::new(),
        }
    }

    #[tokio::test]
    async fn x4_bounded_candidate_with_no_check_wall_never_starts_the_command() {
        for remaining in [Duration::from_secs(4), Duration::from_secs(5)] {
            let dir = tempfile::tempdir().unwrap();
            let marker = dir.path().join("started");
            let mut baseline = ok_record(&[]);
            baseline.runner = "other".into();
            baseline.command = "touch started; echo '1 passed in 0s'".into();

            let after = run_recorded_on_candidate_with_wall(
                dir.path(),
                &baseline,
                30,
                Some(remaining),
                Duration::from_secs(5),
            )
            .await;

            assert_eq!(after.status, BaselineStatus::Unverified, "{after:?}");
            assert!(after.reason.starts_with("timeout:"), "{}", after.reason);
            assert!(!marker.exists(), "expired check unexpectedly ran");
        }
    }

    #[test]
    fn x4_ample_bounded_wall_keeps_time_for_touched_after_primary_cap() {
        let shared =
            candidate_check_wall(Some(Duration::from_secs(600)), Duration::from_secs(180)).unwrap();
        assert_eq!(shared, Duration::from_secs(420));

        let primary = phase_time_box(Duration::from_secs(300), shared);
        assert_eq!(primary, Duration::from_secs(300));
        let touched = phase_time_box(Duration::from_secs(240), shared - primary);
        assert_eq!(touched, Duration::from_secs(120));
    }

    #[tokio::test]
    async fn x4_unbounded_candidate_keeps_the_independent_touched_run() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("touched-ran");
        let mut baseline = ok_record(&[]);
        baseline.runner = "other".into();
        baseline.command = "echo '1 passed in 0s'".into();
        baseline.touched_file_tests = Some(candidate_touched(
            "touch touched-ran; echo '1 passed in 0s'".into(),
        ));

        let after = run_recorded_on_candidate_with_wall(
            dir.path(),
            &baseline,
            30,
            None,
            Duration::from_secs(5),
        )
        .await;

        assert_eq!(after.status, BaselineStatus::Verified, "{after:?}");
        assert!(marker.exists(), "unbounded touched-file check did not run");
        assert_eq!(
            after
                .touched_file_tests
                .as_ref()
                .and_then(|t| t.status_after),
            Some(BaselineStatus::Verified)
        );
    }

    #[tokio::test]
    async fn x4_unbounded_primary_failure_still_runs_touched_as_before() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("touched-ran");
        let mut baseline = ok_record(&[]);
        baseline.runner = "other".into();
        baseline.command = "echo 'FAILED t.py::new - boom'; exit 1".into();
        baseline.touched_file_tests = Some(candidate_touched(
            "touch touched-ran; echo '1 passed in 0s'".into(),
        ));

        let after = run_recorded_on_candidate_with_wall(
            dir.path(),
            &baseline,
            30,
            None,
            Duration::from_secs(5),
        )
        .await;

        assert_eq!(after.status, BaselineStatus::Verified, "{after:?}");
        assert_eq!(after.failing_ids, vec!["t.py::new"]);
        assert!(marker.exists(), "unbounded touched-file check did not run");
    }

    #[tokio::test]
    async fn x4_primary_new_failure_is_preserved_without_a_later_touched_run() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("touched-ran");
        let mut baseline = ok_record(&["t.py::old"]);
        baseline.runner = "other".into();
        baseline.command = "echo 'FAILED t.py::new - boom'; exit 1".into();
        baseline.touched_file_tests = Some(candidate_touched("touch touched-ran; sleep 10".into()));

        let after = run_recorded_on_candidate_with_wall(
            dir.path(),
            &baseline,
            30,
            Some(Duration::from_secs(6)),
            Duration::from_secs(5),
        )
        .await;

        assert_eq!(after.status, BaselineStatus::Verified, "{after:?}");
        assert_eq!(after.failing_ids, vec!["t.py::new"]);
        assert!(
            !marker.exists(),
            "conclusive primary failure ran touched tests"
        );
    }

    #[tokio::test]
    async fn x4_touched_timeout_never_turns_a_partial_check_into_a_pass() {
        let dir = tempfile::tempdir().unwrap();
        let mut baseline = ok_record(&[]);
        baseline.runner = "other".into();
        baseline.command = "echo '1 passed in 0s'".into();
        baseline.touched_file_tests = Some(candidate_touched("sleep 3".into()));

        let after = run_recorded_on_candidate_with_wall(
            dir.path(),
            &baseline,
            30,
            Some(Duration::from_secs(7)),
            Duration::from_secs(5),
        )
        .await;

        assert_eq!(after.status, BaselineStatus::Unverified, "{after:?}");
        assert!(after.reason.starts_with("timeout:"), "{}", after.reason);
        assert!(after.failing_ids.is_empty());
    }

    #[tokio::test]
    async fn x1_a_clean_run_is_ok_with_no_failures() {
        let record = run_fake("echo '5 passed in 1s'\nexit 0\n", 30).await;
        assert_eq!(record.status, BaselineStatus::Verified);
        assert!(record.failing_ids.is_empty());
        assert_eq!(record.passing_count, Some(5));
    }

    #[tokio::test]
    async fn x1_exit_127_is_unverified_never_failures() {
        let record = run_fake("echo 'sh: pytest: command not found'\nexit 127\n", 30).await;
        assert_eq!(record.status, BaselineStatus::Unverified);
        assert!(record.failing_ids.is_empty());
        assert!(
            record.reason.starts_with("environment:"),
            "{}",
            record.reason
        );
    }

    #[tokio::test]
    async fn x1_exit_126_is_unverified() {
        let record = run_fake("echo 'cannot execute'\nexit 126\n", 30).await;
        assert_eq!(record.status, BaselineStatus::Unverified);
        assert!(record.failing_ids.is_empty());
    }

    #[tokio::test]
    async fn x1_timeout_is_unverified() {
        let record = run_fake("sleep 30\n", 1).await;
        assert_eq!(record.status, BaselineStatus::Unverified);
        assert!(record.reason.starts_with("timeout"), "{}", record.reason);
    }

    #[tokio::test]
    async fn x1_a_runner_that_will_not_start_is_unverified() {
        let record = execute_baseline(
            "pytest -q",
            BaselineScope::Suite,
            "pytest",
            "pytest",
            Path::new("/nonexistent-baseline-dir"),
            &[],
            "",
            30,
        )
        .await;
        assert_eq!(record.status, BaselineStatus::Unverified);
        assert!(
            record.reason.contains("collection_runner_unavailable"),
            "{}",
            record.reason
        );
    }

    #[tokio::test]
    async fn x1_import_failure_of_the_repos_own_package_is_unverified() {
        let record = run_fake(
            "printf 'ERROR tests/test_a.py\\nE   ModuleNotFoundError: No module named mypkg\\n'\nexit 2\n",
            30,
        )
        .await;
        assert_eq!(record.status, BaselineStatus::Unverified, "{record:?}");
        assert!(record.failing_ids.is_empty());
    }

    #[tokio::test]
    async fn x1_a_runner_failure_naming_no_test_is_unverified() {
        let record = run_fake("echo 'INTERNALERROR boom'\nexit 3\n", 30).await;
        assert_eq!(record.status, BaselineStatus::Unverified);
        // Either classification is right: the runner-refused rule (an
        // `environment:` reason) may claim it before the generic one does.
        assert!(
            record.reason.starts_with("runner_failed") || record.reason.starts_with("environment:"),
            "{}",
            record.reason
        );
    }

    #[tokio::test]
    async fn x1_hundreds_of_failures_are_an_environment_not_a_baseline() {
        let script = format!(
            "i=0\nwhile [ $i -lt {} ]; do echo \"FAILED t.py::t$i - x\"; i=$((i+1)); done\nexit 1\n",
            BASELINE_MAX_IDS + 5
        );
        let record = run_fake(&script, 30).await;
        assert_eq!(record.status, BaselineStatus::Unverified);
        assert!(
            record.reason.starts_with("too_many_failures"),
            "{}",
            record.reason
        );
        assert!(record.failing_ids.is_empty());
    }

    #[test]
    fn x1_newly_failing_splits_new_from_pre_existing() {
        let baseline = ok_record(&["t.py::old", "t.py::old2"]);
        let after = vec![
            "t.py::old".to_string(),
            "t.py::fresh".to_string(),
            "t.py::fresh".to_string(),
        ];
        let result = newly_failing(&baseline, &after);
        assert!(result.comparable);
        assert_eq!(result.new, vec!["t.py::fresh"]);
        assert_eq!(result.pre_existing, vec!["t.py::old"]);
        let clean = newly_failing(&baseline, &[]);
        assert!(clean.comparable && clean.new.is_empty() && clean.pre_existing.is_empty());
    }

    #[test]
    fn x1_newly_failing_is_not_comparable_on_an_unverified_baseline() {
        let baseline = BaselineTests::unverified("timeout");
        let result = newly_failing(&baseline, &["t.py::a".to_string()]);
        assert!(!result.comparable);
        assert!(result.new.is_empty() && result.pre_existing.is_empty());
    }

    #[test]
    fn x1_reuse_rules() {
        assert!(reusable(&ok_record(&[]), "anything"));
        let mut no_runner = BaselineTests::unverified("no_runner: none");
        no_runner.tree_hash = "h".into();
        assert!(reusable(&no_runner, "h"));
        assert!(!reusable(&no_runner, "other"));
        let mut pending = BaselineTests::unverified(REASON_BOOTSTRAP_PENDING);
        pending.tree_hash = "h".into();
        assert!(!reusable(&pending, "h"));
    }

    async fn card_pool() -> (sqlx::Pool<sqlx::Sqlite>, String) {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .connect("sqlite::memory:")
            .await
            .unwrap();
        crate::session::spectral_schema::init_spectral_db(&pool)
            .await
            .unwrap();
        let card = crate::cards::create_card(
            &pool,
            crate::cards::CreateCard {
                project_id: crate::projects::PERSONAL_PROJECT_ID.to_string(),
                title: "goal".to_string(),
                description: None,
                card_type: Some("goal".to_string()),
                column_id: None,
                created_by: None,
                metadata_json: Some(serde_json::json!({"keep": 1})),
            },
        )
        .await
        .unwrap();
        (pool, card.id)
    }

    #[tokio::test]
    async fn x1_an_existing_ok_record_is_never_overwritten() {
        let (pool, card_id) = card_pool().await;
        assert!(write_record(&pool, &card_id, &BaselineTests::unverified("first")).await);
        assert!(write_record(&pool, &card_id, &ok_record(&["t.py::a"])).await);
        assert!(!write_record(&pool, &card_id, &BaselineTests::unverified("later")).await);
        assert!(!write_record(&pool, &card_id, &ok_record(&["t.py::z"])).await);
        let stored = existing_record(&pool, &card_id).await.unwrap();
        assert_eq!(stored.failing_ids, vec!["t.py::a"]);
        let card = crate::cards::get_card(&pool, &card_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            card.metadata_json["keep"], 1,
            "other keys survive the merge"
        );
    }

    #[tokio::test]
    async fn x1_dispatch_hook_returns_before_the_work_finishes() {
        let gate = std::sync::Arc::new(tokio::sync::Notify::new());
        let waiting = gate.clone();
        let handle = detach(async move {
            waiting.notified().await;
        });
        // `detach` is a plain (non-async) call: it returned with the task
        // still parked, so nothing the hook does can delay the worker.
        tokio::task::yield_now().await;
        assert!(!handle.is_finished());
        gate.notify_one();
        handle.await.unwrap();
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    #[test]
    fn x1_offline_compute_reads_the_seed_commit_not_the_head() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        git(&repo, &["config", "user.email", "t@t.t"]);
        git(&repo, &["config", "user.name", "t"]);
        // Seed: the suite has one failing test.
        std::fs::write(
            repo.join("Makefile"),
            "test:\n\t@echo 'FAILED tests/test_a.py::test_old - boom'; exit 1\n",
        )
        .unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "seed"]);
        let seed = git(&repo, &["rev-parse", "HEAD"]);
        // Later: the suite passes (the kept run's fix).
        std::fs::write(repo.join("Makefile"), "test:\n\t@echo '4 passed'; exit 0\n").unwrap();
        git(&repo, &["commit", "-q", "-am", "fix"]);
        let head_tree = tree_hash(&repo);

        let baseline = compute_baseline_offline(&repo, &seed, &[]);
        assert_eq!(baseline.status, BaselineStatus::Verified, "{baseline:?}");
        assert_eq!(baseline.failing_ids, vec!["tests/test_a.py::test_old"]);
        assert_eq!(baseline.scope, BaselineScope::Suite);
        assert!(!baseline.tree_hash.is_empty());
        // The kept workspace is untouched and the temporary worktree is gone.
        assert_eq!(tree_hash(&repo), head_tree);
        assert!(!git(&repo, &["worktree", "list"]).contains("permagent-baseline-"));
        let mut again = compute_baseline_offline(&repo, &seed, &[]);
        let mut first = baseline.clone();
        again.recorded_at.clear();
        first.recorded_at.clear();
        again.duration_secs = 0;
        first.duration_secs = 0;
        assert_eq!(again.failing_ids, first.failing_ids);

        let missing =
            compute_baseline_offline(&repo, "0000000000000000000000000000000000000000", &[]);
        assert_eq!(missing.status, BaselineStatus::Unverified);
        assert!(missing.reason.starts_with("seed_checkout_failed"));
    }

    /// Lane X1b fixture: a repo at `<tmp>/.permagent-goal-worktrees/run1` whose
    /// seed suite fails `test_old`; returns (tmp, repo, seed sha).
    fn x1b_fixture() -> (tempfile::TempDir, PathBuf, String) {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join(".permagent-goal-worktrees").join("run1");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        git(&repo, &["config", "user.email", "t@t.t"]);
        git(&repo, &["config", "user.name", "t"]);
        std::fs::write(
            repo.join("Makefile"),
            "test:\n\t@echo 'FAILED tests/test_a.py::test_old - boom'; exit 1\n",
        )
        .unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "seed"]);
        let seed = git(&repo, &["rev-parse", "HEAD"]);
        (tmp, repo, seed)
    }

    #[tokio::test]
    async fn x1b_the_baseline_runs_on_a_detached_seed_not_the_edited_worktree() {
        let (_tmp, repo, seed) = x1b_fixture();
        // The worker has already edited: its tree now passes.
        std::fs::write(repo.join("Makefile"), "test:\n\t@echo '4 passed'; exit 0\n").unwrap();
        let tree = tree_hash(&repo);
        let record = baseline_for_dispatch(&repo, Some(&seed), &[], "", &tree, 60).await;
        assert_eq!(record.status, BaselineStatus::Verified, "{record:?}");
        assert_eq!(record.tree, TREE_DETACHED);
        // The SEED's failure, not the worker's passing edit.
        assert_eq!(record.failing_ids, vec!["tests/test_a.py::test_old"]);
        // The worker's tree is untouched.
        assert_eq!(tree_hash(&repo), tree);
    }

    #[tokio::test]
    async fn x1b_the_detached_checkout_is_removed_afterwards() {
        let (tmp, repo, seed) = x1b_fixture();
        let tree = tree_hash(&repo);
        let _ = baseline_for_dispatch(&repo, Some(&seed), &[], "", &tree, 60).await;
        let listing = git(&repo, &["worktree", "list", "--porcelain"]);
        assert_eq!(listing.matches("worktree ").count(), 1, "{listing}");
        assert!(!tmp
            .path()
            .join(".permagent-goal-worktrees")
            .join(".baseline-run1")
            .exists());
    }

    /// With `core.hooksPath` in a tracked folder the project's hooks are files the
    /// worker can edit: no seed checkout runs one.
    #[cfg(unix)]
    #[tokio::test]
    async fn no_seed_checkout_runs_a_hook_of_the_project() {
        use std::os::unix::fs::PermissionsExt;

        let (tmp, repo, _) = x1b_fixture();
        let marker = tmp.path().join("hook-ran");
        let hook = repo.join(".githooks/post-checkout");
        std::fs::create_dir(repo.join(".githooks")).unwrap();
        std::fs::write(&hook, format!("#!/bin/sh\ntouch '{}'\n", marker.display())).unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "hook"]);
        git(&repo, &["config", "core.hooksPath", ".githooks"]);
        let seed = git(&repo, &["rev-parse", "HEAD"]);

        let dest = detached_dir_for(&repo).unwrap();
        add_detached(&repo, &dest, &seed).await.unwrap();
        let record = compute_baseline_at_commit(&repo, &seed, &[]).await;
        assert_eq!(record.status, BaselineStatus::Verified, "{record:?}");
        assert!(!marker.exists(), "a seed checkout ran the project's hook");

        let plain = tmp.path().join("plain");
        git(
            &repo,
            &["worktree", "add", "--detach", plain.to_str().unwrap()],
        );
        assert!(marker.exists(), "sanity: a plain checkout runs the hook");
    }

    #[tokio::test]
    async fn x1b_a_failed_checkout_falls_back_to_the_worker_tree() {
        // Not a git repository: `git worktree add` fails.
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("plain");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(
            dir.join("Makefile"),
            "test:\n\t@echo 'FAILED tests/test_a.py::test_w - boom'; exit 1\n",
        )
        .unwrap();
        let tree = tree_hash(&dir);
        let record = baseline_for_dispatch(&dir, Some("deadbeef"), &[], "", &tree, 60).await;
        assert_eq!(record.tree, TREE_WORKER);
        assert_eq!(record.status, BaselineStatus::Verified, "{record:?}");
        assert_eq!(record.failing_ids, vec!["tests/test_a.py::test_w"]);
    }

    #[test]
    fn x1_scope_picks_the_tests_named_by_the_files() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path();
        git(repo, &["init", "-q"]);
        git(repo, &["config", "user.email", "t@t.t"]);
        git(repo, &["config", "user.name", "t"]);
        std::fs::create_dir_all(repo.join("pkg")).unwrap();
        std::fs::create_dir_all(repo.join("tests")).unwrap();
        std::fs::write(repo.join("pytest.ini"), "[pytest]\n").unwrap();
        std::fs::write(repo.join("pkg/widget.py"), "x = 1\n").unwrap();
        std::fs::write(repo.join("tests/test_widget.py"), "def test_a(): pass\n").unwrap();
        std::fs::write(repo.join("tests/test_other.py"), "def test_b(): pass\n").unwrap();
        git(repo, &["add", "."]);
        git(repo, &["commit", "-q", "-m", "c"]);
        let files = related_test_files(RunnerKind::Pytest, repo, &["pkg/widget.py".to_string()]);
        assert_eq!(files, vec!["tests/test_widget.py"]);
        let direct = related_test_files(
            RunnerKind::Pytest,
            repo,
            &["tests/test_other.py".to_string()],
        );
        assert_eq!(direct, vec!["tests/test_other.py"]);
        assert_eq!(
            related_go_dirs(&["a/b/c.go".to_string(), "main.go".to_string()]),
            vec!["./a/b", "."]
        );
    }

    // --- Lane T2: the tests that exercise the touched symbols -------------------

    /// A python repo: `pkg/printer.py` defines `render_item` and `other_thing`;
    /// one test calls `render_item`, one only names it in a string, one calls
    /// nothing of the module, and a tracked symlink points outside the checkout.
    fn t2_repo() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(repo.join("pkg/tests")).unwrap();
        std::fs::create_dir_all(repo.join("tests")).unwrap();
        git(&repo, &["init", "-q"]);
        git(&repo, &["config", "user.email", "t@t.t"]);
        git(&repo, &["config", "user.name", "t"]);
        std::fs::write(
            repo.join("pkg/printer.py"),
            "def render_item(x):\n    return str(x)\n\n\ndef other_thing(y):\n    return y\n",
        )
        .unwrap();
        std::fs::write(
            repo.join("pkg/tests/test_printer.py"),
            "from pkg.printer import render_item\n\n\n\
             def test_render():\n    assert render_item(1) == '1'\n\n\n\
             def test_names_it_only_in_a_string():\n    label = 'render_item'\n    assert label\n\n\n\
             def test_unrelated():\n    assert 1 == 1\n",
        )
        .unwrap();
        std::fs::write(
            repo.join("tests/test_other.py"),
            "def test_nothing():\n    assert True\n",
        )
        .unwrap();
        let outside = tmp.path().join("outside.py");
        std::fs::write(
            &outside,
            "def test_leak():\n    render_item('SECRET-OUTSIDE')\n",
        )
        .unwrap();
        std::os::unix::fs::symlink(&outside, repo.join("pkg/tests/test_leak.py")).unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "seed"]);
        (tmp, repo)
    }

    #[test]
    fn t2a_a_test_that_calls_the_symbol_is_found_and_one_that_does_not_is_not() {
        let (_tmp, repo) = t2_repo();
        let found = discover_touched_tests(
            &repo,
            &["pkg/printer.py".to_string()],
            "render_item returns the wrong text",
        );
        assert_eq!(found.symbols, vec!["render_item".to_string()]);
        let names: Vec<&str> = found.tests.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, vec!["test_render"], "{found:?}");
        assert_eq!(found.tests[0].calls, vec!["render_item".to_string()]);
        assert!(found.tests[0].text.contains("assert render_item(1)"));
        assert_eq!(found.files, vec!["pkg/tests/test_printer.py".to_string()]);
        assert!(!found.by_name_only);
    }

    #[test]
    fn t2a_without_a_named_symbol_every_public_definition_is_searched() {
        let (_tmp, repo) = t2_repo();
        let found = discover_touched_tests(&repo, &["pkg/printer.py".to_string()], "fix printing");
        assert!(found.symbols.contains(&"render_item".to_string()));
        assert!(found.symbols.contains(&"other_thing".to_string()));
        assert_eq!(found.tests.len(), 1);
    }

    #[test]
    fn t2a_a_module_no_test_calls_falls_back_to_the_test_file_named_like_it() {
        let (_tmp, repo) = t2_repo();
        std::fs::write(
            repo.join("pkg/lonely.py"),
            "def lonely_thing():\n    return 1\n",
        )
        .unwrap();
        std::fs::write(
            repo.join("tests/test_lonely.py"),
            "def test_first():\n    assert True\n",
        )
        .unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "more"]);
        let found = discover_touched_tests(&repo, &["pkg/lonely.py".to_string()], "lonely_thing");
        assert!(found.by_name_only, "{found:?}");
        assert_eq!(found.files, vec!["tests/test_lonely.py".to_string()]);
        assert_eq!(found.tests[0].name, "test_first");
    }

    #[test]
    fn t2a_nothing_outside_the_checkout_is_read() {
        let (_tmp, repo) = t2_repo();
        let found = discover_touched_tests(
            &repo,
            &[
                "pkg/printer.py".to_string(),
                "../outside.py".to_string(),
                "/etc/passwd".to_string(),
            ],
            "render_item",
        );
        // The tracked symlink to a file outside the checkout is skipped...
        assert!(
            found.tests.iter().all(|t| t.name != "test_leak"),
            "{found:?}"
        );
        assert!(!found.files.iter().any(|f| f.contains("test_leak")));
        // ...and so are a `..` path and an absolute one.
        let escaped = discover_touched_tests(
            &repo,
            &["../outside.py".to_string(), "/etc/passwd".to_string()],
            "render_item",
        );
        assert_eq!(escaped, TouchedDiscovery::default());
        assert!(checkout_file(
            &std::fs::canonicalize(&repo).unwrap(),
            "pkg/tests/test_leak.py"
        )
        .is_none());
    }

    #[test]
    fn t2a_definition_text_keeps_decorators_and_caps_long_bodies() {
        let source = "@mock.patch('a.b')\n@pytest.mark.parametrize('x', [1])\ndef test_it(x):\n"
            .to_string()
            + "    assert x\n".repeat(60).as_str()
            + "\n\ndef after():\n    pass\n";
        let lines: Vec<&str> = source.lines().collect();
        let text = definition_text(&lines, 3, &[3, 65], true, 30);
        assert!(text.starts_with("@mock.patch"), "{text}");
        assert!(text.contains("more lines)"), "{text}");
        assert!(text.lines().count() <= 31, "{}", text.lines().count());
        assert!(!text.contains("def after"));
        // A multi-line signature does not end the body early.
        let sig = "def test_sig(\n    a,\n):\n    assert a\n";
        let lines: Vec<&str> = sig.lines().collect();
        assert!(definition_text(&lines, 1, &[], true, 30).contains("assert a"));
    }

    fn t2_touched(before: &[&str]) -> TouchedFileTests {
        TouchedFileTests {
            files: vec!["tests/test_a.py".to_string()],
            symbols: vec!["conv".to_string()],
            failing_ids_before: before.iter().map(|s| s.to_string()).collect(),
            failing_ids_after: None,
            command: "sh ./touched.sh".to_string(),
            runner: "pytest".to_string(),
            status: BaselineStatus::Verified,
            reason: String::new(),
            status_after: None,
            reason_after: String::new(),
            duration_secs: 1,
            failures: Vec::new(),
            selection_note: String::new(),
        }
    }

    const T2_TIP_REPORT: &str = "cat <<'EOF'\n\
=================================== FAILURES ===================================\n\
___________________________________ test_conv ___________________________________\n\
\n\
    def test_conv():\n\
>       assert conv(1) == 2\n\
E       assert 1 == 2\n\
\n\
tests/test_a.py:3: AssertionError\n\
=========================== short test summary info ============================\n\
FAILED tests/test_a.py::test_conv - assert 1 == 2\n\
1 failed, 4 passed in 0.1s\n\
EOF\n\
exit 1\n";

    #[tokio::test]
    async fn t2b_a_whole_file_run_that_fails_only_at_the_tip_is_a_newly_failing_test() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("tests")).unwrap();
        std::fs::write(
            root.join("tests/test_a.py"),
            "def conv(x):\n    return x\n\n\ndef test_conv():\n    assert conv(1) == 2\n",
        )
        .unwrap();
        // The related-scope run (X1) is clean at the tip; only the whole file fails.
        std::fs::write(root.join("x1.sh"), "echo '3 passed'\nexit 0\n").unwrap();
        std::fs::write(root.join("touched.sh"), T2_TIP_REPORT).unwrap();
        let mut baseline = ok_record(&[]);
        baseline.command = "sh ./x1.sh".to_string();
        baseline.touched_file_tests = Some(t2_touched(&[]));
        let after = run_recorded_on_candidate(root, &baseline, 30).await;
        assert_eq!(after.status, BaselineStatus::Verified, "{after:?}");
        assert_eq!(after.failing_ids, vec!["tests/test_a.py::test_conv"]);
        // The comparison every consumer already makes sees a new failure.
        let split = newly_failing(&baseline, &after.failing_ids);
        assert_eq!(split.new, vec!["tests/test_a.py::test_conv"]);
        assert!(split.comparable);
        // And the penalty the X2c rule gives it in the acceptance filter.
        let verdict = super::super::acceptance_filter::AcceptanceFilter::default().evaluate(
            &super::super::acceptance_filter::AcceptanceInput {
                after_failing: Some(after.failing_ids.clone()),
                baseline: super::super::acceptance_filter::baseline_evidence(Some(&baseline)),
                ..Default::default()
            },
        );
        assert!(
            verdict
                .penalties
                .contains(&super::super::acceptance_filter::FILTER_NO_NEW_FAILURES),
            "{:?}",
            verdict.facts
        );
        // The fact itself: before/after ids and the failing test's own words.
        let fact = after.touched_file_tests.as_ref().unwrap();
        assert_eq!(fact.failing_ids_before, Vec::<String>::new());
        assert_eq!(
            fact.failing_ids_after,
            Some(vec!["tests/test_a.py::test_conv".to_string()])
        );
        assert_eq!(fact.newly_failing().new, vec!["tests/test_a.py::test_conv"]);
        assert_eq!(fact.failures.len(), 1);
        assert_eq!(fact.failures[0].name, "test_conv");
        assert!(fact.failures[0].source.contains("assert conv(1) == 2"));
        assert!(fact.failures[0].output.contains("E       assert 1 == 2"));
    }

    #[tokio::test]
    async fn t2b_a_test_that_already_failed_at_the_seed_is_not_newly_failing() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("x1.sh"), "echo '3 passed'\nexit 0\n").unwrap();
        std::fs::write(root.join("touched.sh"), T2_TIP_REPORT).unwrap();
        let mut baseline = ok_record(&["tests/test_a.py::test_conv"]);
        baseline.command = "sh ./x1.sh".to_string();
        baseline.touched_file_tests = Some(t2_touched(&["tests/test_a.py::test_conv"]));
        let after = run_recorded_on_candidate(root, &baseline, 30).await;
        let split = newly_failing(&baseline, &after.failing_ids);
        assert!(split.new.is_empty(), "{split:?}");
        assert!(after.touched_file_tests.unwrap().failures.is_empty());
    }

    #[test]
    fn t2b_the_seed_run_joins_the_baseline_ids_and_an_unverified_one_joins_nothing() {
        let mut record = ok_record(&["t.py::x"]);
        merge_touched_before(&mut record, t2_touched(&["tests/test_a.py::test_old"]));
        assert_eq!(
            record.failing_ids,
            vec!["t.py::x", "tests/test_a.py::test_old"]
        );
        assert!(record.touched_file_tests.is_some());
        let mut record = ok_record(&["t.py::x"]);
        let mut unverified = t2_touched(&["tests/test_a.py::test_old"]);
        unverified.status = BaselineStatus::Unverified;
        merge_touched_before(&mut record, unverified);
        assert_eq!(record.failing_ids, vec!["t.py::x"]);
        // The record round-trips through the card shape with the fact on it,
        // and an older record without it still reads.
        let value = record.to_value();
        assert!(value.get("touched_file_tests").is_some());
        let back =
            BaselineTests::from_card_metadata(&serde_json::json!({ BASELINE_CARD_KEY: value }));
        assert_eq!(back.unwrap(), record);
        let old = ok_record(&[]).to_value();
        assert!(old.get("touched_file_tests").is_none());
    }

    #[test]
    fn t2b_the_command_runs_the_whole_files_for_each_runner() {
        let files = vec![
            "tests/forms_tests/test_a.py".to_string(),
            "t.py".to_string(),
        ];
        let (command, runner) = touched_command(RunnerKind::Pytest, "pytest", &files).unwrap();
        assert_eq!(runner, "pytest");
        assert_eq!(
            command,
            "pytest -q -p no:cacheprovider 'tests/forms_tests/test_a.py' 't.py'"
        );
        let (command, runner) =
            touched_command(RunnerKind::Runtests, "python tests/runtests.py", &files).unwrap();
        assert_eq!(runner, "runtests");
        assert_eq!(command, "python tests/runtests.py 'forms_tests.test_a'");
        assert!(touched_command(RunnerKind::Cargo, "cargo test", &files).is_none());
    }

    #[test]
    fn t2c_the_output_of_the_failing_test_is_cut_from_the_report() {
        let output = format!(
            "{}\n{}",
            "_________________ test_other _________________\n\nE   other\n\
             _________________ test_conv _________________\n\n    def test_conv():\n\
             >       assert conv(1) == 2\nE       assert 1 == 2\n\ntests/test_a.py:3: AssertionError\n\
             =========== short test summary info ===========\n",
            "FAILED tests/test_a.py::test_conv - assert 1 == 2"
        );
        let text = failure_output_for(&output, "tests/test_a.py::test_conv");
        assert!(text.contains("assert 1 == 2"), "{text}");
        assert!(!text.contains("other"), "{text}");
        assert!(!text.contains("short test summary"), "{text}");
        // Unittest-style report.
        let unittest = "FAIL: test_x (mod.Cls.test_x)\n------\nTraceback:\n  boom\nAssertionError: 'a' != 'b'\n\n======\nRan 3 tests\n";
        let text = failure_output_for(unittest, "mod.Cls.test_x");
        assert!(text.contains("AssertionError: 'a' != 'b'"), "{text}");
        // Only the summary line is left: it is what is quoted.
        let summary = "FAILED tests/t.py::test_y - boom\n";
        assert_eq!(
            failure_output_for(summary, "tests/t.py::test_y"),
            "FAILED tests/t.py::test_y - boom"
        );
    }

    #[test]
    fn t2c_the_failing_tests_source_is_found_in_its_class_and_capped_at_forty_lines() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("tests")).unwrap();
        let body = "        assert 1\n".repeat(80);
        std::fs::write(
            dir.path().join("tests/test_a.py"),
            format!(
                "class TestA:\n    def test_x(self):\n        assert 'a'\n\n\n\
                 class TestB:\n    def test_x(self):\n{body}"
            ),
        )
        .unwrap();
        let a = failure_source(dir.path(), "tests/test_a.py::TestA::test_x").unwrap();
        assert!(a.contains("assert 'a'"), "{a}");
        let b = failure_source(dir.path(), "tests/test_a.py::TestB::test_x[param]").unwrap();
        assert!(!b.contains("assert 'a'"));
        assert!(
            b.lines().count() <= FAILURE_SOURCE_MAX_LINES + 1,
            "{}",
            b.lines().count()
        );
        assert!(failure_source(dir.path(), "../etc/passwd::test_x").is_none());
        assert!(failure_source(dir.path(), "/etc/passwd::test_x").is_none());
    }

    #[tokio::test]
    async fn t2c_the_send_back_carries_the_tests_name_source_and_output() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("tests")).unwrap();
        std::fs::write(
            root.join("tests/test_a.py"),
            "def test_conv():\n    assert conv(1) == 2\n",
        )
        .unwrap();
        std::fs::write(root.join("x1.sh"), "echo '3 passed'\nexit 0\n").unwrap();
        std::fs::write(root.join("touched.sh"), T2_TIP_REPORT).unwrap();
        let mut baseline = ok_record(&[]);
        baseline.command = "sh ./x1.sh".to_string();
        baseline.touched_file_tests = Some(t2_touched(&[]));
        let after = run_recorded_on_candidate(root, &baseline, 30).await;
        let text = newly_failing_send_back(&after).expect("a send-back text");
        assert!(text.contains("tests/test_a.py::test_conv"), "{text}");
        assert!(text.contains("`test_conv`"), "{text}");
        assert!(text.contains("assert conv(1) == 2"), "{text}");
        assert!(text.contains("E       assert 1 == 2"), "{text}");
        assert!(
            text.contains("given here; do not search the repository"),
            "{text}"
        );
        // No touched run, no text.
        assert!(newly_failing_send_back(&ok_record(&[])).is_none());
    }
    #[test]
    fn e4_fixture_and_helper_paths_are_not_tests() {
        for path in [
            "tests/roots/test-basic/conf.py",
            "tests/roots/test-x/test_example.py",
            "conf.py",
            "tests/conf.py",
            "tests/helpers.py",
            "tests/__init__.py",
            "testing/example_scripts/test_failure.py",
            "tests/data/test_input.py",
            "tests/functional/i/invalid.py",
        ] {
            assert!(!is_test_path(path), "{path}");
        }
        for path in [
            "tests/test_quickstart.py",
            "testing/test_capture.py",
            "tests/checkers/unittest_utils.py",
            "pkg/tests/utils_test.py",
            "test_data.py",
        ] {
            assert!(is_test_path(path), "{path}");
        }
    }

    #[test]
    fn e4_collection_requires_success_and_nonempty_runner_results() {
        let result = |exit, output: &str| RunResult {
            exit: Some(exit),
            output: output.into(),
            end: RunEnd::Exited,
        };
        assert!(!classify_collection(&result(0, "no tests collected")).ok);
        assert!(!classify_collection(&result(0, "PERMAGENT_COLLECTION=[]")).ok);
        let selected = "PERMAGENT_COLLECTION=[\"tests/test_x.py::test_x\"]";
        assert!(classify_collection(&result(0, selected)).ok);
        assert!(!classify_collection(&result(2, selected)).ok);
        assert!(
            !classify_collection(&RunResult {
                exit: None,
                output: selected.into(),
                end: RunEnd::TimedOut
            })
            .ok
        );
    }

    #[test]
    fn e4_python_commands_use_the_activated_interpreter() {
        let env = vec![("VIRTUAL_ENV".into(), "/tmp/my venv".into())];
        assert_eq!(
            bound_test_command("pytest -q tests/test_x.py", &env),
            "'/tmp/my venv/bin/python' -m pytest -q tests/test_x.py"
        );
        assert_eq!(
            bound_test_command("python tests/runtests.py utils", &env),
            "'/tmp/my venv/bin/python' tests/runtests.py utils"
        );
        assert!(collection_command("python -m pytest -q", &env)
            .unwrap()
            .contains("--collect-only"));
        assert!(collection_command("python tests/runtests.py utils", &env)
            .unwrap()
            .contains("DiscoverRunner.run_tests = collect"));
        assert_eq!(
            runner_of_label("python -m pytest -q".into()).0,
            RunnerKind::Pytest
        );
    }

    #[test]
    fn e4_collection_errors_cannot_be_classified_as_test_passes() {
        let run = RunResult {
            exit: Some(0),
            output: "ERROR collecting tests/test_x.py\n1 passed".into(),
            end: RunEnd::Exited,
        };
        assert_eq!(
            classify(&run, "pytest", Path::new("."), 30).0,
            BaselineStatus::Unverified
        );
        assert_eq!(
            audit_failure_class("environment: collection_empty", &[]),
            "no_tests_collected"
        );
        assert_eq!(
            audit_failure_class("environment: collection_failed: pkg_resources", &[]),
            "missing_pkg_resources"
        );
        assert_eq!(
            audit_failure_class("", &["t::x".into()]),
            "baseline_test_failures"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn e4_failed_collection_prevents_baseline_and_touched_execution() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        let python = bin.join("python");
        std::fs::write(&python, "#!/bin/sh\nif [ \"$1\" = -c ]; then echo 'collection broke'; exit 2; fi\ntouch ran-tests\necho '1 passed'\n").unwrap();
        std::fs::set_permissions(&python, std::fs::Permissions::from_mode(0o755)).unwrap();
        let env = vec![("VIRTUAL_ENV".into(), root.path().display().to_string())];
        let baseline = execute_baseline(
            "pytest -q",
            BaselineScope::Related,
            "pytest",
            "pytest",
            root.path(),
            &env,
            "tree",
            5,
        )
        .await;
        assert!(!baseline.is_ok());
        assert!(baseline.reason.contains("collection_failed"));
        let touched = run_touched_command("pytest -q", "pytest", root.path(), &env, 5).await;
        assert_eq!(touched.status, BaselineStatus::Unverified);
        assert!(!root.path().join("ran-tests").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn e4_successful_collection_runs_baseline_in_the_same_environment() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("bin")).unwrap();
        let python = root.path().join("bin/python");
        std::fs::write(&python, "#!/bin/sh\nif [ \"$1\" = -c ]; then echo 'PERMAGENT_COLLECTION=[\"tests/test_x.py::test_x\"]'; exit 0; fi\necho '1 passed'\n").unwrap();
        std::fs::set_permissions(&python, std::fs::Permissions::from_mode(0o755)).unwrap();
        let env = vec![("VIRTUAL_ENV".into(), root.path().display().to_string())];
        let (baseline, collection) = execute_baseline_with_collection(
            "pytest -q",
            BaselineScope::Related,
            "pytest",
            "pytest",
            root.path(),
            &env,
            "tree",
            5,
        )
        .await;
        assert!(baseline.is_ok());
        assert_eq!(baseline.passing_count, Some(1));
        assert_eq!(
            collection.unwrap().selected_tests,
            ["tests/test_x.py::test_x"]
        );
    }

    #[test]
    fn e4_touched_collection_failure_invalidates_the_parent_baseline() {
        let mut record = ok_record(&["old.py::test_x"]);
        let mut touched = t2_touched(&[]);
        touched.status = BaselineStatus::Unverified;
        touched.reason = "environment: collection_failed: missing plugin".into();
        merge_touched_before(&mut record, touched);
        assert!(!record.is_ok());
        assert!(record.failing_ids.is_empty());
        assert!(record.reason.contains("collection_failed"));
    }

    #[test]
    fn e5_audit_smoke_sample_is_deterministic_bounded_and_prefers_issue_modules() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("tests/forms_tests")).unwrap();
        let ids: Vec<String> = (0..30)
            .rev()
            .map(|n| format!("aaa.tests.Case.test_{n:02}"))
            .chain(["forms_tests.test_widgets.Case.test_issue".to_string()])
            .collect();
        let hint = vec!["django/forms/widgets.py".into()];
        let sample = audit_smoke_sample(dir.path(), RunnerKind::Runtests, &hint, &ids);
        assert_eq!(sample.len(), AUDIT_SMOKE_TESTS);
        assert_eq!(sample[0], "forms_tests.test_widgets.Case.test_issue");
        let mut reversed = ids.clone();
        reversed.reverse();
        assert_eq!(
            sample,
            audit_smoke_sample(dir.path(), RunnerKind::Runtests, &hint, &reversed)
        );
        let fallback = audit_smoke_sample(dir.path(), RunnerKind::Runtests, &[], &ids);
        assert_eq!(fallback[0], "aaa.tests.Case.test_00");
    }

    #[test]
    fn e5_django_audit_collects_without_touched_files_using_its_own_runner() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("tests")).unwrap();
        std::fs::write(dir.path().join("tests/runtests.py"), "").unwrap();
        let (command, kind) = audit_suite_command(dir.path(), &[]).unwrap();
        assert_eq!(kind, RunnerKind::Runtests);
        assert!(command.contains("tests/runtests.py --parallel 1 --noinput"));
        let collect = collection_command(command, &[]).unwrap();
        assert!(collect.contains("DiscoverRunner.run_tests = collect"));
        assert!(collect.contains("self.build_suite(test_labels, **kwargs)"));
        assert!(collect.contains("_FailedTest"));
        assert!(!collect.contains("pytest"));
    }

    #[test]
    fn e5_interpreter_gate_rejects_host_python_and_wrong_runtime() {
        let env = vec![("VIRTUAL_ENV".into(), "/tmp/prepared".into())];
        let probe = serde_json::json!({"executable": "/tmp/prepared/bin/python", "prefix": "/tmp/prepared", "version": "3.9.18"});
        assert!(audit_interpreter_ok(
            &probe,
            &env,
            Some("Python 3.9.18 (/bin/python3.9)")
        ));
        assert!(!audit_interpreter_ok(
            &probe,
            &env,
            Some("Python 3.10.1 (/bin/python3.10)")
        ));
        assert!(!audit_interpreter_ok(
            &probe,
            &[],
            Some("Python 3.9.18 (/bin/python3.9)")
        ));
        let mut host = probe;
        host["prefix"] = serde_json::json!("/usr/local");
        assert!(!audit_interpreter_ok(
            &host,
            &env,
            Some("Python 3.9.18 (/bin/python3.9)")
        ));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn e5_audit_collects_the_suite_but_executes_only_the_bounded_sample() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("pytest.ini"), "[pytest]\n").unwrap();
        std::fs::write(dir.path().join("setup.py"), "").unwrap();
        std::fs::create_dir(dir.path().join("bin")).unwrap();
        let ids: Vec<_> = (0..20)
            .map(|n| format!("tests/test_x.py::test_{n:02}"))
            .collect();
        let payload = serde_json::to_string(&ids).unwrap();
        let python = dir.path().join("bin/python");
        std::fs::write(&python, format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> calls\nif [ \"$1\" = -c ]; then echo 'PERMAGENT_COLLECTION={payload}'; exit 0; fi\nprintf '%s\\n' \"$*\" > smoke\necho '10 passed'\n"
        )).unwrap();
        std::fs::set_permissions(&python, std::fs::Permissions::from_mode(0o755)).unwrap();
        let env = vec![("VIRTUAL_ENV".into(), dir.path().display().to_string())];
        let (record, collection, sample) = audit_collection_and_smoke(dir.path(), &[], &env).await;
        assert!(record.is_ok(), "{}", record.reason);
        assert_eq!(collection.unwrap().selected_tests.len(), 20);
        assert_eq!(sample.len(), AUDIT_SMOKE_TESTS);
        let smoke = std::fs::read_to_string(dir.path().join("smoke")).unwrap();
        assert!(smoke.contains("test_09"));
        assert!(!smoke.contains("test_10"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn e5_audit_failed_whole_suite_collection_prevents_smoke() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("pytest.ini"), "[pytest]\n").unwrap();
        std::fs::write(dir.path().join("setup.py"), "").unwrap();
        std::fs::create_dir(dir.path().join("bin")).unwrap();
        let python = dir.path().join("bin/python");
        std::fs::write(
            &python,
            "#!/bin/sh\nif [ \"$1\" = -c ]; then echo 'import failed'; exit 2; fi\ntouch smoke\n",
        )
        .unwrap();
        std::fs::set_permissions(&python, std::fs::Permissions::from_mode(0o755)).unwrap();
        let env = vec![("VIRTUAL_ENV".into(), dir.path().display().to_string())];
        let (record, collection, sample) = audit_collection_and_smoke(dir.path(), &[], &env).await;
        assert!(!record.is_ok());
        assert!(!collection.unwrap().ok);
        assert!(sample.is_empty());
        assert!(!dir.path().join("smoke").exists());
    }

    #[test]
    fn e6_counts_strip_ansi_and_use_the_final_pytest_summary() {
        assert_eq!(
            outcome_counts("1 passed in 0.01s\n\x1b[32m10\x1b[0m passed in 1.2s"),
            (Some(10), Some(0))
        );
        assert_eq!(outcome_counts("10 failed in 0.5s"), (Some(0), Some(10)));
        assert_eq!(
            outcome_counts("8 passed, 1 failed, 1 error in 1.0s"),
            (Some(8), Some(2))
        );
        assert_eq!(outcome_counts("nothing ran"), (None, None));
    }

    #[test]
    fn e6_cargo_test_aggregates_targets_instead_of_zero_test_doc_summary() {
        let output = "     Running unittests src/lib.rs\n\
running 0 tests\n\
test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s\n\
     Running tests/baseline.rs\n\
running 1 test\n\
test marker_file_exists ... ok\n\
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s\n\
   Doc-tests summary_fixture\n\
running 0 tests\n\
test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s\n";
        assert_eq!(outcome_counts(output), (Some(1), Some(0)));

        let failed_target = "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s\n\
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s\n";
        assert_eq!(outcome_counts(failed_target), (Some(1), Some(1)));
    }

    #[test]
    fn e6_unittest_counts_include_failures_errors_and_nonpasses() {
        assert_eq!(
            outcome_counts("Ran 10 tests in 1.23s\n\nOK\n"),
            (Some(10), Some(0))
        );
        assert_eq!(
            outcome_counts("Ran 10 tests in 1.23s\n\nOK (skipped=2, expected failures=1)\n"),
            (Some(7), Some(0))
        );
        assert_eq!(outcome_counts("Ran 10 tests in 1.23s\n\nFAILED (failures=2, errors=1, skipped=1, unexpected successes=1)\n"), (Some(5), Some(4)));
        assert_eq!(
            outcome_counts("Ran 1 test in 0.01s\n\nOK"),
            (Some(1), Some(0))
        );
        assert_eq!(outcome_counts("Ran 10 tests in 1s"), (None, None));
    }

    #[test]
    fn e6_smoke_deprioritizes_benchmarks_without_changing_collection() {
        let root = tempfile::tempdir().unwrap();
        let mut ids: Vec<_> = (0..10)
            .map(|n| format!("tests/benchmark/test_speed.py::test_{n}"))
            .collect();
        ids.extend((0..10).map(|n| format!("tests/test_units.py::test_{n}")));
        let sample = audit_smoke_sample(root.path(), RunnerKind::Pytest, &[], &ids);
        assert_eq!(ids.len(), 20);
        assert_eq!(sample.len(), 10);
        assert!(sample
            .iter()
            .all(|id| id.starts_with("tests/test_units.py")));
        assert!(!expensive_smoke_id("tests/test_slowdown.py::test_x"));
    }

    #[test]
    fn e6_seed_failures_are_facts_and_collection_errors_remain_blockers() {
        assert_eq!(
            audit_failure_class("", &["tests/test_x.py::test_x".into()]),
            "baseline_test_failures"
        );
        assert_eq!(
            audit_failure_class("environment: collection_failed: DeprecationWarning", &[]),
            "collection_failed"
        );
        assert_eq!(
            audit_failure_class("environment: collection_timeout", &[]),
            "collection_timeout"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn e6_audit_preserves_completed_smoke_failure_output() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let script = root.path().join("runner");
        std::fs::write(&script, "#!/bin/sh\necho 'FAILED tests/test_x.py::test_x - external service unavailable'\necho '1 failed in 0.01s'\nexit 1\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let env = vec![(
            "PERMAGENT_AUDIT_LOG_DIR".into(),
            root.path().display().to_string(),
        )];
        let result = run_command(
            &shell_quote(&script.display().to_string()),
            root.path(),
            &env,
            5,
        )
        .await;
        assert_eq!(result.exit, Some(1));
        let log = std::fs::read_to_string(root.path().join("smoke.log")).unwrap();
        assert!(log.contains("external service unavailable"));
        assert_eq!(outcome_counts(&log), (Some(0), Some(1)));
    }

    #[test]
    fn e6_service_errors_are_not_proof_of_seed_code_defects() {
        assert!(smoke_service_failure(
            "E   ConnectionError: connection refused"
        ));
        assert!(smoke_service_failure(
            "socket.gaierror: name resolution failed"
        ));
        assert!(!smoke_service_failure(
            "AssertionError: expected 200, got 403"
        ));
        assert!(!smoke_service_failure(
            "AssertionError: symbolic result differed"
        ));
        assert_eq!(
            audit_failure_class(
                "external_service_failure: ConnectionError",
                &["t::x".into()]
            ),
            "external_service_failure"
        );
    }

    // --- H8: baseline coverage ------------------------------------------------

    fn h8_repo(dir: &Path, files: &[(&str, &str)]) {
        std::fs::create_dir_all(dir).unwrap();
        git(dir, &["init", "-q"]);
        git(dir, &["config", "user.email", "t@t.t"]);
        git(dir, &["config", "user.name", "t"]);
        for (path, text) in files {
            let file = dir.join(path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, text).unwrap();
        }
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-q", "-m", "seed"]);
    }

    #[test]
    fn h8_goal_identifiers_are_the_code_shaped_words_only() {
        let ids = goal_identifiers(
            "AuthenticationForm's username field doesn't set maxlength. \
             Calling Matrix.hstack(M1) or vstack(M2) with `zeros` and get_field \
             breaks; see __init__ and the GitHub forum. Also AuthenticationForm.",
        );
        assert_eq!(
            ids,
            vec![
                "AuthenticationForm",
                "hstack",
                "vstack",
                "zeros",
                "get_field",
                "GitHub"
            ]
        );
        // Prose alone has nothing to look up.
        assert!(goal_identifiers("The username field does not render anymore.").is_empty());
    }

    #[test]
    fn h8_goal_sources_are_where_the_symbols_are_defined_never_tests_or_docs() {
        let files: BTreeMap<&str, &str> = [
            (
                "pkg/matrices/common.py",
                "class MatrixCommon:\n    def hstack(cls):\n        pass\n    def vstack(cls):\n        pass\n",
            ),
            ("pkg/sparse.py", "def hstack(x):\n    return x\n"),
            ("pkg/uses.py", "y = hstack(1)\n"),
            ("pkg/tests/test_common.py", "def hstack():\n    pass\n"),
            ("doc/src/example.py", "def hstack():\n    pass\n"),
            ("README.md", "def hstack"),
        ]
        .into_iter()
        .collect();
        let tracked: Vec<String> = files.keys().map(|k| k.to_string()).collect();
        let ids = ["hstack".to_string(), "vstack".to_string()];
        let found = goal_source_files_in(&tracked, &ids, |p| files.get(p).map(|t| t.to_string()));
        assert_eq!(found, vec!["pkg/matrices/common.py", "pkg/sparse.py"]);
        assert!(goal_source_files_in(&tracked, &[], |_| None).is_empty());
    }

    /// Class 2: a Django-shaped `tests/runtests.py` repo whose goal names a
    /// class and no file: the label is the test module that calls it.
    #[tokio::test]
    async fn h8_runtests_labels_come_from_the_test_modules_calling_the_goal_symbols() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        h8_repo(
            &repo,
            &[
                ("setup.py", ""),
                ("tests/runtests.py", "print('runner')\n"),
                (
                    "django/contrib/auth/forms.py",
                    "class AuthenticationForm:\n    def __init__(self):\n        self.max_length = None\n",
                ),
                ("django/contrib/auth/__init__.py", ""),
                (
                    "tests/auth_tests/test_forms.py",
                    "from django.contrib.auth.forms import AuthenticationForm\n\n\n\
                     class AuthenticationFormTest:\n    def test_username_field_max_length(self):\n        \
                     form = AuthenticationForm()\n        assert form\n",
                ),
                (
                    "tests/auth_tests/test_views.py",
                    "class ViewTest:\n    def test_login(self):\n        assert True\n",
                ),
                ("tests/forms_tests/test_widgets.py", "def test_w():\n    pass\n"),
            ],
        );
        let goal = "AuthenticationForm's username field doesn't set maxlength HTML attribute.";
        // Before H8: no hint, no label, no baseline.
        let bare = plan(&repo, &[]).unwrap();
        assert_eq!(bare.kind, RunnerKind::Runtests);
        assert!(bare.command.is_empty());
        let planned = plan_with_goal(&repo, &[], goal).await.unwrap();
        assert_eq!(
            planned.command,
            "python tests/runtests.py 'auth_tests.test_forms'"
        );
        assert_eq!(planned.scope, BaselineScope::Related);
        // A goal symbol no test calls: the defining file's test package.
        let lonely = discovered_selection(
            &repo,
            RunnerKind::Runtests,
            &[],
            "PasswordResetTokenGenerator is wrong",
        );
        assert!(lonely.is_empty(), "{lonely:?}");
        std::fs::write(
            repo.join("django/contrib/auth/tokens.py"),
            "class PasswordResetTokenGenerator:\n    pass\n",
        )
        .unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "tokens"]);
        let by_package = discovered_selection(
            &repo,
            RunnerKind::Runtests,
            &[],
            "PasswordResetTokenGenerator is wrong",
        );
        assert_eq!(by_package, vec!["auth_tests"]);
        // Prose with no symbol still records no label (never the suite).
        let none = plan_with_goal(&repo, &[], "the login page is broken")
            .await
            .unwrap();
        assert!(none.command.is_empty());
    }

    /// Class 3: a large pytest suite is scoped to the files that call the
    /// goal's symbols (here `test_commonmatrix.py`, which is not named like
    /// `common.py`); a small one still runs whole.
    #[tokio::test]
    async fn h8_a_large_pytest_suite_is_scoped_to_the_goals_related_files() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let mut files: Vec<(String, String)> = vec![
            ("pytest.ini".into(), "[pytest]\n".into()),
            (
                "pkg/matrices/common.py".into(),
                "class MatrixCommon:\n    def hstack(cls, *args):\n        return args\n".into(),
            ),
            (
                "pkg/matrices/tests/test_commonmatrix.py".into(),
                "from pkg.matrices.common import MatrixCommon\n\n\n\
                 def test_hstack():\n    assert MatrixCommon.hstack(1)\n"
                    .into(),
            ),
        ];
        for i in 0..LARGE_SUITE_TEST_FILES {
            files.push((
                format!("pkg/other/tests/test_fill_{i}.py"),
                "def test_fill():\n    assert True\n".into(),
            ));
        }
        let refs: Vec<(&str, &str)> = files
            .iter()
            .map(|(a, b)| (a.as_str(), b.as_str()))
            .collect();
        h8_repo(&repo, &refs);
        let goal = "Behavior of Matrix hstack changed: Matrix.hstack(M1, M2).shape is wrong";
        let bare = plan(&repo, &[]).unwrap();
        assert_eq!(bare.kind, RunnerKind::Pytest);
        assert_eq!(bare.scope, BaselineScope::Suite);
        let planned = plan_with_goal(&repo, &[], goal).await.unwrap();
        assert_eq!(planned.scope, BaselineScope::Related, "{planned:?}");
        assert_eq!(
            planned.command,
            "pytest -q -p no:cacheprovider 'pkg/matrices/tests/test_commonmatrix.py'"
        );
        // The same plan in a small repo keeps the whole suite.
        assert!(!wants_discovery(&bare, || LARGE_SUITE_TEST_FILES - 1));
        assert!(wants_discovery(&bare, || LARGE_SUITE_TEST_FILES));
        // A goal with nothing to find keeps the suite.
        let prose = plan_with_goal(&repo, &[], "the shape is wrong")
            .await
            .unwrap();
        assert_eq!(prose.scope, BaselineScope::Suite);
    }

    #[test]
    fn h8_only_a_whole_suite_that_ran_out_of_time_is_retried_on_related_files() {
        let mut record =
            BaselineTests::unverified("timeout: the baseline run did not finish in 300s");
        record.scope = BaselineScope::Suite;
        assert!(suite_ran_out_of_time(&record));
        record.reason = "environment: collection_timeout".into();
        assert!(suite_ran_out_of_time(&record));
        record.reason = "environment: collection_failed: exit Some(2)".into();
        assert!(!suite_ran_out_of_time(&record));
        record.reason = "timeout: the baseline run did not finish in 300s".into();
        record.scope = BaselineScope::Related;
        assert!(!suite_ran_out_of_time(&record));
        let base = Plan {
            command: String::new(),
            scope: BaselineScope::NoScope,
            runner: "runtests".into(),
            program: "python".into(),
            kind: RunnerKind::Runtests,
            base: "python tests/runtests.py".into(),
        };
        let related = related_plan(&base, &["a.tests".to_string()]).unwrap();
        assert_eq!(related.command, "python tests/runtests.py 'a.tests'");
        assert_eq!(related.scope, BaselineScope::Related);
        assert!(related_plan(&base, &[]).is_none());
        let cargo = Plan {
            kind: RunnerKind::Cargo,
            ..base
        };
        assert!(related_plan(&cargo, &["x".to_string()]).is_none());
    }

    /// Class 1: the seed checkout imports a module the bootstrap generated
    /// (git-ignored, so `git worktree add` never brings it): the baseline is
    /// measured, not `unverified` on the missing module.
    #[tokio::test]
    async fn h8_the_seed_checkout_has_the_workers_generated_files() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join(".permagent-goal-worktrees").join("run1");
        h8_repo(
            &repo,
            &[
                (".gitignore", "gen/_version.py\n"),
                ("gen/__init__.py", "from ._version import version\n"),
                (
                    "Makefile",
                    "test:\n\t@test -f gen/_version.py && echo '1 passed' || \
                     (echo \"ModuleNotFoundError: No module named 'gen._version'\"; exit 1)\n",
                ),
            ],
        );
        let seed = git(&repo, &["rev-parse", "HEAD"]);
        // The bootstrap's setuptools_scm write in the worker's tree.
        std::fs::write(repo.join("gen/_version.py"), "version = '1.0'\n").unwrap();
        let tree = tree_hash(&repo);
        let record = baseline_for_dispatch(&repo, Some(&seed), &[], "", &tree, 60).await;
        assert_eq!(record.status, BaselineStatus::Verified, "{record:?}");
        assert_eq!(record.tree, TREE_DETACHED);
        assert!(record.failing_ids.is_empty());
        // The detached checkout is gone again and the worker's tree untouched.
        assert!(!tmp
            .path()
            .join(".permagent-goal-worktrees")
            .join(".baseline-run1")
            .exists());
        assert_eq!(tree_hash(&repo), tree);
    }

    // --- H5: JS/TS touched tests ---

    #[test]
    fn h5_runner_detection_prefers_vitest_then_jest_then_none() {
        let vitest_dep = r#"{"devDependencies": {"vitest": "^2.0.0", "jest": "^29"}}"#;
        assert_eq!(js_runner_of_package(vitest_dep), Some(JsRunner::Vitest));
        let vitest_script = r#"{"scripts": {"test": "vitest run"}}"#;
        assert_eq!(js_runner_of_package(vitest_script), Some(JsRunner::Vitest));
        let jest = r#"{"dependencies": {"jest": "29"}, "scripts": {"test": "jest"}}"#;
        assert_eq!(js_runner_of_package(jest), Some(JsRunner::Jest));
        let mocha = r#"{"devDependencies": {"mocha": "10"}, "scripts": {"test": "mocha"}}"#;
        assert_eq!(js_runner_of_package(mocha), None);
        assert_eq!(js_runner_of_package("not json"), None);

        let dir = tempfile::tempdir().unwrap();
        // No package.json: not a JS repository, nothing to say.
        assert!(detect_js_runner(dir.path()).is_none());
        std::fs::write(dir.path().join("package.json"), mocha).unwrap();
        let none = detect_js_runner(dir.path()).unwrap().unwrap_err();
        assert!(none.starts_with(REASON_NO_JS_RUNNER), "{none}");
        assert!(none.contains("no supported JS runner"), "{none}");
        // Declared but not installed: never installed here.
        std::fs::write(dir.path().join("package.json"), vitest_dep).unwrap();
        let missing = detect_js_runner(dir.path()).unwrap().unwrap_err();
        assert!(missing.starts_with(REASON_NO_JS_RUNNER), "{missing}");
        assert!(missing.contains("node_modules/.bin/vitest"), "{missing}");
        std::fs::create_dir_all(dir.path().join("node_modules/.bin")).unwrap();
        std::fs::write(dir.path().join("node_modules/.bin/vitest"), "").unwrap();
        let (runner, bin) = detect_js_runner(dir.path()).unwrap().unwrap();
        assert_eq!(runner, JsRunner::Vitest);
        assert!(bin.ends_with("node_modules/.bin/vitest"));
    }

    #[test]
    fn h5_selection_takes_touched_tests_and_the_siblings_of_touched_sources() {
        let tree: Vec<String> = [
            "src/pages/homepage.jsx",
            "src/pages/homepageParity.test.jsx",
            "src/pages/homepage.spec.tsx",
            "src/pages/__tests__/homepage.js",
            "src/pages/about.test.jsx",
            "src/pages/edited.test.js",
            "src/util/__tests__/fmt.test.ts",
            "node_modules/x/homepage.test.js",
            "tests/test_py.py",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let changed: Vec<String> = [
            "src/pages/edited.test.js",
            "src/pages/deleted.test.js",
            "src/pages/homepage.jsx",
            "README.md",
            "tests/test_py.py",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let (files, total) = js_selection(&changed, &tree);
        assert_eq!(
            files,
            vec![
                "src/pages/edited.test.js",
                "src/pages/__tests__/homepage.js",
                "src/pages/homepage.spec.tsx",
                "src/pages/homepageParity.test.jsx",
            ]
        );
        assert_eq!(total, 4);
        assert!(is_js_test_file("src/util/__tests__/fmt.test.ts"));
        assert!(!is_js_test_file("node_modules/x/homepage.test.js"));
        assert!(!is_js_test_file("src/pages/homepage.jsx"));

        // Capped, and the total says by how much.
        let many: Vec<String> = (0..20).map(|i| format!("src/t{i:02}.test.ts")).collect();
        let (capped, total) = js_selection(&many, &many);
        assert_eq!(capped.len(), JS_TOUCHED_MAX_FILES);
        assert_eq!(total, 20);
    }

    #[test]
    fn js_selection_finds_monorepo_package_test_and_src_mirror_layouts() {
        let tree: Vec<String> = [
            "packages/core/src/services/orders.ts",
            "packages/core/test/orders.test.ts",
            "packages/core/test/unrelated.test.ts",
            "src/lib/care.ts",
            "src/__tests__/lib/care.test.ts",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let changed = vec![
            "packages/core/src/services/orders.ts".to_string(),
            "src/lib/care.ts".to_string(),
        ];
        let (files, total) = js_selection(&changed, &tree);
        assert_eq!(
            files,
            vec![
                "packages/core/test/orders.test.ts",
                "src/__tests__/lib/care.test.ts",
            ]
        );
        assert_eq!(total, 2);
    }

    const H5_VITEST_REPORT: &str = r#"{
      "numTotalTests": 4, "numFailedTests": 2, "numPassedTests": 2, "success": false,
      "testResults": [
        {"name": "/work/repo/src/pages/homepageParity.test.jsx", "status": "failed", "message": "",
         "assertionResults": [
           {"ancestorTitles": ["Homepage parity"], "fullName": "Homepage parity renders three intent cards",
            "title": "renders three intent cards", "status": "failed",
            "failureMessages": ["AssertionError: expected [ 1, 2, 3, 4 ] to have a length of 3 but got 4"]},
           {"ancestorTitles": ["Homepage parity"], "fullName": "Homepage parity has a hero",
            "title": "has a hero", "status": "passed", "failureMessages": []}
         ]},
        {"name": "/private/work/repo/src/broken.test.js", "status": "failed",
         "message": "SyntaxError: Unexpected token", "assertionResults": []},
        {"name": "/work/repo/src/ok.test.js", "status": "passed", "message": "",
         "assertionResults": [
           {"ancestorTitles": [], "fullName": "adds", "title": "adds", "status": "passed", "failureMessages": []},
           {"ancestorTitles": [], "fullName": "later", "title": "later", "status": "skipped", "failureMessages": []}
         ]}
      ]}"#;

    const H5_JEST_REPORT: &str = r#"{
      "numFailedTests": 1, "numTotalTests": 2, "success": false,
      "testResults": [
        {"name": "/work/repo/src/sum.test.js", "status": "failed", "message": "● sum › adds",
         "assertionResults": [
           {"ancestorTitles": ["sum", "positive"], "fullName": "sum positive adds", "title": "adds",
            "status": "failed", "failureMessages": ["Error: expect(received).toBe(expected)\n\nExpected: 3\nReceived: 4"]},
           {"ancestorTitles": ["sum"], "fullName": "sum zero", "title": "zero",
            "status": "passed", "failureMessages": []}
         ]}
      ]}"#;

    #[test]
    fn h5_parses_vitest_and_jest_json_reports() {
        let roots = vec!["/work/repo".to_string(), "/private/work/repo/".to_string()];
        let vitest = parse_js_report(H5_VITEST_REPORT, &roots).unwrap();
        assert_eq!(
            vitest.failing,
            vec![
                "src/broken.test.js > (the test file failed to run)",
                "src/pages/homepageParity.test.jsx > Homepage parity > renders three intent cards",
            ]
        );
        assert_eq!(vitest.total, 4);
        assert!(vitest.outputs
            ["src/pages/homepageParity.test.jsx > Homepage parity > renders three intent cards"]
            .contains("got 4"));
        assert!(
            vitest.outputs["src/broken.test.js > (the test file failed to run)"]
                .contains("SyntaxError")
        );

        let jest = parse_js_report(H5_JEST_REPORT, &roots).unwrap();
        assert_eq!(
            jest.failing,
            vec!["src/sum.test.js > sum > positive > adds"]
        );
        assert_eq!(jest.total, 2);
        assert!(jest.outputs["src/sum.test.js > sum > positive > adds"].contains("Received: 4"));

        assert!(parse_js_report("{}", &roots).is_err());
        assert!(parse_js_report("garbage", &roots).is_err());
    }

    fn h5_run(end: RunEnd, exit: Option<i32>) -> RunResult {
        RunResult {
            exit,
            output: "some output".into(),
            end,
        }
    }

    #[test]
    fn h5_timeouts_crashes_and_missing_reports_are_environment_outcomes() {
        let roots = vec!["/work/repo".to_string()];
        let v = JsRunner::Vitest;
        let (status, reason, _) = classify_js(v, &h5_run(RunEnd::TimedOut, None), None, &roots, 9);
        assert_eq!(status, BaselineStatus::Unverified);
        assert!(reason.starts_with("timeout:"), "{reason}");
        let (status, reason, _) = classify_js(
            v,
            &h5_run(RunEnd::SpawnError("no such file".into()), None),
            None,
            &roots,
            9,
        );
        assert_eq!(status, BaselineStatus::Unverified);
        assert!(reason.starts_with("runner_unavailable:"), "{reason}");
        let (status, reason, _) = classify_js(v, &h5_run(RunEnd::Exited, Some(1)), None, &roots, 9);
        assert_eq!(status, BaselineStatus::Unverified);
        assert!(reason.contains("no JSON report"), "{reason}");
        // Exit 1 and a report with no failing test: something else went wrong.
        let clean = r#"{"testResults": [{"name": "/work/repo/a.test.js", "status": "passed",
            "assertionResults": [{"title": "x", "status": "passed"}]}]}"#;
        let (status, _, _) =
            classify_js(v, &h5_run(RunEnd::Exited, Some(1)), Some(clean), &roots, 9);
        assert_eq!(status, BaselineStatus::Unverified);
        let (status, _, report) =
            classify_js(v, &h5_run(RunEnd::Exited, Some(0)), Some(clean), &roots, 9);
        assert_eq!(status, BaselineStatus::Verified);
        assert!(report.failing.is_empty());
        let (status, _, report) = classify_js(
            v,
            &h5_run(RunEnd::Exited, Some(1)),
            Some(H5_VITEST_REPORT),
            &roots,
            9,
        );
        assert_eq!(status, BaselineStatus::Verified);
        assert_eq!(report.failing.len(), 2);
    }

    fn h5_js(before: &[&str], after: Option<&[&str]>) -> TouchedFileTests {
        let mut js = TouchedFileTests::unverified(vec!["src/a.test.js".into()], String::new());
        js.runner = "vitest".into();
        js.command = "vitest run".into();
        js.status = BaselineStatus::Verified;
        js.failing_ids_before = before.iter().map(|s| s.to_string()).collect();
        js.failing_ids_after = after.map(|a| a.iter().map(|s| s.to_string()).collect());
        js.status_after = Some(if after.is_some() {
            BaselineStatus::Verified
        } else {
            BaselineStatus::Unverified
        });
        js
    }

    #[test]
    fn h5_only_tests_not_failing_on_the_base_are_regressions() {
        let js = h5_js(
            &["src/a.test.js > old"],
            Some(
                &[
                    "src/a.test.js > old",
                    "src/a.test.js > new",
                    "src/n.test.js > t",
                ][..],
            ),
        );
        let newly = js.newly_failing();
        assert!(newly.comparable);
        assert_eq!(newly.new, vec!["src/a.test.js > new", "src/n.test.js > t"]);
        assert_eq!(newly.pre_existing, vec!["src/a.test.js > old"]);
    }

    #[test]
    fn h5_fold_puts_js_regressions_into_the_filter_evidence() {
        // X1 unverified (the JS repo's `npm test` said nothing usable): a JS
        // regression is conclusive on its own.
        let mut x1 = BaselineTests::unverified("runner_failed: no failing test named");
        x1.runner = "node".into();
        let js = h5_js(
            &["src/a.test.js > old"],
            Some(&["src/a.test.js > old", "src/a.test.js > new"][..]),
        );
        let (base, after) = fold_js_touched(Some(x1), None, js);
        let (base, after) = (base.unwrap(), after.unwrap());
        assert!(base.is_ok() && after.is_ok());
        let newly = newly_failing(&base, &after.failing_ids);
        assert_eq!(newly.new, vec!["src/a.test.js > new"]);
        assert_eq!(after.touched_file_tests.unwrap().runner, "vitest");

        // Clean, with nothing else measured: the JS check stands in.
        let js = h5_js(&[], Some(&[][..]));
        let (base, after) = fold_js_touched(None, None, js);
        assert!(base.unwrap().is_ok());
        assert!(after.unwrap().failing_ids.is_empty());

        // Clean, but X1 is another runner's and unmeasured: unchanged.
        let mut py = BaselineTests::unverified("environment: import failed");
        py.runner = "pytest".into();
        let (base, after) = fold_js_touched(Some(py), None, h5_js(&[], Some(&[][..])));
        assert!(!base.unwrap().is_ok());
        assert!(after.is_none());

        // X1 measured on both sides: the JS ids join each side, and only the
        // new one is newly failing.
        let x1 = ok_record(&["t.py::pre"]);
        let mut cand = ok_record(&["t.py::pre"]);
        cand.tree_hash = "tip".into();
        let js = h5_js(
            &["src/a.test.js > old"],
            Some(&["src/a.test.js > old", "src/a.test.js > new"][..]),
        );
        let (base, after) = fold_js_touched(Some(x1), Some(cand), js);
        let (base, after) = (base.unwrap(), after.unwrap());
        assert!(base
            .failing_ids
            .contains(&"src/a.test.js > old".to_string()));
        let newly = newly_failing(&base, &after.failing_ids);
        assert_eq!(newly.new, vec!["src/a.test.js > new"]);
        assert_eq!(newly.pre_existing.len(), 2);
    }

    #[test]
    fn h5_fold_never_turns_an_unfinished_or_unsupported_check_into_a_pass() {
        // A timeout on the candidate: X1's pass is not a pass any more.
        let mut js = h5_js(&[], None);
        js.status = BaselineStatus::Unverified;
        js.reason = "not compared: the candidate run did not finish: timeout: 9s".into();
        js.reason_after = "timeout: the vitest run did not finish in 9s".into();
        let (base, after) = fold_js_touched(Some(ok_record(&[])), Some(ok_record(&[])), js.clone());
        assert!(base.unwrap().is_ok());
        let after = after.unwrap();
        assert!(!after.is_ok());
        assert!(after.reason.contains("timeout"), "{}", after.reason);
        // ... unless X1 already found a newly failing test.
        let (_, after) =
            fold_js_touched(Some(ok_record(&[])), Some(ok_record(&["t.py::broke"])), js);
        assert!(after.unwrap().is_ok());
        // No supported runner: the evidence is left as it was.
        let none = TouchedFileTests::unverified(
            vec!["src/a.test.js".into()],
            format!("{REASON_NO_JS_RUNNER}: package.json names neither vitest nor jest"),
        );
        let (base, after) = fold_js_touched(None, None, none.clone());
        assert!(base.is_none() && after.is_none());
        let (_, after) = fold_js_touched(Some(ok_record(&[])), Some(ok_record(&[])), none);
        let after = after.unwrap();
        assert!(after.is_ok());
        assert!(after.touched_file_tests.is_some());
    }

    #[test]
    fn h5_send_back_quotes_the_js_test_and_its_assertion() {
        let text = "import { it, expect } from 'vitest'\n\
describe('Homepage parity', () => {\n\
  it('renders three intent cards', () => {\n\
    const cards = render()\n\
    expect(cards).toHaveLength(3)\n\
  })\n\
  it('has a hero', () => {})\n\
})\n";
        let source = js_test_source(text, "renders three intent cards", 40).unwrap();
        assert!(source.contains("toHaveLength(3)"));
        assert!(!source.contains("has a hero"));
        let mut js = h5_js(
            &[],
            Some(&["src/h.test.jsx > Homepage parity > renders three intent cards"][..]),
        );
        js.failures = vec![FailureContext {
            id: "src/h.test.jsx > Homepage parity > renders three intent cards".into(),
            name: "renders three intent cards".into(),
            source,
            output: "expected 4 to be 3".into(),
        }];
        let mut record = ok_record(&[]);
        record.touched_file_tests = Some(js);
        let back = newly_failing_send_back(&record).unwrap();
        assert!(back.contains("did not fail on the base"));
        assert!(back.contains("expected 4 to be 3"));
        assert!(!back.contains("do not edit them"));
    }

    /// A stand-in vitest: a test file passes when its `EXPECT=n` equals the
    /// `COUNT=n` in `src/home.jsx`. Writes the jest-shaped JSON report.
    const H5_FAKE_VITEST: &str = r#"#!/bin/sh
out=""
files=""
for a in "$@"; do
  case "$a" in
    --outputFile=*) out="${a#--outputFile=}" ;;
    run|--reporter=json) ;;
    *) files="$files $a" ;;
  esac
done
here="$(pwd -P)"
count="$(sed -n 's/.*COUNT=\([0-9]*\).*/\1/p' src/home.jsx)"
sep=""
failed=0
printf '{"testResults": [' > "$out"
for f in $files; do
  exp="$(sed -n 's/.*EXPECT=\([0-9]*\).*/\1/p' "$f")"
  if [ "$exp" = "$count" ]; then st=passed; else st=failed; failed=1; fi
  printf '%s{"name": "%s/%s", "status": "%s", "assertionResults": [{"ancestorTitles": ["home"], "title": "count", "status": "%s", "failureMessages": ["expected %s got %s"]}]}' "$sep" "$here" "$f" "$st" "$st" "$exp" "$count" >> "$out"
  sep=","
done
printf ']}' >> "$out"
exit $failed
"#;

    #[tokio::test]
    async fn h5_candidate_regressions_are_measured_against_the_base_commit() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        git(&repo, &["init", "-q"]);
        git(&repo, &["config", "user.email", "t@t.t"]);
        git(&repo, &["config", "user.name", "t"]);
        std::fs::write(repo.join(".gitignore"), "node_modules/\n").unwrap();
        std::fs::write(
            repo.join("package.json"),
            r#"{"scripts": {"test": "vitest run"}}"#,
        )
        .unwrap();
        std::fs::write(repo.join("src/home.jsx"), "// COUNT=3\n").unwrap();
        std::fs::write(repo.join("src/home.test.jsx"), "// EXPECT=3\n").unwrap();
        // Fails on the base too: pre-existing, not a regression.
        std::fs::write(repo.join("src/homeLegacy.test.jsx"), "// EXPECT=9\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "base"]);
        let base = git(&repo, &["rev-parse", "HEAD"]);
        // The candidate changes the count, edits the test without fixing it,
        // and adds a new failing test file.
        std::fs::write(repo.join("src/home.jsx"), "// COUNT=4\n").unwrap();
        std::fs::write(repo.join("src/home.test.jsx"), "// edited\n// EXPECT=3\n").unwrap();
        std::fs::write(repo.join("src/new.test.jsx"), "// EXPECT=5\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "candidate"]);
        let bin = repo.join("node_modules/.bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("vitest"), H5_FAKE_VITEST).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(bin.join("vitest"), std::fs::Permissions::from_mode(0o755))
                .unwrap();
        }
        let changed: Vec<String> = ["src/home.jsx", "src/home.test.jsx", "src/new.test.jsx"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let js = js_touched_with_deadline(&repo, &base, &changed, 60, None)
            .await
            .expect("a JS repository with selected tests");
        assert_eq!(js.runner, "vitest");
        assert_eq!(js.status, BaselineStatus::Verified, "{}", js.reason);
        assert_eq!(
            js.status_after,
            Some(BaselineStatus::Verified),
            "{}",
            js.reason_after
        );
        assert_eq!(
            js.failing_ids_before,
            vec!["src/homeLegacy.test.jsx > home > count"]
        );
        let newly = js.newly_failing();
        assert_eq!(
            newly.new,
            vec![
                "src/home.test.jsx > home > count",
                "src/new.test.jsx > home > count"
            ]
        );
        assert_eq!(
            newly.pre_existing,
            vec!["src/homeLegacy.test.jsx > home > count"]
        );
        assert_eq!(js.failures.len(), 2);
        assert!(js.failures[0].output.contains("expected 3 got 4"));
        // The base checkout is gone and the shared node_modules survived it.
        assert!(bin.join("vitest").is_file());
        assert!(!git(&repo, &["worktree", "list"]).contains("permagent-js-touched-"));

        // Through the fold, with nothing else measured: the filter's evidence.
        let (b, a) = fold_js_touched(None, None, js);
        let after = a.unwrap();
        assert_eq!(newly_failing(&b.unwrap(), &after.failing_ids).new.len(), 2);

        // A fixed candidate: nothing fails, the base is not even run.
        std::fs::write(repo.join("src/home.test.jsx"), "// EXPECT=4\n").unwrap();
        std::fs::write(repo.join("src/new.test.jsx"), "// EXPECT=4\n").unwrap();
        std::fs::write(repo.join("src/homeLegacy.test.jsx"), "// EXPECT=4\n").unwrap();
        let js = js_touched_with_deadline(&repo, &base, &changed, 60, None)
            .await
            .unwrap();
        assert!(js.newly_failing().comparable);
        assert!(js.newly_failing().new.is_empty());
        assert!(js.reason.starts_with("base not run"), "{}", js.reason);
    }

    /// Step 2b: the checks an UNCERTAIN reviewer asked for run on a throwaway
    /// checkout of the exact candidate commit (not the worker's dirty tree),
    /// what they write stays there, a refused check never runs, the exit code
    /// is reported as it is, and nothing runs once the review time is spent.
    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn step2b_review_evidence_runs_on_a_throwaway_checkout_of_the_candidate() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        git(&repo, &["config", "user.email", "t@t.t"]);
        git(&repo, &["config", "user.name", "t"]);
        std::fs::write(repo.join("value.txt"), "SEED\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "seed"]);
        std::fs::write(repo.join("value.txt"), "CANDIDATE\n").unwrap();
        git(&repo, &["commit", "-q", "-am", "candidate"]);
        let head = git(&repo, &["rev-parse", "HEAD"]);
        // The worker's tree moved on after the reviewed commit.
        std::fs::write(repo.join("value.txt"), "DIRTY\n").unwrap();
        let ask = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
            pairs
                .iter()
                .map(|(w, c)| (w.to_string(), c.to_string()))
                .collect()
        };
        let later = Instant::now() + Duration::from_secs(60);
        let runs = run_review_evidence(
            &repo,
            &head,
            &ask(&[
                ("the candidate's value", "cat value.txt"),
                (
                    "a write stays in the copy",
                    "echo made > created.txt && cat created.txt",
                ),
                ("the upstream fix", "curl -sSL https://example.com/fix.diff"),
                ("a fourth check is dropped", "true"),
            ]),
            later,
        )
        .await;
        assert_eq!(runs.len(), REVIEW_EVIDENCE_MAX_CHECKS);
        assert_eq!(runs[0].outcome, "exit 0", "{runs:?}");
        assert_eq!(runs[0].output, "CANDIDATE");
        assert!(runs[0].ran());
        assert_eq!(runs[1].outcome, "exit 0", "{runs:?}");
        assert_eq!(runs[1].output, "made");
        assert!(!repo.join("created.txt").exists());
        assert!(runs[2].outcome.starts_with("refused:"), "{runs:?}");
        assert!(runs[2].outcome.contains("curl"));
        assert!(runs[2].output.is_empty());
        assert_eq!(
            std::fs::read_to_string(repo.join("value.txt")).unwrap(),
            "DIRTY\n"
        );
        assert!(!git(&repo, &["worktree", "list"]).contains("permagent-review-evidence-"));
        let failed =
            run_review_evidence(&repo, &head, &ask(&[("it fails", "exit 3")]), later).await;
        assert_eq!(failed[0].outcome, "exit 3");
        let late =
            run_review_evidence(&repo, &head, &ask(&[("too late", "true")]), Instant::now()).await;
        assert_eq!(late[0].outcome, "not run: no review time was left");
        let text = render_review_evidence(&runs);
        assert!(text.contains("CHECK 1: the candidate's value\n$ cat value.txt\nRESULT: exit 0"));
        assert!(text.contains("OUTPUT:\nCANDIDATE"));
        assert!(text.contains("RESULT: refused:"));
    }

    #[tokio::test]
    async fn h5_a_hanging_runner_is_a_timeout_not_a_pass() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(repo.join("node_modules/.bin")).unwrap();
        git(&repo, &["init", "-q"]);
        git(&repo, &["config", "user.email", "t@t.t"]);
        git(&repo, &["config", "user.name", "t"]);
        std::fs::write(repo.join(".gitignore"), "node_modules/\n").unwrap();
        std::fs::write(
            repo.join("package.json"),
            r#"{"devDependencies": {"jest": "29"}}"#,
        )
        .unwrap();
        std::fs::write(repo.join("a.test.js"), "x\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "base"]);
        let base = git(&repo, &["rev-parse", "HEAD"]);
        let bin = repo.join("node_modules/.bin/jest");
        std::fs::write(&bin, "#!/bin/sh\nsleep 30\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let started = Instant::now();
        let js = js_touched_with_deadline(&repo, &base, &["a.test.js".to_string()], 1, None)
            .await
            .unwrap();
        assert!(started.elapsed() < Duration::from_secs(20));
        assert_eq!(js.runner, "jest");
        assert_eq!(js.status_after, Some(BaselineStatus::Unverified));
        assert!(
            js.reason_after.starts_with("timeout:"),
            "{}",
            js.reason_after
        );
        assert!(!js.newly_failing().comparable);
    }

    /// The real vitest, when this machine has one. Set
    /// `PERMAGENT_TEST_VITEST_NODE_MODULES` to a `node_modules` directory that
    /// holds vitest; nothing is downloaded, and without it the test skips.
    #[tokio::test]
    async fn h5_real_vitest_fixture_when_available() {
        let Some(modules) = std::env::var_os("PERMAGENT_TEST_VITEST_NODE_MODULES")
            .map(PathBuf::from)
            .filter(|p| p.join(".bin/vitest").is_file())
        else {
            eprintln!(
                "skipped: PERMAGENT_TEST_VITEST_NODE_MODULES names no node_modules with vitest"
            );
            return;
        };
        let node_ok = std::process::Command::new("node")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success());
        if !node_ok {
            eprintln!("skipped: node is not on PATH");
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        git(&repo, &["init", "-q"]);
        git(&repo, &["config", "user.email", "t@t.t"]);
        git(&repo, &["config", "user.name", "t"]);
        std::fs::write(repo.join(".gitignore"), "node_modules/\n").unwrap();
        std::fs::write(
            repo.join("package.json"),
            r#"{"type": "module", "devDependencies": {"vitest": "*"}}"#,
        )
        .unwrap();
        std::fs::write(repo.join("vitest.config.mjs"), "export default {};\n").unwrap();
        std::fs::write(
            repo.join("src/cards.js"),
            "export const cards = () => [1, 2, 3];\n",
        )
        .unwrap();
        std::fs::write(
            repo.join("src/cards.test.js"),
            "import { it, expect } from 'vitest';\nimport { cards } from './cards.js';\n\
             it('has three cards', () => {\n  expect(cards()).toHaveLength(3);\n});\n",
        )
        .unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "base"]);
        let base = git(&repo, &["rev-parse", "HEAD"]);
        std::fs::write(
            repo.join("src/cards.js"),
            "export const cards = () => [1, 2, 3, 4];\n",
        )
        .unwrap();
        git(&repo, &["commit", "-qam", "candidate"]);
        link_dir(&modules, &repo.join("node_modules"));
        let js = js_touched_with_deadline(&repo, &base, &["src/cards.js".to_string()], 120, None)
            .await
            .unwrap();
        assert_eq!(
            js.status_after,
            Some(BaselineStatus::Verified),
            "{}",
            js.reason_after
        );
        assert_eq!(js.status, BaselineStatus::Verified, "{}", js.reason);
        assert_eq!(
            js.newly_failing().new,
            vec!["src/cards.test.js > has three cards"]
        );
        assert!(js.failures[0].source.contains("toHaveLength(3)"));
    }
}
