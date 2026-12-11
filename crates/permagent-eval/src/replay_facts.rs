//! X2b: the facts a kept run did not log, computed offline on its workspace
//! for `swe-replay --offline-facts`.
//!
//! For each candidate tip of a kept run this computes, on trees exported from
//! the workspace's git repository (the workspace itself is never touched):
//!
//! - the baseline: the failing test ids of the related tests on the seed tree,
//!   and the same tests on the tip; ids failing on the tip but not on the seed
//!   are the newly failing ones. Runner output that cannot be read, a timeout or
//!   a missing runner make the fact `unverified`, never a failure.
//! - the issue reproducer: the first runnable snippet of the issue text, run
//!   on the seed tree and on the tip and compared the way the harness's own
//!   reproducer comparison does (same output = unchanged = the change does not
//!   touch what the issue shows).
//!
//! Results are cached beside the run (`<run>/replay-facts.json`) so a second
//! replay runs nothing. Baselines are keyed by seed and test scope; tip test
//! results are reusable only for the same seed, tip and test scope.
//!
//! Everything that executes goes through [`CommandRunner`], so the logic is
//! tested with a scripted runner. This module is a pure mirror of the
//! harness's baseline and reproducer machinery (`developer/verify.rs`,
//! `developer/issue_observable.rs`): the eval crate cannot depend on the
//! harness crate (the dependency runs the other way), so the parts of those
//! that matter here are restated and tested below.

use anyhow::{Context, Result};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use crate::acceptance::{is_test_path, newly_failing};
use crate::rejudge::RunDirRef;
use crate::replay::{find_cards_db, load_goal_metas, TaskEvidence};

/// The cache file, beside the kept run's directory contents.
pub const FACTS_FILE: &str = "replay-facts.json";
/// Bump when the cached shape or the meaning of a fact changes.
/// 2: in [`judge_reproducer`] a tip run that fails is never `differs`. A snippet
/// that fails on both sides with different failure text is `unchanged`
/// ([`STILL_FAILS_DIFFERENTLY_WHY`]). A snippet that completes at the seed and
/// fails with the change is `not_run` when an environment error ends the tip
/// output, `unchanged` with [`STILL_FAILS_DIFFERENTLY_WHY`] when the seed output
/// carried a failure signal, and otherwise `unchanged` with
/// [`COMPLETES_AT_SEED_FAILS_WITH_CHANGE_WHY`] (read as validated by
/// [`ReproducerFact::unchanged_is_validated`]).
/// Version 3 adds qualified test-module discovery and scopes tip test cache entries.
/// Version 4 uses Python method context when discovering touched test files.
pub const FACTS_VERSION: u32 = 4;
/// Why a snippet that failed at the seed and still fails with the change, with
/// different failure output, is judged `unchanged`. Shared verbatim by the
/// harness's `judge_reproducer_runs`.
pub const STILL_FAILS_DIFFERENTLY_WHY: &str =
    "the issue's snippet still fails with the change; only its failure output differs from the seed's";
/// Why a snippet that completes cleanly at the seed but fails with the change is
/// judged `unchanged`, a validated failure. Shared verbatim by the harness's
/// `judge_reproducer_runs` and `judge_runner_reproducer_runs`.
pub const COMPLETES_AT_SEED_FAILS_WITH_CHANGE_WHY: &str =
    "the issue's snippet completes at the seed but fails with the change";
/// Wall-clock budget for one related-test run.
pub const TEST_RUN_TIMEOUT_SECS: u64 = 300;
/// Wall-clock budget for one reproducer run.
pub const REPRODUCER_TIMEOUT_SECS: u64 = 90;
/// Most related test files one baseline run covers.
pub const MAX_SCOPE_FILES: usize = 6;
/// Longest output kept per run in the cache.
pub const OUTPUT_KEEP_CHARS: usize = 400;
/// The interpreter snippets and Python test runners use.
pub const PYTHON_PROGRAM: &str = "python3";

// ---------------------------------------------------------------------------
// Running commands
// ---------------------------------------------------------------------------

/// What one command produced.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommandOutput {
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    /// stdout then stderr.
    pub output: String,
    pub spawn_error: Option<String>,
}

/// Runs a shell command in a directory. Injected so the decision logic never
/// starts a process in its tests.
pub trait CommandRunner {
    fn run(&self, dir: &Path, command: &str, timeout: Duration) -> CommandOutput;
}

/// Runs commands with `sh -c`, the tree on `PYTHONPATH`.
#[derive(Debug, Clone, Copy, Default)]
pub struct ShellRunner;

impl CommandRunner for ShellRunner {
    fn run(&self, dir: &Path, command: &str, timeout: Duration) -> CommandOutput {
        let pythonpath = format!("{}:{}", dir.display(), dir.join("src").display());
        let mut child = match Command::new("sh")
            .arg("-c")
            .arg(command)
            .current_dir(dir)
            .env("PYTHONPATH", pythonpath)
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
        {
            Ok(child) => child,
            Err(e) => {
                return CommandOutput {
                    spawn_error: Some(e.to_string()),
                    ..CommandOutput::default()
                }
            }
        };
        let drain = |stream: Option<Box<dyn Read + Send>>| {
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                if let Some(mut s) = stream {
                    let _ = s.read_to_end(&mut buf);
                }
                buf
            })
        };
        let out = drain(
            child
                .stdout
                .take()
                .map(|s| Box::new(s) as Box<dyn Read + Send>),
        );
        let err = drain(
            child
                .stderr
                .take()
                .map(|s| Box::new(s) as Box<dyn Read + Send>),
        );
        let started = Instant::now();
        let (mut exit_code, mut timed_out) = (None, false);
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    exit_code = status.code();
                    break;
                }
                Ok(None) if started.elapsed() > timeout => {
                    timed_out = true;
                    // The shell's own children hold the output pipes open.
                    let _ = Command::new("pkill")
                        .args(["-9", "-P", &child.id().to_string()])
                        .status();
                    let _ = child.kill();
                    let _ = child.wait();
                    break;
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(100)),
                Err(_) => break,
            }
        }
        let mut output = String::from_utf8_lossy(&out.join().unwrap_or_default()).into_owned();
        output.push_str(&String::from_utf8_lossy(&err.join().unwrap_or_default()));
        CommandOutput {
            exit_code,
            timed_out,
            output,
            spawn_error: None,
        }
    }
}

/// Export the tree at `sha` from `workspace`'s repository into `dest` (read
/// only for the repository).
pub fn export_tree(workspace: &Path, sha: &str, dest: &Path) -> Result<()> {
    std::fs::create_dir_all(dest).with_context(|| format!("creating {}", dest.display()))?;
    let mut archive = Command::new("git")
        .arg("-C")
        .arg(workspace)
        .args(["archive", "--format=tar", sha])
        .stdout(Stdio::piped())
        .spawn()
        .context("starting git archive")?;
    let tar_input = archive.stdout.take().context("git archive has no stdout")?;
    let status = Command::new("tar")
        .arg("-x")
        .arg("-C")
        .arg(dest)
        .stdin(Stdio::from(tar_input))
        .status()
        .context("starting tar")?;
    let archived = archive.wait().context("waiting for git archive")?;
    anyhow::ensure!(
        status.success() && archived.success(),
        "exporting {sha} failed"
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// Test-run facts
// ---------------------------------------------------------------------------

/// The failing test ids of one related-test run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestRunFact {
    /// `ok` (ids are real) or `unverified` (the run says nothing).
    pub status: String,
    pub reason: Option<String>,
    pub command: String,
    pub failing_ids: Vec<String>,
}

impl TestRunFact {
    pub fn unverified(command: &str, reason: impl Into<String>) -> Self {
        Self {
            status: "unverified".into(),
            reason: Some(reason.into()),
            command: command.to_string(),
            failing_ids: Vec::new(),
        }
    }

    pub fn is_ok(&self) -> bool {
        self.status == "ok"
    }
}

/// How a runner's output lists its failures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputStyle {
    /// `FAILED path::test - reason` / `ERROR path - reason` (pytest `-rfE`).
    Pytest,
    /// `FAIL: test (module.Class)` / `ERROR: ...` (unittest and runners built on it).
    Unittest,
}

static PYTEST_ID_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^(?:FAILED|ERROR)\s+(\S+)").expect("pytest id pattern is valid")
});
static UNITTEST_ID_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^(?:FAIL|ERROR):\s+(.+?)\s*$").expect("unittest id pattern is valid")
});

/// The failing test ids in a runner's output (sorted, de-duplicated).
pub fn parse_failing_ids(output: &str, style: OutputStyle) -> Vec<String> {
    let re = match style {
        OutputStyle::Pytest => &PYTEST_ID_RE,
        OutputStyle::Unittest => &UNITTEST_ID_RE,
    };
    let mut ids: Vec<String> = re
        .captures_iter(output)
        .map(|c| c[1].trim().to_string())
        .collect();
    ids.sort();
    ids.dedup();
    ids
}

fn first_line(text: &str) -> String {
    let line = text
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim();
    line.chars().take(OUTPUT_KEEP_CHARS).collect()
}

/// A run's result as a fact: real failing ids, or unverified with the reason
/// (timeout, cannot start, no ids although it failed, nothing collected).
pub fn test_fact(command: &str, run: &CommandOutput, style: OutputStyle) -> TestRunFact {
    if let Some(error) = &run.spawn_error {
        return TestRunFact::unverified(command, format!("could not start: {error}"));
    }
    if run.timed_out {
        return TestRunFact::unverified(command, "timed out");
    }
    let ids = parse_failing_ids(&run.output, style);
    match run.exit_code {
        Some(0) => TestRunFact {
            status: "ok".into(),
            reason: None,
            command: command.to_string(),
            failing_ids: ids,
        },
        // pytest: no tests collected.
        Some(5) if style == OutputStyle::Pytest => {
            TestRunFact::unverified(command, "no tests were collected")
        }
        _ if !ids.is_empty() => TestRunFact {
            status: "ok".into(),
            reason: None,
            command: command.to_string(),
            failing_ids: ids,
        },
        code => TestRunFact::unverified(
            command,
            format!(
                "the runner exited {} without naming a failing test ({})",
                code.map_or("abnormally".to_string(), |c| c.to_string()),
                first_line(&run.output)
            ),
        ),
    }
}

/// The command and output style for the related tests in an exported tree;
/// `None` for an ecosystem this does not run.
pub fn test_command(tree: &Path, scope: &[String]) -> Option<(String, OutputStyle)> {
    if scope.is_empty() || !scope.iter().all(|f| f.ends_with(".py")) {
        return None;
    }
    // A dotted-label runner: `tests/runtests.py <dotted labels>`.
    if tree.join("tests").join("runtests.py").is_file()
        && scope.iter().all(|f| f.starts_with("tests/"))
    {
        let labels: Vec<String> = scope
            .iter()
            .map(|f| {
                f.trim_start_matches("tests/")
                    .trim_end_matches(".py")
                    .replace('/', ".")
            })
            .collect();
        return Some((
            format!(
                "{PYTHON_PROGRAM} tests/runtests.py --parallel 1 {}",
                labels.join(" ")
            ),
            OutputStyle::Unittest,
        ));
    }
    Some((
        format!(
            "{PYTHON_PROGRAM} -m pytest -q -rfE --no-header -p no:cacheprovider {}",
            scope.join(" ")
        ),
        OutputStyle::Pytest,
    ))
}

/// The test files that cover a change: test files the diff touches that exist
/// at the seed, plus seed test files named after a changed source file
/// (`a/b/foo.py` -> `test_foo.py`, `foo_test.py`), closest path first, at most
/// [`MAX_SCOPE_FILES`]. Pure over the two path lists.
pub fn related_tests(changed: &[String], seed_files: &[String]) -> Vec<String> {
    let mut scope: Vec<(usize, String)> = Vec::new();
    let shared = |a: &str, b: &str| {
        a.split('/')
            .zip(b.split('/'))
            .take_while(|(x, y)| x == y)
            .count()
    };
    for path in changed {
        if !path.ends_with(".py") {
            continue;
        }
        if is_test_path(path) {
            if seed_files.contains(path) {
                scope.push((usize::MAX, path.clone()));
            }
            continue;
        }
        let stem = Path::new(path)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        if stem.is_empty() || stem == "__init__" {
            continue;
        }
        // Match the existing basename convention and qualified source-module
        // suffixes (pkg/mod.py -> test_pkg_mod.py). Test filenames still match
        // exactly, so this does not use loose substring or symbol similarity.
        let parts: Vec<&str> = path
            .strip_suffix(".py")
            .unwrap_or(path)
            .split('/')
            .collect();
        let mut module_stems = vec![stem.to_string()];
        for start in 0..parts.len().saturating_sub(1) {
            let qualified = parts[start..].join("_");
            if !qualified.is_empty() && !module_stems.contains(&qualified) {
                module_stems.push(qualified);
            }
        }
        let mut names = Vec::new();
        for module_stem in module_stems {
            for name in [
                format!("test_{module_stem}.py"),
                format!("{module_stem}_test.py"),
            ] {
                if !names.contains(&name) {
                    names.push(name);
                }
            }
        }
        for candidate in seed_files {
            let file = candidate.rsplit('/').next().unwrap_or("");
            if is_test_path(candidate) && names.iter().any(|n| n == file) {
                scope.push((shared(path, candidate), candidate.clone()));
            }
        }
    }
    scope.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let mut out: Vec<String> = Vec::new();
    for (_, file) in scope {
        if !out.contains(&file) {
            out.push(file);
        }
        if out.len() == MAX_SCOPE_FILES {
            break;
        }
    }
    out.sort();
    out
}

// ---------------------------------------------------------------------------
// Lane T2: the tests that exercise the symbols the tip changed
// ---------------------------------------------------------------------------
//
// The harness records a `touched_file_tests` fact at dispatch and runs it at the
// filter (`goose::...::baseline_tests`, tree-sitter reference data). A kept run
// has no card record to read, so the replay recomputes the same fact from what
// it has: the symbols the tip's diff defines or changes (hunk headers and
// `def`/`class` lines), the seed's test files that mention them as a whole word
// (`git grep -w` at the seed), and those files run whole at the seed and at the
// tip like any related test. A test that passes at the seed and fails at the
// tip is then `newly_failing_tests`, as in the live filter. The word match is
// coarser than the harness's call-graph match (it also finds a mention that is
// not a call), which only widens the files run.

/// Most extra whole test files the touched-symbol search adds to a scope.
pub const MAX_TOUCHED_SCOPE_FILES: usize = 3;
/// Shortest symbol name searched for (shorter ones match everything).
const MIN_TOUCHED_SYMBOL_LEN: usize = 4;
/// Most symbols one search names.
const MAX_TOUCHED_SYMBOLS: usize = 20;

static DEFINITION_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|\s)(?:async\s+)?(?:def|class)\s+([A-Za-z_][A-Za-z0-9_]*)").unwrap()
});

/// The names of the functions and classes a `git diff -U0` changes: the
/// enclosing definition in each hunk header, and every added or removed
/// `def` / `class` line. Names shorter than four characters, dunder names and
/// tests are left out. In first-seen order, de-duplicated. Pure.
pub fn changed_symbols(diff_lines: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in diff_lines {
        let text = if let Some(rest) = line.strip_prefix("@@") {
            // `@@ -a,b +c,d @@ <enclosing definition>`
            match rest.split_once("@@") {
                Some((_, context)) => context,
                None => continue,
            }
        } else if line.starts_with("+++") || line.starts_with("---") {
            continue;
        } else if let Some(rest) = line.strip_prefix('+').or_else(|| line.strip_prefix('-')) {
            rest
        } else {
            continue;
        };
        if let Some(caps) = DEFINITION_RE.captures(text) {
            let name = caps[1].to_string();
            if name.len() >= MIN_TOUCHED_SYMBOL_LEN
                && !name.starts_with("__")
                && !name.to_ascii_lowercase().starts_with("test")
                && !out.contains(&name)
            {
                out.push(name);
            }
        }
        if out.len() >= MAX_TOUCHED_SYMBOLS {
            break;
        }
    }
    out
}

/// The seed test files `git grep -c -w ... <seed>` found a symbol in
/// (`<seed>:<path>:<count>` lines), most mentions first, at most
/// [`MAX_TOUCHED_SCOPE_FILES`], skipping the files in `exclude`. Python test
/// files only. Pure.
pub fn touched_test_files(count_lines: &[String], seed: &str, exclude: &[String]) -> Vec<String> {
    let prefix = format!("{seed}:");
    let mut found: Vec<(usize, String)> = Vec::new();
    for line in count_lines {
        let rest = line.strip_prefix(prefix.as_str()).unwrap_or(line);
        let Some((path, count)) = rest.rsplit_once(':') else {
            continue;
        };
        let Ok(count) = count.trim().parse::<usize>() else {
            continue;
        };
        if path.ends_with(".py")
            && is_test_path(path)
            && !exclude.iter().any(|e| e == path)
            && !found.iter().any(|(_, p)| p == path)
        {
            found.push((count, path.to_string()));
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    found
        .into_iter()
        .take(MAX_TOUCHED_SCOPE_FILES)
        .map(|(_, path)| path)
        .collect()
}

/// `scope` with the touched-symbol files added: sorted, de-duplicated, at most
/// [`MAX_SCOPE_FILES`] + [`MAX_TOUCHED_SCOPE_FILES`]. Pure.
pub fn widen_scope(mut scope: Vec<String>, touched: Vec<String>) -> Vec<String> {
    for file in touched {
        if !scope.contains(&file) {
            scope.push(file);
        }
    }
    scope.sort();
    scope.truncate(MAX_SCOPE_FILES + MAX_TOUCHED_SCOPE_FILES);
    scope
}

// ---------------------------------------------------------------------------
// Reproducer facts
// ---------------------------------------------------------------------------

/// The reproducer compared on the seed and on a tip. `status` is `differs`,
/// `unchanged` or `not_run`, as the harness's own record names them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReproducerFact {
    pub status: String,
    pub why: Option<String>,
    pub baseline_output: String,
    pub current_output: String,
    /// Lane R1 (ruling 18): whether the seed side carried a failure signal
    /// (non-zero exit, a traceback or exception, an assertion). `None` on
    /// facts cached before the rule; the consumer then reads the seed output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed_failed: Option<bool>,
}

impl ReproducerFact {
    fn not_run(why: impl Into<String>) -> Self {
        Self {
            status: "not_run".into(),
            why: Some(why.into()),
            baseline_output: String::new(),
            current_output: String::new(),
            seed_failed: None,
        }
    }

    /// Lane R1 (ruling 18): an `unchanged` fact is a validated still-failing
    /// reproducer only when the seed side failed by a signal. "Output
    /// unchanged" alone (sympy-19346) or a warning-only output (b19
    /// sympy-13031) is no signal. One exception: a snippet that completed
    /// cleanly at the seed and fails with the change
    /// ([`COMPLETES_AT_SEED_FAILS_WITH_CHANGE_WHY`]) is a validated failure
    /// although its seed side did not fail.
    pub fn unchanged_is_validated(&self) -> bool {
        self.why.as_deref() == Some(COMPLETES_AT_SEED_FAILS_WITH_CHANGE_WHY)
            || self
                .seed_failed
                .unwrap_or_else(|| output_has_failure_signal(&self.baseline_output))
    }
}

static WARNING_LINE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(?:[A-Za-z]*Warning)\b\s*:").unwrap());
static FAILURE_SIGNAL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"Traceback \(most recent call last\)|\b[A-Z][A-Za-z]*(?:Error|Exception)\b|\bAssertionError\b|\bFAILED\b|(?i:\bexpected\b.*\b(?:got|actual|but)\b)",
    )
    .unwrap()
});

/// Lane R1: `output` without interpreter warnings. A warning line
/// (`file.py:3: SyntaxWarning: ...`) and the indented source line Python
/// echoes under it are dropped, so a warning-only difference is no difference
/// and a warning-only output is no output.
pub fn strip_warnings(output: &str) -> String {
    let mut kept: Vec<&str> = Vec::new();
    let mut skip_echo = false;
    for line in output.lines() {
        if WARNING_LINE_RE.is_match(line) {
            skip_echo = true;
            continue;
        }
        if skip_echo && line.starts_with(char::is_whitespace) && !line.trim().is_empty() {
            skip_echo = false;
            continue;
        }
        skip_echo = false;
        kept.push(line);
    }
    kept.join("\n")
}

/// Lane R1: a failure signal in warning-free output text.
pub fn output_has_failure_signal(output: &str) -> bool {
    FAILURE_SIGNAL_RE.is_match(&strip_warnings(output))
}

/// One side of a reproducer comparison.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Side {
    Completed { ok: bool, output: String },
    Unusable(String),
}

/// A reproducer snippet and how it is run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snippet {
    pub code: String,
    /// A REPL transcript: run through an interactive interpreter so bare
    /// expressions print their value.
    pub repl: bool,
}

static HEX_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"0x[0-9a-fA-F]+").unwrap());
static TIMING_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b\d+(?:\.\d+)?\s?m?s\b").unwrap());
static NOT_SELF_CONTAINED_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)SyntaxError|IndentationError|NameError|ModuleNotFoundError|No module named|Cannot find module|ReferenceError|command not found|not recognized as",
    )
    .unwrap()
});
static FENCE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)```([A-Za-z0-9_+-]*)[^\n]*\n(.*?)```").unwrap());

/// X2d (b18 pytest-dev__pytest-5809): an environment error at the end of the
/// output (a file, permission or network resource the issue author had and
/// this sandbox does not). A snippet that fails this way on both sides was
/// never a runnable reproducer. Only the last few lines are read, where a
/// Python traceback or a Node error object ends, so a test's own message that
/// merely mentions a path is not mistaken for one.
static ENVIRONMENT_ERROR_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)FileNotFoundError|No such file or directory|PermissionError|ConnectionRefusedError|ConnectionError|URLError|gaierror|OSError: \[Errno|\bENOENT\b|\bECONNREFUSED\b|Cannot find module",
    )
    .unwrap()
});

/// The environment-error line of `output`, when one ends it.
fn environment_error_line(output: &str) -> Option<String> {
    let lines: Vec<&str> = output
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    lines
        .iter()
        .rev()
        .take(4)
        .find(|l| ENVIRONMENT_ERROR_RE.is_match(l))
        .map(|l| l.chars().take(160).collect())
}

fn normalized_output(output: &str) -> String {
    let output = HEX_RE.replace_all(output, "0x?");
    let output = TIMING_RE.replace_all(&output, "<time>");
    output.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn keep(output: &str) -> String {
    output.trim().chars().take(OUTPUT_KEEP_CHARS).collect()
}

/// Compare the reproducer on the seed and with the change (mirrors the
/// harness's `judge_reproducer_runs`): the same output on both sides is
/// `unchanged` unless it says the snippet was never a runnable reproducer or
/// shows nothing; a difference is `differs` only when the tip run completes. A
/// failing tip is never `differs`: when the seed failed too it is judged by the
/// both-fail rules (`unchanged`, with [`STILL_FAILS_DIFFERENTLY_WHY`] when the
/// failure text changed, or `not_run` for a snippet that was never runnable);
/// when the seed completed it is `not_run` on an environment error ending the
/// tip output, else `unchanged` with [`STILL_FAILS_DIFFERENTLY_WHY`] (failure
/// signal in the seed output) or [`COMPLETES_AT_SEED_FAILS_WITH_CHANGE_WHY`].
pub fn judge_reproducer(baseline: Side, current: Side) -> ReproducerFact {
    let (
        Side::Completed {
            ok: baseline_ok,
            output: baseline_output,
        },
        Side::Completed {
            ok: current_ok,
            output: current_output,
        },
    ) = (baseline, current)
    else {
        return ReproducerFact::not_run("the reproducer did not finish on both sides");
    };
    let seed_failed = !baseline_ok || output_has_failure_signal(&baseline_output);
    let fact = |status: &str, why: Option<&str>| ReproducerFact {
        status: status.to_string(),
        why: why.map(str::to_string),
        baseline_output: keep(&baseline_output),
        current_output: keep(&current_output),
        seed_failed: Some(seed_failed),
    };
    // Lane R1: warnings are not output (b19 sympy-13031's "unchanged" output
    // was a SyntaxWarning), so they are compared and judged without them.
    let (baseline_clean, current_clean) = (
        strip_warnings(&baseline_output),
        strip_warnings(&current_output),
    );
    let same = baseline_ok == current_ok
        && normalized_output(&baseline_clean) == normalized_output(&current_clean);
    // A tip run that fails is never `differs` (mirrors the harness's
    // `judge_reproducer_runs`). The seed completed and the tip fails:
    if baseline_ok && !current_ok {
        // (d1) An environment error ends the tip's output: the change could not
        // be judged.
        if let Some(line) = environment_error_line(&current_output) {
            return ReproducerFact {
                why: Some(format!(
                    "the issue's snippet could not run with the change (environment error at \
                     the tip: {line})"
                )),
                ..fact("not_run", None)
            };
        }
        // (d2) The seed's output already carried a failure signal: it still
        // fails. (d3) Otherwise a cleanly completing snippet now fails. A name,
        // import or syntax error seen only at the tip is (d3) too (d4): the seed
        // run showed the snippet is self-contained here.
        return if seed_failed {
            fact("unchanged", Some(STILL_FAILS_DIFFERENTLY_WHY))
        } else {
            fact("unchanged", Some(COMPLETES_AT_SEED_FAILS_WITH_CHANGE_WHY))
        };
    }
    // Failing on both sides is still failing, whatever the failure text: only a
    // difference with a completing tip is `differs`.
    if !same && current_ok {
        return fact("differs", None);
    }
    // X2d (mirrors the harness): an environment error on both sides.
    if !baseline_ok {
        if let Some(line) = environment_error_line(&baseline_output) {
            return ReproducerFact {
                why: Some(format!(
                    "not self-contained: the same environment error on both sides ({line})"
                )),
                ..fact("not_run", None)
            };
        }
    }
    if NOT_SELF_CONTAINED_RE.is_match(&baseline_output) {
        return fact(
            "not_run",
            Some("not self-contained: the same syntax, name or import error on both sides"),
        );
    }
    if baseline_ok && normalized_output(&baseline_clean).is_empty() {
        return fact("not_run", Some("no observable: prints nothing and exits 0"));
    }
    // Lane R1 (ruling 18, sympy-19346): identical output is not a failure
    // signal. A snippet is validated only when it FAILS at the seed (non-zero
    // exit, traceback, assertion); otherwise the candidate is unverified.
    if !seed_failed {
        return fact(
            "not_run",
            Some("no failure signal: the output is the same at the seed and the tip and the seed neither failed nor raised"),
        );
    }
    // Failing on both sides with different failure text (the both-fail checks
    // above did not decide): still failing.
    if !same {
        return fact("unchanged", Some(STILL_FAILS_DIFFERENTLY_WHY));
    }
    fact("unchanged", None)
}

/// The first runnable Python snippet in an issue's fenced blocks: a plain
/// script with a top-level statement, or a `>>>` transcript (its prompt lines
/// only). Tracebacks, shell blocks and definition-only blocks are skipped.
pub fn extract_snippet(issue: &str) -> Option<Snippet> {
    for block in FENCE_RE.captures_iter(issue) {
        let lang = block[1].to_ascii_lowercase();
        if !matches!(lang.as_str(), "" | "python" | "py" | "python3" | "pycon") {
            continue;
        }
        let body = &block[2];
        let has_prompt = body.lines().any(|l| l.trim_start().starts_with(">>> "));
        if has_prompt {
            let mut lines: Vec<String> = Vec::new();
            let mut previous_indented = false;
            for raw in body.lines() {
                let line = raw.trim_start();
                let code = line
                    .strip_prefix(">>> ")
                    .or_else(|| line.strip_prefix("... "))
                    .or_else(|| (line == "...").then_some(""));
                let Some(code) = code else { continue };
                let indented = code.starts_with(char::is_whitespace);
                if previous_indented && !indented && line.starts_with(">>> ") {
                    lines.push(String::new());
                }
                previous_indented = indented;
                lines.push(code.to_string());
            }
            if lines.iter().any(|l| !l.trim().is_empty()) {
                lines.push(String::new());
                lines.push(String::new());
                return Some(Snippet {
                    code: lines.join("\n"),
                    repl: true,
                });
            }
            continue;
        }
        let first = body.trim_start();
        if body.contains("Traceback (most recent call last)")
            || first.starts_with('$')
            || first.starts_with("In [")
        {
            continue;
        }
        let runs_something = body.lines().any(|l| {
            let t = l.trim_end();
            !t.is_empty()
                && !t.starts_with(char::is_whitespace)
                && !t.starts_with('#')
                && !t.starts_with('@')
                && !["def ", "class ", "import ", "from ", "async def "]
                    .iter()
                    .any(|k| t.starts_with(k))
        });
        if runs_something {
            return Some(Snippet {
                code: body.to_string(),
                repl: false,
            });
        }
    }
    None
}

/// The shell command that runs a snippet file (`path`) on the tree in the
/// working directory.
pub fn snippet_command(snippet: &Snippet, path: &Path) -> String {
    if snippet.repl {
        format!("{PYTHON_PROGRAM} -i -q < '{}' 2>&1", path.display())
    } else {
        format!("{PYTHON_PROGRAM} '{}' 2>&1", path.display())
    }
}

/// Why a generated reproducer that still fails at a tip is reported as not
/// conclusive rather than as a failure (ruling 12).
pub const GENERATED_STILL_FAILS_WHY: &str =
    "the generated reproducer still fails at the tip: a model-written expectation, not conclusive";

/// The card key the harness keeps a generated reproducer's record under
/// (`permagent`'s `reproduce_step::GENERATED_REPRODUCER_CARD_KEY`).
pub const GENERATED_REPRODUCER_KEY: &str = "generated_reproducer";

/// A reproducer a model wrote from the issue text and the harness validated
/// by execution (X2b), as stored on the goal card: where the file lives in a
/// tree, its text, and the command that runs it from the tree's root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratedReproducer {
    pub file: String,
    pub code: String,
    pub command: String,
}

/// The generated reproducer in one goal card's metadata, when it has a file,
/// a text and a command and the file path stays inside the tree.
pub fn generated_reproducer_in(meta: &Value) -> Option<GeneratedReproducer> {
    let record = meta.get(GENERATED_REPRODUCER_KEY)?;
    let text = |key: &str| {
        record
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string)
    };
    let file = text("file")?;
    let path = Path::new(&file);
    if path.is_absolute()
        || path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return None;
    }
    Some(GeneratedReproducer {
        file,
        code: text("code")?,
        command: text("command")?,
    })
}

/// Compare a generated reproducer on the seed and with the change. Unlike an
/// issue's snippet it must FAIL on the seed, and fail for the issue: a pass
/// there means it does not reproduce, and a syntax, name or import error means
/// it never ran. A pass with the change is `differs` (the change fixes it),
/// a failure with the change is `unchanged`.
pub fn judge_generated_reproducer(seed: Side, tip: Side) -> ReproducerFact {
    let (
        Side::Completed {
            ok: seed_ok,
            output: seed_output,
        },
        Side::Completed {
            ok: tip_ok,
            output: tip_output,
        },
    ) = (seed, tip)
    else {
        return ReproducerFact::not_run("the generated reproducer did not finish on both sides");
    };
    let fact = |status: &str, why: Option<&str>| ReproducerFact {
        status: status.to_string(),
        why: why.map(str::to_string),
        baseline_output: keep(&seed_output),
        current_output: keep(&tip_output),
        seed_failed: Some(!seed_ok),
    };
    if seed_ok {
        return fact(
            "not_run",
            Some("does not reproduce: the generated file passes on the seed"),
        );
    }
    if NOT_SELF_CONTAINED_RE.is_match(&seed_output) {
        return fact(
            "not_run",
            Some("environment: the generated file fails on the seed with a syntax, name or import error"),
        );
    }
    if tip_ok {
        return fact("differs", None);
    }
    if NOT_SELF_CONTAINED_RE.is_match(&tip_output) {
        return fact(
            "not_run",
            Some("the generated file could not run at the tip (syntax, name or import error)"),
        );
    }
    // Ruling 12 (b12 sympy-18211, django-12273): a generated reproducer that
    // still fails with the change rejected CORRECT candidates — its expected
    // value is the model's guess. Its pass is evidence; its failure is not.
    fact("not_run", Some(GENERATED_STILL_FAILS_WHY))
}

/// The generated reproducer stored on the run (the first goal card that has
/// one), for an issue that ships no runnable snippet.
fn generated_reproducer_of(run: &RunDirRef) -> Option<GeneratedReproducer> {
    let db = find_cards_db(&run.dir.join("data"))?;
    load_goal_metas(&db)
        .ok()?
        .iter()
        .find_map(generated_reproducer_in)
}

/// Write the generated file into `tree` and run its command there.
fn run_generated(
    runner: &dyn CommandRunner,
    generated: &GeneratedReproducer,
    tree: &Path,
    activation: Option<&Activation>,
) -> Side {
    let path = tree.join(&generated.file);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if std::fs::write(&path, &generated.code).is_err() {
        return Side::Unusable("the reproducer file could not be written".into());
    }
    side_of(runner.run(
        tree,
        &with_activation(&generated.command, activation),
        Duration::from_secs(REPRODUCER_TIMEOUT_SECS),
    ))
}

fn side_of(run: CommandOutput) -> Side {
    if run.timed_out {
        return Side::Unusable("it timed out".into());
    }
    if let Some(error) = run.spawn_error {
        return Side::Unusable(error);
    }
    Side::Completed {
        ok: run.exit_code == Some(0),
        output: run.output,
    }
}

// ---------------------------------------------------------------------------
// The per-run cache
// ---------------------------------------------------------------------------

/// A kept run's prepared environment (`data/worker-env/runs/<session>/activation.json`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Activation {
    /// The session directory it came from.
    pub source: String,
    pub path_prepend: Vec<String>,
    pub env: Vec<(String, String)>,
}

fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// The run's activation: the preferred session's when it is ready, else the
/// newest ready one. `None` when the run has none.
pub fn find_activation(run_dir: &Path, preferred: &[String]) -> Option<Activation> {
    let runs = run_dir.join("data").join("worker-env").join("runs");
    let mut ready: Vec<(std::time::SystemTime, String)> = std::fs::read_dir(&runs)
        .ok()?
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let dir = e.path();
            let ok = std::fs::read_to_string(dir.join("env-ready")).is_ok_and(|t| t.trim() == "ok");
            let modified = std::fs::metadata(dir.join("activation.json"))
                .and_then(|m| m.modified())
                .ok()?;
            ok.then_some((modified, name))
        })
        .collect();
    ready.sort();
    let name = preferred
        .iter()
        .find(|p| ready.iter().any(|(_, n)| n == *p))
        .cloned()
        .or_else(|| ready.last().map(|(_, n)| n.clone()))?;
    let text = std::fs::read_to_string(runs.join(&name).join("activation.json")).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    let path_prepend = value
        .get("path_prepend")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let env = value
        .get("env")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|p| {
                    let p = p.as_array()?;
                    Some((
                        p.first()?.as_str()?.to_string(),
                        p.get(1)?.as_str()?.to_string(),
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    Some(Activation {
        source: name,
        path_prepend,
        env,
    })
}

/// `command` run with the activation's environment exported and its
/// `path_prepend` at the front of `PATH` (the runner still adds its bytecode
/// isolation and `PYTHONPATH`).
pub fn with_activation(command: &str, activation: Option<&Activation>) -> String {
    let Some(a) = activation else {
        return command.to_string();
    };
    let mut prefix = String::new();
    for (k, v) in &a.env {
        if k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            prefix.push_str(&format!("export {k}={}; ", shell_quote(v)));
        }
    }
    if !a.path_prepend.is_empty() {
        prefix.push_str(&format!(
            "export PATH={}:\"$PATH\"; ",
            shell_quote(&a.path_prepend.join(":"))
        ));
    }
    format!("{prefix}{command}")
}

/// Name the environment in an unverified reason.
fn tag_env(mut fact: TestRunFact, activation: Option<&Activation>) -> TestRunFact {
    if !fact.is_ok() && activation.is_none() {
        let reason = fact.reason.take().unwrap_or_default();
        fact.reason = Some(format!("{reason} (env_source: none)"));
    }
    fact
}

/// Facts for one tip.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TipFacts {
    /// The related tests run (empty: none found).
    pub scope: Vec<String>,
    pub after: TestRunFact,
    pub reproducer: Option<ReproducerFact>,
}

/// Everything computed for one run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayFacts {
    pub version: u32,
    pub seed: String,
    /// The activation the facts ran under (`none` when the run had none).
    #[serde(default)]
    pub env_source: String,
    /// The seed tree's failing tests, by scope (the sorted files joined by
    /// `,`).
    pub baseline: BTreeMap<String, TestRunFact>,
    /// By tip sha.
    pub tips: BTreeMap<String, TipFacts>,
}

impl ReplayFacts {
    fn empty(seed: &str) -> Self {
        Self {
            version: FACTS_VERSION,
            seed: seed.to_string(),
            env_source: String::new(),
            baseline: BTreeMap::new(),
            tips: BTreeMap::new(),
        }
    }
}

fn load_cache(path: &Path, seed: &str) -> Option<ReplayFacts> {
    let text = std::fs::read_to_string(path).ok()?;
    let facts: ReplayFacts = serde_json::from_str(&text).ok()?;
    (facts.version == FACTS_VERSION && facts.seed == seed).then_some(facts)
}

fn git_lines(workspace: &Path, args: &[&str]) -> Option<Vec<String>> {
    let out = Command::new("git")
        .arg("-C")
        .arg(workspace)
        .args(args)
        .output()
        .ok()?;
    out.status.success().then(|| {
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect()
    })
}

/// The issue text of a run: the first goal card's original task contract.
fn issue_text(run: &RunDirRef) -> Option<String> {
    let db = find_cards_db(&run.dir.join("data"))?;
    load_goal_metas(&db).ok()?.iter().find_map(|meta| {
        meta.pointer("/original_task_contract/text")
            .and_then(Value::as_str)
            .map(str::to_string)
    })
}

/// Remove an exported tree when done, however the run ends.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Compute (or read from the cache) the offline facts of every candidate of
/// `task` and fill the evidence facts the log did not hold. `scratch` is a
/// directory for exported trees. With `refresh`, the cache is ignored.
/// Never fails a replay: what cannot be computed is left missing and noted on
/// the candidate.
pub fn apply_offline_facts(
    task: &mut TaskEvidence,
    run: &RunDirRef,
    runner: &dyn CommandRunner,
    scratch: &Path,
    refresh: bool,
) -> Result<()> {
    let ws = run.workspace();
    let seed = crate::swebench::workspace_seed_commit(&ws)
        .context("finding the workspace's seed commit")?;
    let cache_path = run.dir.join(FACTS_FILE);
    let cached = if refresh {
        None
    } else {
        load_cache(&cache_path, &seed)
    };
    let mut facts = cached.unwrap_or_else(|| ReplayFacts::empty(&seed));
    let mut dirty = false;
    let seed_files = git_lines(&ws, &["ls-tree", "-r", "--name-only", &seed]).unwrap_or_default();
    let snippet = issue_text(run).and_then(|t| extract_snippet(&t));
    // An issue with no runnable snippet may carry a reproducer the harness
    // generated and validated (X2b), stored on its goal card.
    let generated = if snippet.is_none() {
        generated_reproducer_of(run)
    } else {
        None
    };
    let work = scratch.join(format!("{}-{}", run.task_id.replace('/', "_"), run.nanos));
    let _cleanup = Scratch(work.clone());
    // Git's default hunk header often names only the outer class, even when
    // a method body changed. That can spend the bounded test scope on broad
    // class references and omit callers of the changed method. Select Git's
    // Python driver for this command without changing the repository/config.
    std::fs::create_dir_all(&work).context("creating offline-facts scratch")?;
    let attributes = work.join("python-diff.attributes");
    std::fs::write(&attributes, "*.py diff=python\n")
        .context("writing offline-facts Python diff attributes")?;
    let attributes = attributes
        .canonicalize()
        .context("resolving Python diff attributes")?;
    let attributes_config = format!("core.attributesFile={}", attributes.display());
    let mut seed_exported = false;
    let mut seed_reproducer: Option<Side> = None;
    let snippet_file = work.join("reproducer.py");
    let timeout = |secs: u64| Duration::from_secs(secs);

    for candidate in &mut task.candidates {
        let sha = candidate.sha.clone();
        let in_repo = Command::new("git")
            .arg("-C")
            .arg(&ws)
            .args(["cat-file", "-e", &format!("{sha}^{{commit}}")])
            .status()
            .is_ok_and(|s| s.success());
        if !in_repo {
            candidate
                .evidence
                .fact_notes
                .push("offline facts: the tip is not in the workspace".into());
            continue;
        }
        let mut preferred: Vec<String> = candidate.session.iter().cloned().collect();
        if let Some(branch) = candidate.source.split('@').next() {
            if let Some(name) = branch.strip_prefix("goal/") {
                preferred.push(name.to_string());
            }
        }
        let act = find_activation(&run.dir, &preferred);
        if facts.env_source.is_empty() {
            facts.env_source = act
                .as_ref()
                .map_or("none".to_string(), |a| a.source.clone());
            dirty = true;
        }
        let changed = git_lines(&ws, &["diff", "--name-only", &seed, &sha]).unwrap_or_default();
        let scope = related_tests(&changed, &seed_files);
        // Lane T2: whole seed test files that mention a symbol the tip changed.
        let scope = {
            let diff = git_lines(
                &ws,
                &[
                    "-c",
                    &attributes_config,
                    "diff",
                    "--no-ext-diff",
                    "--no-textconv",
                    "-U0",
                    &seed,
                    &sha,
                    "--",
                    "*.py",
                ],
            )
            .unwrap_or_default();
            let symbols = changed_symbols(&diff);
            if symbols.is_empty() {
                scope
            } else {
                let mut args: Vec<&str> = vec!["grep", "-c", "-w", "-F"];
                for symbol in &symbols {
                    args.push("-e");
                    args.push(symbol.as_str());
                }
                args.extend([seed.as_str(), "--", "*.py"]);
                let counts = git_lines(&ws, &args).unwrap_or_default();
                let touched = touched_test_files(&counts, &seed, &scope);
                if !touched.is_empty() {
                    candidate.evidence.fact_notes.push(format!(
                        "touched-symbol test files added to the scope ({}): {}",
                        symbols.join(", "),
                        touched.join(", ")
                    ));
                }
                widen_scope(scope, touched)
            }
        };
        let scope_key = scope.join(",");
        let need_seed_tests = !scope.is_empty() && !facts.baseline.contains_key(&scope_key);
        // A tip's post-change result is scoped to the exact test files run.
        // Recompute it when discovery widens or narrows the scope, even when
        // this SHA already has a cached result for a different scope.
        let need_tip = facts.tips.get(&sha).is_none_or(|tip| tip.scope != scope);
        let need_reproducer = (snippet.is_some() || generated.is_some())
            && facts.tips.get(&sha).is_none_or(|t| t.reproducer.is_none());
        if need_seed_tests || need_tip || need_reproducer {
            let mut tip_tree: Option<PathBuf> = None;
            let export = |name: &str, what: &str, exported: &mut bool| -> Option<PathBuf> {
                let dest = work.join(name);
                if *exported {
                    return Some(dest);
                }
                match export_tree(&ws, what, &dest) {
                    Ok(()) => {
                        *exported = true;
                        Some(dest)
                    }
                    Err(_) => None,
                }
            };
            // Baseline on the seed tree.
            if need_seed_tests {
                let fact = match export("seed", &seed, &mut seed_exported) {
                    Some(tree) => match test_command(&tree, &scope) {
                        Some((command, style)) => {
                            let run = runner.run(
                                &tree,
                                &with_activation(&command, act.as_ref()),
                                timeout(TEST_RUN_TIMEOUT_SECS),
                            );
                            tag_env(test_fact(&command, &run, style), act.as_ref())
                        }
                        None => TestRunFact::unverified("", "no test runner for these files"),
                    },
                    None => TestRunFact::unverified("", "could not export the seed tree"),
                };
                facts.baseline.insert(scope_key.clone(), fact);
                dirty = true;
            }
            // Tests + reproducer on the tip tree.
            let mut tip_exported = false;
            let tip_name = format!("tip-{}", sha.chars().take(12).collect::<String>());
            let tree = if need_tip || need_reproducer {
                tip_tree = export(&tip_name, &sha, &mut tip_exported);
                tip_tree.clone()
            } else {
                None
            };
            let entry = facts.tips.entry(sha.clone()).or_insert_with(|| TipFacts {
                scope: scope.clone(),
                after: TestRunFact::unverified("", "not run"),
                reproducer: None,
            });
            if need_tip {
                entry.scope = scope.clone();
                entry.after = match (&tree, scope.is_empty()) {
                    (_, true) => TestRunFact::unverified("", "no related test file found"),
                    (None, _) => TestRunFact::unverified("", "could not export the tip tree"),
                    (Some(tree), false) => match test_command(tree, &scope) {
                        Some((command, style)) => {
                            let run = runner.run(
                                tree,
                                &with_activation(&command, act.as_ref()),
                                timeout(TEST_RUN_TIMEOUT_SECS),
                            );
                            tag_env(test_fact(&command, &run, style), act.as_ref())
                        }
                        None => TestRunFact::unverified("", "no test runner for these files"),
                    },
                };
                dirty = true;
            }
            if need_reproducer {
                if let (Some(snippet), Some(tree)) = (&snippet, &tree) {
                    let _ = std::fs::create_dir_all(&work);
                    let written = std::fs::write(&snippet_file, &snippet.code).is_ok();
                    entry.reproducer = Some(if !written {
                        ReproducerFact::not_run("the reproducer file could not be written")
                    } else {
                        let command =
                            with_activation(&snippet_command(snippet, &snippet_file), act.as_ref());
                        if seed_reproducer.is_none() {
                            seed_reproducer =
                                Some(match export("seed", &seed, &mut seed_exported) {
                                    Some(seed_tree) => side_of(runner.run(
                                        &seed_tree,
                                        &command,
                                        timeout(REPRODUCER_TIMEOUT_SECS),
                                    )),
                                    None => Side::Unusable("could not export the seed tree".into()),
                                });
                        }
                        let current =
                            side_of(runner.run(tree, &command, timeout(REPRODUCER_TIMEOUT_SECS)));
                        judge_reproducer(
                            seed_reproducer
                                .clone()
                                .unwrap_or(Side::Unusable(String::new())),
                            current,
                        )
                    });
                    dirty = true;
                } else if let (Some(generated), Some(tree)) = (&generated, &tree) {
                    if seed_reproducer.is_none() {
                        seed_reproducer = Some(match export("seed", &seed, &mut seed_exported) {
                            Some(seed_tree) => {
                                run_generated(runner, generated, &seed_tree, act.as_ref())
                            }
                            None => Side::Unusable("could not export the seed tree".into()),
                        });
                    }
                    let current = run_generated(runner, generated, tree, act.as_ref());
                    entry.reproducer = Some(judge_generated_reproducer(
                        seed_reproducer
                            .clone()
                            .unwrap_or(Side::Unusable(String::new())),
                        current,
                    ));
                    dirty = true;
                }
            }
            if let Some(tree) = tip_tree {
                let _ = std::fs::remove_dir_all(tree);
            }
        }
        // Lane G: the sibling sites the tip's diff did not touch, as a note the
        // replay's tally counts. Advisory: it moves no fact and no tier.
        if let Some(diff) = git_text(&ws, &["diff", "-U3", &seed, &sha]) {
            if let Some(note) = consumers_note(&consumers_of_change(&ws, &sha, &diff)) {
                candidate.evidence.fact_notes.push(note);
            }
        }
        // Facts into the evidence; a fact the log already holds is kept.
        let ev = &mut candidate.evidence;
        if let Some(tip) = facts.tips.get(&sha) {
            let baseline = facts.baseline.get(&tip.scope.join(","));
            if ev.newly_failing_tests.is_none() {
                match baseline {
                    Some(b) if b.is_ok() && tip.after.is_ok() => {
                        let newly = newly_failing(&tip.after.failing_ids, &b.failing_ids);
                        ev.newly_failing_tests = Some(!newly.is_empty());
                        ev.fact_notes.push(format!(
                            "baseline: {} failing on the seed, {} after; newly failing: {}",
                            b.failing_ids.len(),
                            tip.after.failing_ids.len(),
                            if newly.is_empty() {
                                "none".to_string()
                            } else {
                                newly.join(", ")
                            }
                        ));
                    }
                    Some(b) if !b.is_ok() => ev.fact_notes.push(format!(
                        "baseline unverified: {}",
                        b.reason.as_deref().unwrap_or("")
                    )),
                    _ => ev.fact_notes.push(format!(
                        "tests after the change unverified: {}",
                        tip.after.reason.as_deref().unwrap_or("not run")
                    )),
                }
            }
            if ev.reproducer_passes.is_none() {
                match tip.reproducer.as_ref().map(|r| r.status.as_str()) {
                    Some("differs") => ev.reproducer_passes = Some(true),
                    // Lane R1: a cached `unchanged` with no failure signal at
                    // the seed is no validated reproducer.
                    Some("unchanged")
                        if tip
                            .reproducer
                            .as_ref()
                            .is_some_and(ReproducerFact::unchanged_is_validated) =>
                    {
                        ev.reproducer_passes = Some(false)
                    }
                    Some(_) => ev.fact_notes.push(format!(
                        "reproducer not usable: {}",
                        tip.reproducer
                            .as_ref()
                            .and_then(|r| r.why.as_deref())
                            .unwrap_or("no failure signal at the seed")
                    )),
                    None => ev
                        .fact_notes
                        .push("no runnable reproducer in the issue".into()),
                }
            }
        }
    }
    if dirty {
        let text = serde_json::to_string_pretty(&facts).context("serializing the facts")?;
        std::fs::write(&cache_path, text)
            .with_context(|| format!("writing {}", cache_path.display()))?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Lane G: the consumers of a change
// ---------------------------------------------------------------------------
//
// Research lane 3 (`RESEARCH_FAILURE_MECHANISMS_2026-10-05.md`, class 2): the
// dominant shape of a wrong tip is an INCOMPLETE fix, the right region with
// one sibling site left alone (pylint-4970 fixed `SimilarChecker.close()` but
// not the `Similar.run` path, sympy-21847 left the non-commutative branch on
// `max(...)`). This section lists, deterministically and without a model, the
// sites the diff did NOT touch that look like the touched ones: another
// definition of a changed method in the same package, other occurrences of an
// expression the diff removed or added, and (only when a signature changed)
// the other callers. It is advisory: nothing here decides a candidate.
//
// The harness (`change_consumers.rs` in the goose crate) calls the same
// [`consumers_of_change`] on the candidate's checkout, so the replay and the
// live run list the same sites.

/// Most sibling sites one list carries.
pub const CONSUMERS_CAP: usize = 8;
/// Most changed symbols named on the list.
const CONSUMERS_MAX_SYMBOLS: usize = 8;
/// Most distinct expressions one diff searches for.
const CONSUMERS_MAX_EXPRESSIONS: usize = 6;
/// An expression that matches more lines than this is not distinctive: it is
/// left out rather than listed (the false-alarm control).
const CONSUMERS_MAX_EXPRESSION_HITS: usize = 12;
/// A symbol whose name matches more lines than this is left out.
const CONSUMERS_MAX_SYMBOL_HITS: usize = 80;
/// Shortest normalised expression worth searching for.
const CONSUMERS_MIN_EXPRESSION_CHARS: usize = 10;
/// Longest snippet kept per site (characters).
const CONSUMERS_SNIPPET_CHARS: usize = 160;
/// The prefix of the replay note, so a tally can count the lists.
pub const CONSUMERS_NOTE_PREFIX: &str = "change consumers: ";

/// The expression kinds (see [`ChangeSibling::kind`]).
pub const KIND_OLD_EXPRESSION: &str = "old_expression";
pub const KIND_NEW_EXPRESSION: &str = "new_expression";
pub const KIND_OVERRIDE: &str = "override";
pub const KIND_CALL_SITE: &str = "call_site";

/// One source line a diff removed or added, with its line number on its own
/// side (old for removed, new for added).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedLine {
    pub file: String,
    pub line: usize,
    pub text: String,
}

/// What a unified diff changes, in the shapes the sibling search reads.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiffChanges {
    /// The non-test files the diff touches.
    pub files: Vec<String>,
    /// Functions, methods and classes whose body or signature a hunk touches.
    pub symbols: Vec<String>,
    /// The subset whose definition line itself was added or removed.
    pub signature_changed: Vec<String>,
    /// Where each symbol was changed: `(symbol, file, line at the tip)`. The
    /// line is where the change sits on the new side.
    pub changed_in: Vec<(String, String, usize)>,
    pub removed: Vec<ChangedLine>,
    pub added: Vec<ChangedLine>,
}

/// One sibling site the diff did not touch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeSibling {
    pub file: String,
    pub line: usize,
    /// `old_expression` (a removed expression still present), `new_expression`
    /// (an added expression repeated), `override` (another definition of a
    /// changed method in the same package) or `call_site` (another caller of a
    /// symbol whose signature changed).
    pub kind: String,
    pub snippet: String,
}

/// The advisory result recorded on a candidate.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeConsumers {
    pub changed_symbols: Vec<String>,
    pub untouched_siblings: Vec<ChangeSibling>,
    /// More sites were found than [`CONSUMERS_CAP`] keeps.
    pub truncated: bool,
}

impl ChangeConsumers {
    pub fn is_empty(&self) -> bool {
        self.untouched_siblings.is_empty()
    }
}

static HUNK_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@(.*)$").unwrap());

static ANY_DEFINITION_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|\s)(?:async\s+)?(?:def|class|fn|func|function)\s+([A-Za-z_][A-Za-z0-9_]*)")
        .unwrap()
});

static TOKEN_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[A-Za-z_][A-Za-z0-9_]*|[0-9]+|[^\s\w]").unwrap());

const EXPRESSION_STOPWORDS: &[&str] = &[
    "return", "else", "elif", "pass", "continue", "break", "raise", "import", "from", "self",
    "None", "True", "False", "try", "except", "finally", "while", "for", "not", "and", "or",
    "yield", "lambda", "with", "assert", "del", "global", "async", "await", "null", "this",
    "const", "let", "var", "true", "false",
];

fn definition_name(text: &str) -> Option<String> {
    let name = ANY_DEFINITION_RE.captures(text)?[1].to_string();
    (name.len() >= 3 && !name.starts_with("__") && !name.to_ascii_lowercase().starts_with("test"))
        .then_some(name)
}

fn push_unique(list: &mut Vec<String>, value: String) {
    if !list.contains(&value) {
        list.push(value);
    }
}

/// Parse a unified diff (any context width). Test files are left out. Pure.
pub fn parse_diff_changes(diff: &str) -> DiffChanges {
    let mut out = DiffChanges::default();
    let mut file: Option<String> = None;
    let (mut old_left, mut new_left) = (0usize, 0usize);
    let (mut old_ln, mut new_ln) = (0usize, 0usize);
    let mut enclosing: Option<String> = None;
    for raw in diff.lines() {
        if old_left == 0 && new_left == 0 {
            // Between hunks: headers only.
            if raw.starts_with("diff --git ") {
                file = None;
            } else if let Some(path) = raw.strip_prefix("+++ ") {
                let path = path.trim();
                file = if path == "/dev/null" {
                    None
                } else {
                    let path = path.strip_prefix("b/").unwrap_or(path);
                    (!is_test_path(path)).then(|| path.to_string())
                };
                if let Some(path) = &file {
                    push_unique(&mut out.files, path.clone());
                }
            } else if let Some(caps) = HUNK_RE.captures(raw) {
                let number = |i: usize, default: usize| {
                    caps.get(i)
                        .and_then(|m| m.as_str().parse::<usize>().ok())
                        .unwrap_or(default)
                };
                old_ln = number(1, 0);
                old_left = number(2, 1);
                new_ln = number(3, 0);
                new_left = number(4, 1);
                enclosing = definition_name(caps.get(5).map_or("", |m| m.as_str()));
            }
            continue;
        }
        if raw.starts_with('\\') {
            continue;
        }
        let (marker, text) = match raw.chars().next() {
            Some(c @ ('+' | '-' | ' ')) => (c, raw.get(c.len_utf8()..).unwrap_or("")),
            None => (' ', ""),
            Some(_) => (' ', raw),
        };
        let definition = definition_name(text);
        let changed = marker != ' ';
        let position = new_ln;
        match marker {
            '-' => {
                old_left = old_left.saturating_sub(1);
                if let Some(path) = &file {
                    out.removed.push(ChangedLine {
                        file: path.clone(),
                        line: old_ln,
                        text: text.to_string(),
                    });
                }
                old_ln += 1;
            }
            '+' => {
                new_left = new_left.saturating_sub(1);
                if let Some(path) = &file {
                    out.added.push(ChangedLine {
                        file: path.clone(),
                        line: new_ln,
                        text: text.to_string(),
                    });
                }
                new_ln += 1;
            }
            _ => {
                old_left = old_left.saturating_sub(1);
                new_left = new_left.saturating_sub(1);
                old_ln += 1;
                new_ln += 1;
            }
        }
        if let Some(name) = definition {
            enclosing = Some(name.clone());
            if changed && file.is_some() {
                push_unique(&mut out.symbols, name.clone());
                push_unique(&mut out.signature_changed, name);
            }
        } else if changed && file.is_some() {
            if let (Some(name), Some(path)) = (&enclosing, &file) {
                push_unique(&mut out.symbols, name.clone());
                out.changed_in.push((name.clone(), path.clone(), position));
            }
        }
    }
    out
}

/// A source line as a searchable expression: comments, blank lines,
/// definitions, imports and decorators are no expression; whitespace is
/// collapsed. `None` when what is left is too generic to search for. Pure.
pub fn normalise_expression(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('#')
        || trimmed.starts_with("//")
        || trimmed.starts_with('@')
        || trimmed.starts_with("\"\"\"")
        || trimmed.starts_with("'''")
        || trimmed.starts_with("import ")
        || trimmed.starts_with("from ")
        || ANY_DEFINITION_RE.is_match(trimmed)
    {
        return None;
    }
    // A trailing `# comment` is dropped when no quote precedes it.
    let code = match trimmed.split_once(" #") {
        Some((before, _)) if !before.contains(['"', '\'']) => before,
        _ => trimmed,
    };
    let collapsed = code.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.len() < CONSUMERS_MIN_EXPRESSION_CHARS {
        return None;
    }
    let tokens: Vec<&str> = TOKEN_RE.find_iter(&collapsed).map(|m| m.as_str()).collect();
    let has_identifier = tokens.iter().any(|t| {
        t.len() >= 3
            && t.chars()
                .next()
                .is_some_and(|c| c.is_alphabetic() || c == '_')
            && !EXPRESSION_STOPWORDS.contains(t)
    });
    (tokens.len() >= 4 && has_identifier).then_some(collapsed)
}

fn directory_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

/// 0 same file as a changed file, 1 same directory, 2 elsewhere.
fn proximity(path: &str, changed: &[String]) -> u8 {
    if changed.iter().any(|f| f == path) {
        0
    } else if changed
        .iter()
        .any(|f| directory_of(f) == directory_of(path))
    {
        1
    } else {
        2
    }
}

fn kind_priority(kind: &str) -> u8 {
    match kind {
        KIND_OLD_EXPRESSION => 0,
        KIND_OVERRIDE => 1,
        KIND_NEW_EXPRESSION => 2,
        _ => 3,
    }
}

/// Rank by proximity (same file, same package, elsewhere), then by kind, then
/// by place; de-duplicate by place; keep [`CONSUMERS_CAP`]. The flag says
/// more were found. Pure.
pub fn rank_siblings(
    mut siblings: Vec<ChangeSibling>,
    changed_files: &[String],
) -> (Vec<ChangeSibling>, bool) {
    siblings.sort_by(|a, b| {
        (
            proximity(&a.file, changed_files),
            kind_priority(&a.kind),
            &a.file,
            a.line,
        )
            .cmp(&(
                proximity(&b.file, changed_files),
                kind_priority(&b.kind),
                &b.file,
                b.line,
            ))
    });
    siblings.dedup_by(|b, a| a.file == b.file && a.line == b.line);
    let truncated = siblings.len() > CONSUMERS_CAP;
    siblings.truncate(CONSUMERS_CAP);
    (siblings, truncated)
}

/// The text of a `git grep -n` hit at `rev`: `rev:path:line:text`.
fn parse_grep_hit(hit: &str, rev: &str) -> Option<(String, usize, String)> {
    let rest = hit.strip_prefix(rev)?.strip_prefix(':')?;
    let mut parts = rest.splitn(3, ':');
    let path = parts.next()?.to_string();
    let line = parts.next()?.parse::<usize>().ok()?;
    let text = parts.next().unwrap_or("").trim().to_string();
    Some((path, line, text))
}

fn clip_snippet(text: &str) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= CONSUMERS_SNIPPET_CHARS {
        flat
    } else {
        let head: String = flat.chars().take(CONSUMERS_SNIPPET_CHARS).collect();
        format!("{head}...")
    }
}

fn pathspecs_for(files: &[String]) -> Vec<String> {
    let mut specs: Vec<String> = Vec::new();
    for file in files {
        if let Some((_, ext)) = file.rsplit_once('.') {
            let spec = format!("*.{ext}");
            if !specs.contains(&spec) {
                specs.push(spec);
            }
        }
    }
    specs
}

/// The sibling sites of `changes` at `rev` in `repo`, found with
/// `git grep -n -w -F`, unranked. A hit on a line the diff itself added, in a
/// test file or in a file of another language than the diff is dropped.
pub fn find_siblings(repo: &Path, rev: &str, changes: &DiffChanges) -> Vec<ChangeSibling> {
    let specs = pathspecs_for(&changes.files);
    if specs.is_empty() {
        return Vec::new();
    }
    let touched = |file: &str, line: usize| {
        changes
            .added
            .iter()
            .any(|a| a.file == file && a.line == line)
    };
    let grep = |needle: &str, limit: usize| -> Vec<(String, usize, String)> {
        let mut args: Vec<&str> = vec![
            "grep",
            "-n",
            "-w",
            "-F",
            "--no-color",
            "-e",
            needle,
            rev,
            "--",
        ];
        args.extend(specs.iter().map(String::as_str));
        let hits = git_lines(repo, &args).unwrap_or_default();
        if hits.len() > limit {
            return Vec::new();
        }
        hits.iter()
            .filter_map(|h| parse_grep_hit(h, rev))
            .filter(|(path, line, _)| !is_test_path(path) && !touched(path, *line))
            .collect()
    };
    let mut out: Vec<ChangeSibling> = Vec::new();

    // (b) the same expression elsewhere: the removed ones first (the old
    // pattern left behind), then the added ones.
    let mut searched: Vec<String> = Vec::new();
    for (lines, kind) in [
        (&changes.removed, KIND_OLD_EXPRESSION),
        (&changes.added, KIND_NEW_EXPRESSION),
    ] {
        for line in lines {
            if searched.len() >= CONSUMERS_MAX_EXPRESSIONS {
                break;
            }
            let Some(expression) = normalise_expression(&line.text) else {
                continue;
            };
            if searched.contains(&expression) {
                continue;
            }
            searched.push(expression.clone());
            for (path, number, text) in grep(&expression, CONSUMERS_MAX_EXPRESSION_HITS) {
                out.push(ChangeSibling {
                    file: path,
                    line: number,
                    kind: kind.to_string(),
                    snippet: clip_snippet(&text),
                });
            }
        }
    }

    // (a) other definitions of a changed symbol in the same package, and the
    // other callers of one whose signature changed.
    for symbol in changes.symbols.iter().take(CONSUMERS_MAX_SYMBOLS) {
        let call = format!("{symbol}(");
        let signature = changes.signature_changed.contains(symbol);
        let hits = grep(symbol, CONSUMERS_MAX_SYMBOL_HITS);
        // The definition the diff itself edits is no sibling: in each changed
        // file, the last definition of the symbol at or above its change.
        // (A changed definition line is already a touched line.)
        let own: Vec<(String, usize)> = if signature {
            Vec::new()
        } else {
            changes
                .changed_in
                .iter()
                .filter(|(name, _, _)| name == symbol)
                .filter_map(|(_, file, position)| {
                    hits.iter()
                        .filter(|(path, line, text)| {
                            path == file
                                && line <= position
                                && definition_name(text).is_some_and(|n| &n == symbol)
                        })
                        .map(|(path, line, _)| (path.clone(), *line))
                        .max_by_key(|(_, line)| *line)
                })
                .collect()
        };
        for (path, number, text) in hits {
            if own.contains(&(path.clone(), number)) {
                continue;
            }
            let trimmed = text.trim_start();
            if trimmed.starts_with('#') || trimmed.starts_with("//") {
                continue;
            }
            let defines = definition_name(&text).is_some_and(|n| &n == symbol);
            let kind = if defines {
                // Another definition counts only inside the package of a
                // changed file: `run` or `close` exist everywhere.
                if proximity(&path, &changes.files) > 1 {
                    continue;
                }
                KIND_OVERRIDE
            } else if signature && text.contains(&call) {
                KIND_CALL_SITE
            } else {
                continue;
            };
            out.push(ChangeSibling {
                file: path,
                line: number,
                kind: kind.to_string(),
                snippet: clip_snippet(&text),
            });
        }
    }
    out
}

/// The consumers of the change `diff` makes, searched at `rev` of `repo`.
/// Never fails: what cannot be read is an empty list. No model call.
pub fn consumers_of_change(repo: &Path, rev: &str, diff: &str) -> ChangeConsumers {
    let changes = parse_diff_changes(diff);
    let siblings = find_siblings(repo, rev, &changes);
    let (untouched_siblings, truncated) = rank_siblings(siblings, &changes.files);
    ChangeConsumers {
        changed_symbols: changes
            .symbols
            .iter()
            .take(CONSUMERS_MAX_SYMBOLS)
            .cloned()
            .collect(),
        untouched_siblings,
        truncated,
    }
}

/// The replay note for a candidate's list, `None` for an empty one. Stable
/// shape so [`consumers_count_from_notes`] can read it back:
/// `change consumers: <n> untouched sibling site(s) [kinds]: file:line (kind); ...`.
pub fn consumers_note(consumers: &ChangeConsumers) -> Option<String> {
    if consumers.is_empty() {
        return None;
    }
    let sites: Vec<String> = consumers
        .untouched_siblings
        .iter()
        .map(|s| format!("{}:{} ({})", s.file, s.line, s.kind))
        .collect();
    Some(format!(
        "{CONSUMERS_NOTE_PREFIX}{} untouched sibling site(s){}: {}",
        consumers.untouched_siblings.len(),
        if consumers.truncated {
            " (truncated)"
        } else {
            ""
        },
        sites.join("; ")
    ))
}

/// The number of sibling sites a candidate's notes report: `Some(0)` when
/// the check ran and found none (no note), `Some(n)` from a note.
pub fn consumers_count_from_notes(notes: &[String]) -> usize {
    notes
        .iter()
        .find_map(|n| n.strip_prefix(CONSUMERS_NOTE_PREFIX))
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|n| n.parse::<usize>().ok())
        .unwrap_or(0)
}

/// How often correct and wrong candidates had untouched siblings: the numbers
/// the lane's acceptance reads (a wrong tip's missed sibling listed for at
/// least 2 of 3, fewer than 5 false alarms across the correct tips).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsumersTally {
    pub correct_total: usize,
    pub correct_with_siblings: usize,
    pub wrong_total: usize,
    pub wrong_with_siblings: usize,
}

impl ConsumersTally {
    /// Count one candidate: whether its tip is correct, and its list size.
    pub fn count(&mut self, correct: bool, siblings: usize) {
        let (total, with) = if correct {
            (&mut self.correct_total, &mut self.correct_with_siblings)
        } else {
            (&mut self.wrong_total, &mut self.wrong_with_siblings)
        };
        *total += 1;
        if siblings > 0 {
            *with += 1;
        }
    }

    /// The correct tips that got a sibling list (the false alarms).
    pub fn false_alarms(&self) -> usize {
        self.correct_with_siblings
    }

    pub fn summary(&self) -> String {
        format!(
            "change consumers: wrong tips with siblings {}/{}, correct tips with siblings (false alarms) {}/{}",
            self.wrong_with_siblings,
            self.wrong_total,
            self.correct_with_siblings,
            self.correct_total
        )
    }
}

/// `git <args>` stdout verbatim (a diff keeps its leading spaces).
fn git_text(workspace: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(workspace)
        .args(args)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// Lane R1 (ruling 18), mirroring the harness's `judge_reproducer_runs`.
    #[test]
    fn r1_a_reproducer_is_validated_only_by_a_failure_signal_at_the_seed() {
        let side = |ok: bool, text: &str| Side::Completed {
            ok,
            output: text.to_string(),
        };
        // sympy-19346: identical output on both sides, exit 0 -> not validated.
        let same = judge_reproducer(side(true, "[Symbol('x')]"), side(true, "[Symbol('x')]"));
        assert_eq!(same.status, "not_run");
        assert!(same.why.unwrap().contains("no failure signal"));
        // sympy-13031: only a SyntaxWarning differs -> not validated.
        let warn = "d.py:3188: SyntaxWarning: \"is\" with a literal\n  if x is 1:\nok";
        let fact = judge_reproducer(side(true, warn), side(true, "ok"));
        assert_eq!(fact.status, "not_run");
        // A warnings-only output is no output.
        assert_eq!(
            judge_reproducer(side(true, warn), side(true, warn)).status,
            "not_run"
        );
        // Traceback at the seed, clean at the tip: validated pass.
        let trace = "Traceback (most recent call last):\n  File \"r.py\", line 1\nIndexError: x\n";
        assert_eq!(
            judge_reproducer(side(false, trace), side(true, "fine")).status,
            "differs"
        );
        // Traceback at both: validated and still failing.
        let both = judge_reproducer(side(false, trace), side(false, trace));
        assert_eq!(both.status, "unchanged");
        assert!(both.unchanged_is_validated());
        assert_eq!(both.why, None);
        // A different failure at both is still failing (mirrors the harness).
        let other = "Traceback (most recent call last):\n  File \"m.py\", line 4\nValueError: y\n";
        let still = judge_reproducer(side(false, trace), side(false, other));
        assert_eq!(still.status, "unchanged");
        assert!(still.unchanged_is_validated());
        assert_eq!(still.why.as_deref(), Some(STILL_FAILS_DIFFERENTLY_WHY));
        assert!(still.current_output.contains("ValueError"));
        assert!(still.baseline_output.contains("IndexError"));
        // A cached unchanged fact with no signal in its seed text is not validated.
        let legacy = ReproducerFact {
            status: "unchanged".into(),
            why: None,
            baseline_output: "[Symbol('x')]".into(),
            current_output: "[Symbol('x')]".into(),
            seed_failed: None,
        };
        assert!(!legacy.unchanged_is_validated());
    }

    /// X2d (b18 pytest-dev__pytest-5809), mirroring the harness: the same
    /// FileNotFoundError on both sides is not a validated reproducer; a
    /// genuine AssertionError on both sides stays `unchanged`.
    #[test]
    fn x2d_an_environment_error_on_both_sides_is_not_a_validated_reproducer() {
        let side = |ok: bool, text: &str| Side::Completed {
            ok,
            output: text.to_string(),
        };
        let trace = "Traceback (most recent call last):\n  File \"r.py\", line 3, in <module>\nFileNotFoundError: [Errno 2] No such file or directory: 'data.txt'\n";
        let fact = judge_reproducer(side(false, trace), side(false, trace));
        assert_eq!(fact.status, "not_run");
        assert!(fact.why.unwrap().contains("environment error"));
        let assertion = "Traceback (most recent call last):\n  File \"r.py\", line 2, in <module>\nAssertionError: 1 != 2\n";
        assert_eq!(
            judge_reproducer(side(false, assertion), side(false, assertion)).status,
            "unchanged"
        );
    }
    /// FACTS_VERSION 2 changed what `differs` means, so facts cached under an
    /// earlier version are refused (recomputed, never reused); facts of the
    /// current version for the exact seed still load, and another seed's do not.
    #[test]
    fn facts_cached_under_an_earlier_version_are_refused() {
        const { assert!(FACTS_VERSION >= 2) };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FACTS_FILE);
        let write = |facts: &ReplayFacts| {
            std::fs::write(&path, serde_json::to_string(facts).unwrap()).unwrap()
        };
        let mut old = ReplayFacts::empty("seed-1");
        old.version = FACTS_VERSION - 1;
        write(&old);
        assert!(load_cache(&path, "seed-1").is_none());
        write(&ReplayFacts::empty("seed-1"));
        assert_eq!(
            load_cache(&path, "seed-1").map(|facts| facts.seed),
            Some("seed-1".to_string())
        );
        assert!(load_cache(&path, "seed-2").is_none());
    }

    /// A tip run that fails is never `differs`: with a completing seed it is
    /// `not_run` on an environment error at the tip, `unchanged` with
    /// [`STILL_FAILS_DIFFERENTLY_WHY`] when the seed output carried a failure
    /// signal, and otherwise `unchanged` with
    /// [`COMPLETES_AT_SEED_FAILS_WITH_CHANGE_WHY`], also for a name error seen
    /// only at the tip. Both outputs are kept.
    #[test]
    fn a_tip_run_that_fails_is_never_differs_in_the_replay_judge() {
        let side = |ok: bool, text: &str| Side::Completed {
            ok,
            output: text.to_string(),
        };
        let value_error = "Traceback (most recent call last):\n  File \"<stdin>\", line 2, in <module>\nValueError: punctuation is not supported\n";
        let d3 = judge_reproducer(side(true, "hello,-world!\n"), side(false, value_error));
        assert_eq!(d3.status, "unchanged");
        assert_eq!(
            d3.why.as_deref(),
            Some(COMPLETES_AT_SEED_FAILS_WITH_CHANGE_WHY)
        );
        assert_eq!(d3.seed_failed, Some(false));
        assert!(d3.unchanged_is_validated());
        assert_eq!(d3.baseline_output, "hello,-world!");
        assert!(d3
            .current_output
            .ends_with("ValueError: punctuation is not supported"));
        let name_error = "Traceback (most recent call last):\n  File \"<stdin>\", line 1, in <module>\nNameError: name 'slugify' is not defined\n";
        let d4 = judge_reproducer(side(true, "hello,-world!\n"), side(false, name_error));
        assert_eq!(d4.status, "unchanged");
        assert_eq!(
            d4.why.as_deref(),
            Some(COMPLETES_AT_SEED_FAILS_WITH_CHANGE_WHY)
        );
        let signal_seed = "Traceback (most recent call last):\n  File \"<stdin>\", line 3, in <module>\nIndexError: list index out of range\n";
        let d2 = judge_reproducer(side(true, signal_seed), side(false, value_error));
        assert_eq!(d2.status, "unchanged");
        assert_eq!(d2.why.as_deref(), Some(STILL_FAILS_DIFFERENTLY_WHY));
        assert!(d2.unchanged_is_validated());
        let not_found = "Traceback (most recent call last):\n  File \"<stdin>\", line 1, in <module>\nFileNotFoundError: [Errno 2] No such file or directory: 'data.txt'\n";
        let d1 = judge_reproducer(side(true, "hello,-world!\n"), side(false, not_found));
        assert_eq!(d1.status, "not_run");
        assert_eq!(
            d1.why.as_deref(),
            Some(
                "the issue's snippet could not run with the change (environment error at the \
                 tip: FileNotFoundError: [Errno 2] No such file or directory: 'data.txt')"
            )
        );
        assert_eq!(d1.baseline_output, "hello,-world!");
    }

    /// The (d3) reason makes an `unchanged` fact validated although its seed
    /// side did not fail; a legacy `unchanged` fact with no reason and no
    /// failure signal at the seed stays not validated.
    #[test]
    fn a_completes_at_seed_fact_is_validated_and_a_signal_free_legacy_fact_is_not() {
        let d3 = ReproducerFact {
            status: "unchanged".into(),
            why: Some(COMPLETES_AT_SEED_FAILS_WITH_CHANGE_WHY.into()),
            baseline_output: "hello,-world!".into(),
            current_output: "ValueError: punctuation is not supported".into(),
            seed_failed: Some(false),
        };
        assert!(d3.unchanged_is_validated());
        let legacy = ReproducerFact {
            status: "unchanged".into(),
            why: None,
            baseline_output: "[Symbol('x')]".into(),
            current_output: "[Symbol('x')]".into(),
            seed_failed: None,
        };
        assert!(!legacy.unchanged_is_validated());
    }

    use crate::replay::{Candidate, CandidateEvidence};
    use rusqlite::Connection;
    use serde_json::json;
    use std::cell::RefCell;

    fn out(code: i32, text: &str) -> CommandOutput {
        CommandOutput {
            exit_code: Some(code),
            output: text.to_string(),
            ..CommandOutput::default()
        }
    }

    #[test]
    fn x2_failing_ids_are_parsed_per_runner_style() {
        let pytest = "....F\n=== short test summary info ===\nFAILED tests/test_a.py::test_x - AssertionError: no\nERROR tests/test_b.py - ImportError: boom\nFAILED tests/test_a.py::test_x - again\n2 failed";
        assert_eq!(
            parse_failing_ids(pytest, OutputStyle::Pytest),
            vec![
                "tests/test_a.py::test_x".to_string(),
                "tests/test_b.py".to_string()
            ]
        );
        let unittest = "======\nFAIL: test_one (forms_tests.tests.test_forms.FormsTestCase)\n------\nTraceback\nERROR: test_two (forms_tests.tests.test_forms.FormsTestCase)\nRan 4 tests";
        assert_eq!(
            parse_failing_ids(unittest, OutputStyle::Unittest),
            vec![
                "test_one (forms_tests.tests.test_forms.FormsTestCase)".to_string(),
                "test_two (forms_tests.tests.test_forms.FormsTestCase)".to_string()
            ]
        );
    }

    #[test]
    fn x2_test_fact_never_calls_an_unreadable_run_a_failure() {
        let c = "pytest";
        let ok = test_fact(c, &out(0, "3 passed"), OutputStyle::Pytest);
        assert!(ok.is_ok() && ok.failing_ids.is_empty());
        let failed = test_fact(c, &out(1, "FAILED t.py::a - x"), OutputStyle::Pytest);
        assert!(failed.is_ok());
        assert_eq!(failed.failing_ids, vec!["t.py::a".to_string()]);
        // A crash with no test named, nothing collected, a timeout: unverified.
        for run in [
            out(1, "ModuleNotFoundError: No module named 'pytest'"),
            out(5, "no tests ran"),
            out(2, ""),
            CommandOutput {
                timed_out: true,
                ..CommandOutput::default()
            },
            CommandOutput {
                spawn_error: Some("no sh".into()),
                ..CommandOutput::default()
            },
        ] {
            let fact = test_fact(c, &run, OutputStyle::Pytest);
            assert!(!fact.is_ok(), "{run:?}");
            assert!(fact.reason.is_some());
        }
    }

    #[test]
    fn related_tests_match_qualified_module_names_without_loose_matches() {
        let seed: Vec<String> = [
            "tests/test_ast.py",
            "tests/test_pycode_ast.py",
            "tests/test_sphinx_pycode_ast.py",
            "tests/test_pycode_ast_helpers.py",
            "tests/test_c_ast.py",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let scope = related_tests(&["sphinx/pycode/ast.py".to_string()], &seed);
        assert_eq!(
            scope,
            vec![
                "tests/test_ast.py".to_string(),
                "tests/test_pycode_ast.py".to_string(),
                "tests/test_sphinx_pycode_ast.py".to_string(),
            ]
        );
        assert!(!scope.contains(&"tests/test_pycode_ast_helpers.py".to_string()));
        assert!(!scope.contains(&"tests/test_c_ast.py".to_string()));
    }

    #[test]
    fn x2_related_tests_and_runner_selection() {
        let seed: Vec<String> = [
            "pkg/contrib/auth/forms.py",
            "tests/auth_tests/test_forms.py",
            "tests/forms_tests/tests/test_forms.py",
            "tests/runtests.py",
            "tests/auth_tests/test_views.py",
            "src/pkg/mod.py",
            "tests/test_mod.py",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let scope = related_tests(&["pkg/contrib/auth/forms.py".to_string()], &seed);
        assert_eq!(
            scope,
            vec![
                "tests/auth_tests/test_forms.py".to_string(),
                "tests/forms_tests/tests/test_forms.py".to_string()
            ]
        );
        // A changed existing test file is itself in scope; a new one is not.
        let scope = related_tests(
            &[
                "tests/auth_tests/test_views.py".to_string(),
                "tests/auth_tests/test_brand_new.py".to_string(),
            ],
            &seed,
        );
        assert_eq!(scope, vec!["tests/auth_tests/test_views.py".to_string()]);
        assert!(related_tests(&["README.md".to_string()], &seed).is_empty());
        // Runner: dotted labels, else pytest, else none.
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("tests")).unwrap();
        std::fs::write(dir.path().join("tests/runtests.py"), "").unwrap();
        let (command, style) = test_command(
            dir.path(),
            &["tests/forms_tests/tests/test_forms.py".to_string()],
        )
        .unwrap();
        assert_eq!(style, OutputStyle::Unittest);
        assert!(
            command.ends_with("--parallel 1 forms_tests.tests.test_forms"),
            "{command}"
        );
        let other = tempfile::tempdir().unwrap();
        let (command, style) =
            test_command(other.path(), &["tests/test_mod.py".to_string()]).unwrap();
        assert_eq!(style, OutputStyle::Pytest);
        assert!(command.contains("-m pytest") && command.ends_with("tests/test_mod.py"));
        assert!(test_command(other.path(), &["spec/a.test.ts".to_string()]).is_none());
        assert!(test_command(other.path(), &[]).is_none());
    }

    #[test]
    fn x2_snippet_extraction_and_reproducer_judging() {
        let plain = "Bug:\n```python\nimport m\nprint(m.f(1))\n```\n";
        let s = extract_snippet(plain).unwrap();
        assert!(!s.repl && s.code.contains("print(m.f(1))"));
        let repl = "Try\n```\n>>> from m import f\n>>> f(1)\nTraceback (most recent call last):\nIndexError\n```\n";
        let s = extract_snippet(repl).unwrap();
        assert!(
            s.repl && s.code.starts_with("from m import f\nf(1)"),
            "{:?}",
            s.code
        );
        assert!(!s.code.contains("Traceback"));
        // Not runnable: a bare traceback, shell, definitions only.
        assert!(extract_snippet("```\nTraceback (most recent call last):\n  x\n```").is_none());
        assert!(extract_snippet("```bash\npip install x\n```").is_none());
        assert!(extract_snippet("```python\ndef test_a():\n    assert 1\n```").is_none());
        // Judging: the same output is unchanged, a difference differs.
        let side = |ok: bool, text: &str| Side::Completed {
            ok,
            output: text.to_string(),
        };
        assert_eq!(
            judge_reproducer(side(true, "wrong 1"), side(true, "right 2")).status,
            "differs"
        );
        // Lane R1: identical output with no failure signal is NOT unchanged.
        assert_eq!(
            judge_reproducer(side(true, "wrong 1"), side(true, "wrong 1")).status,
            "not_run"
        );
        assert_eq!(
            judge_reproducer(side(false, "NameError: x"), side(false, "NameError: x")).status,
            "not_run"
        );
        assert_eq!(
            judge_reproducer(side(true, ""), side(true, "")).status,
            "not_run"
        );
        assert_eq!(
            judge_reproducer(Side::Unusable("timeout".into()), side(true, "x")).status,
            "not_run"
        );
        // Addresses and timings do not make two runs differ.
        assert_eq!(
            judge_reproducer(
                side(false, "obj at 0x7f1 took 3ms"),
                side(false, "obj at 0x9a2 took 5ms")
            )
            .status,
            "unchanged"
        );
    }

    /// A runner scripted by the directory it runs in: the seed tree fails one
    /// test and prints the wrong value; a tip adds a failing test and prints
    /// the right one. Counts its calls.
    struct Scripted {
        calls: RefCell<Vec<String>>,
        tip_output: &'static str,
        tip_failures: &'static str,
    }

    impl CommandRunner for Scripted {
        fn run(&self, dir: &Path, command: &str, _timeout: Duration) -> CommandOutput {
            self.calls.borrow_mut().push(command.to_string());
            let seed = dir.ends_with("seed");
            if command.contains("pytest") {
                let text = if seed {
                    "FAILED tests/test_mod.py::test_old - AssertionError".to_string()
                } else {
                    format!(
                        "FAILED tests/test_mod.py::test_old - AssertionError\n{}",
                        self.tip_failures
                    )
                };
                return out(1, &text);
            }
            out(0, if seed { "wrong 1" } else { self.tip_output })
        }
    }

    struct NoRun;

    impl CommandRunner for NoRun {
        fn run(&self, _dir: &Path, command: &str, _timeout: Duration) -> CommandOutput {
            panic!("the cache must answer, but `{command}` ran");
        }
    }

    fn fixture_run(dir: &Path) -> (RunDirRef, String, String) {
        let run_dir = dir.join("t-demo__task-3-1790000000003-0");
        let ws = run_dir.join("workspace");
        std::fs::create_dir_all(ws.join("src/pkg")).unwrap();
        std::fs::create_dir_all(ws.join("tests")).unwrap();
        let git = |args: &[&str]| {
            let o = Command::new("git")
                .arg("-C")
                .arg(&ws)
                .args(["-c", "user.email=a@b.c", "-c", "user.name=x"])
                .args(args)
                .output()
                .unwrap();
            assert!(o.status.success(), "git {args:?}: {o:?}");
            String::from_utf8_lossy(&o.stdout).trim().to_string()
        };
        git(&["init", "-q", "-b", "main"]);
        std::fs::write(ws.join("src/pkg/mod.py"), "def f(x):\n    return 0\n").unwrap();
        std::fs::write(
            ws.join("tests/test_mod.py"),
            "def test_old():\n    assert False\n",
        )
        .unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "seed"]);
        let seed = git(&["rev-parse", "HEAD"]);
        git(&["checkout", "-q", "-b", "goal/s1"]);
        std::fs::write(ws.join("src/pkg/mod.py"), "def f(x):\n    return x + 1\n").unwrap();
        git(&["commit", "-q", "-am", "fix"]);
        let tip = git(&["rev-parse", "HEAD"]);
        git(&["checkout", "-q", "main"]);
        let db_dir = run_dir.join("data").join("spectral");
        std::fs::create_dir_all(&db_dir).unwrap();
        let conn = Connection::open(db_dir.join("permagent.db")).unwrap();
        conn.execute_batch(
            "CREATE TABLE cards (id TEXT PRIMARY KEY, card_type TEXT, metadata_json TEXT, created_at TEXT);",
        )
        .unwrap();
        let meta = json!({
            "original_task_contract": {"text": "<issue>\nf is wrong\n```python\nfrom pkg.mod import f\nprint(f(1))\n```\n</issue>"},
            "attempt_tips": [{"session_id": "s1", "branch": "goal/s1", "commit": tip, "standing": "verified_pass"}]
        });
        conn.execute(
            "INSERT INTO cards VALUES ('g1', 'goal', ?1, '2026-01-01')",
            [meta.to_string()],
        )
        .unwrap();
        (
            RunDirRef {
                tier: "t".into(),
                task_id: "demo__task-3".into(),
                dir: run_dir,
                nanos: 1_790_000_000_003,
            },
            seed,
            tip,
        )
    }

    fn task_with(tip: &str) -> TaskEvidence {
        TaskEvidence {
            tier: "t".into(),
            task_id: "demo__task-3".into(),
            run_dir: "t-demo__task-3-1790000000003-0".into(),
            landed_nonempty: false,
            landed_resolved: None,
            candidates: vec![Candidate {
                sha: tip.to_string(),
                source: "goal/s1@x".into(),
                session: Some("s1".into()),
                resolved: Some(true),
                evidence: CandidateEvidence::default(),
            }],
            notes: Vec::new(),
        }
    }

    #[test]
    fn x2_offline_facts_fill_the_evidence_and_are_cached_beside_the_run() {
        let dir = tempfile::tempdir().unwrap();
        let (run, seed, tip) = fixture_run(dir.path());
        let scratch = dir.path().join("scratch");
        let runner = Scripted {
            calls: RefCell::new(Vec::new()),
            tip_output: "right 2",
            tip_failures: "FAILED tests/test_mod.py::test_new - boom",
        };
        let mut task = task_with(&tip);
        apply_offline_facts(&mut task, &run, &runner, &scratch, false).unwrap();
        let ev = &task.candidates[0].evidence;
        assert_eq!(ev.newly_failing_tests, Some(true), "{:?}", ev.fact_notes);
        assert_eq!(ev.reproducer_passes, Some(true), "{:?}", ev.fact_notes);
        assert!(ev.fact_notes[0].contains("test_new"), "{:?}", ev.fact_notes);
        // seed tests, tip tests, seed reproducer, tip reproducer.
        assert_eq!(
            runner.calls.borrow().len(),
            4,
            "{:?}",
            runner.calls.borrow()
        );
        // Cached beside the run.
        let cache = run.dir.join(FACTS_FILE);
        let cached: ReplayFacts =
            serde_json::from_str(&std::fs::read_to_string(&cache).unwrap()).unwrap();
        assert_eq!(cached.seed, seed);
        assert_eq!(cached.version, FACTS_VERSION);
        assert_eq!(
            cached.tips[&tip].scope,
            vec!["tests/test_mod.py".to_string()]
        );
        assert_eq!(
            cached.tips[&tip].reproducer.as_ref().unwrap().status,
            "differs"
        );
        // The exported trees are gone.
        assert!(!scratch.join("demo__task-3-1790000000003").exists());
        // A second replay answers from the cache: nothing runs.
        let mut again = task_with(&tip);
        apply_offline_facts(&mut again, &run, &NoRun, &scratch, false).unwrap();
        assert_eq!(again.candidates[0].evidence.newly_failing_tests, Some(true));
        assert_eq!(again.candidates[0].evidence.reproducer_passes, Some(true));
        // --refresh ignores it and runs again; unchanged output with a clean seed
        // exit is no failure signal (ruling 18) so the reproducer is inconclusive,
        // and a tip that fails nothing new passes the baseline filter.
        let runner = Scripted {
            calls: RefCell::new(Vec::new()),
            tip_output: "wrong 1",
            tip_failures: "",
        };
        let mut third = task_with(&tip);
        apply_offline_facts(&mut third, &run, &runner, &scratch, true).unwrap();
        let ev = &third.candidates[0].evidence;
        assert_eq!(ev.newly_failing_tests, Some(false), "{:?}", ev.fact_notes);
        assert_eq!(ev.reproducer_passes, None, "{:?}", ev.fact_notes);
        assert_eq!(runner.calls.borrow().len(), 4);
    }

    #[test]
    fn a_cached_tip_is_rerun_when_its_related_test_scope_changes() {
        let dir = tempfile::tempdir().unwrap();
        let (run, seed, tip) = fixture_run(dir.path());
        let mut cached = ReplayFacts::empty(&seed);
        cached.tips.insert(
            tip.clone(),
            TipFacts {
                scope: Vec::new(),
                after: TestRunFact::unverified("", "no related test file found"),
                reproducer: Some(ReproducerFact::not_run("already cached")),
            },
        );
        std::fs::write(
            run.dir.join(FACTS_FILE),
            serde_json::to_string_pretty(&cached).unwrap(),
        )
        .unwrap();

        let runner = Scripted {
            calls: RefCell::new(Vec::new()),
            tip_output: "right 2",
            tip_failures: "",
        };
        let scratch = dir.path().join("scratch");
        let mut task = task_with(&tip);
        apply_offline_facts(&mut task, &run, &runner, &scratch, false).unwrap();

        let cached: ReplayFacts =
            serde_json::from_str(&std::fs::read_to_string(run.dir.join(FACTS_FILE)).unwrap())
                .unwrap();
        assert_eq!(
            cached.tips[&tip].scope,
            vec!["tests/test_mod.py".to_string()]
        );
        assert_eq!(cached.tips[&tip].after.status, "ok");
        assert_eq!(task.candidates[0].evidence.newly_failing_tests, Some(false));
        assert_eq!(
            runner.calls.borrow().len(),
            2,
            "scope change must rerun baseline and tip tests, not reuse an unscoped tip fact"
        );
    }

    #[test]
    fn x2_offline_facts_keep_what_the_log_already_holds_and_leave_gaps_missing() {
        let dir = tempfile::tempdir().unwrap();
        let (run, _seed, tip) = fixture_run(dir.path());
        let scratch = dir.path().join("scratch");
        let runner = Scripted {
            calls: RefCell::new(Vec::new()),
            tip_output: "right 2",
            tip_failures: "FAILED tests/test_mod.py::test_new - boom",
        };
        let mut task = task_with(&tip);
        task.candidates[0].evidence.newly_failing_tests = Some(false);
        // A tip that is not in the repository is noted, never an error.
        task.candidates.push(Candidate {
            sha: "0123456789abcdef0123456789abcdef01234567".into(),
            source: "gone".into(),
            session: None,
            resolved: None,
            evidence: CandidateEvidence::default(),
        });
        apply_offline_facts(&mut task, &run, &runner, &scratch, false).unwrap();
        assert_eq!(task.candidates[0].evidence.newly_failing_tests, Some(false));
        assert_eq!(task.candidates[0].evidence.reproducer_passes, Some(true));
        let gone = &task.candidates[1].evidence;
        assert!(gone.newly_failing_tests.is_none() && gone.reproducer_passes.is_none());
        assert!(gone.fact_notes[0].contains("not in the workspace"));
    }

    #[test]
    fn x2_offline_facts_apply_the_runs_activation() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let (run, _seed, tip) = fixture_run(dir.path());
        let scratch = dir.path().join("scratch");
        let session = run.dir.join("data/worker-env/runs/s1");
        let bin = session.join("venv/bin");
        std::fs::create_dir_all(&bin).unwrap();
        // A `python3` that only works inside the activated environment.
        let python = bin.join("python3");
        std::fs::write(
            &python,
            "#!/bin/sh\n[ -n \"$VIRTUAL_ENV\" ] || { echo 'no environment'; exit 1; }\ncase \"$*\" in *pytest*) echo 'FAILED tests/test_mod.py::test_old - x'; exit 1;; esac\necho same\n",
        )
        .unwrap();
        std::fs::set_permissions(&python, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(session.join("env-ready"), "ok\n").unwrap();
        let activation = json!({
            "path_prepend": [bin.display().to_string()],
            "env": [["VIRTUAL_ENV", session.join("venv").display().to_string()]]
        });
        std::fs::write(session.join("activation.json"), activation.to_string()).unwrap();
        let mut task = task_with(&tip);
        apply_offline_facts(&mut task, &run, &ShellRunner, &scratch, false).unwrap();
        let ev = &task.candidates[0].evidence;
        assert_eq!(ev.newly_failing_tests, Some(false), "{:?}", ev.fact_notes);
        // The scripted seed exits 0 with the same output as the tip: no failure
        // signal, so the reproducer is inconclusive (ruling 18), not "still failing".
        assert_eq!(ev.reproducer_passes, None, "{:?}", ev.fact_notes);
        let cached: ReplayFacts =
            serde_json::from_str(&std::fs::read_to_string(run.dir.join(FACTS_FILE)).unwrap())
                .unwrap();
        assert_eq!(cached.env_source, "s1");
        // Without an activation the same runner cannot verify, and says why.
        std::fs::remove_file(session.join("env-ready")).unwrap();
        std::fs::remove_file(run.dir.join(FACTS_FILE)).unwrap();
        let mut bare = task_with(&tip);
        apply_offline_facts(&mut bare, &run, &ShellRunner, &scratch, false).unwrap();
        let _ = &bare;
        let cached: ReplayFacts =
            serde_json::from_str(&std::fs::read_to_string(run.dir.join(FACTS_FILE)).unwrap())
                .unwrap();
        assert_eq!(cached.env_source, "none");
        assert!(cached.baseline.values().filter(|b| !b.is_ok()).all(|b| b
            .reason
            .as_deref()
            .unwrap_or("")
            .contains("env_source: none")));
    }

    /// A runner for a generated reproducer: the file must exist in the tree it
    /// runs in; the seed tree fails it, a tip passes or fails it as scripted.
    struct GenRunner {
        tip_passes: bool,
        seed_passes: bool,
    }

    impl CommandRunner for GenRunner {
        fn run(&self, dir: &Path, command: &str, _timeout: Duration) -> CommandOutput {
            if command.contains("repro_size.py") {
                assert!(
                    dir.join(".permagent-reproducer/repro_size.py").is_file(),
                    "the generated file is written into the tree it runs in"
                );
                let passes = if dir.ends_with("seed") {
                    self.seed_passes
                } else {
                    self.tip_passes
                };
                return if passes {
                    out(0, "")
                } else {
                    out(1, "AssertionError: 0 != 1")
                };
            }
            out(0, "1 passed")
        }
    }

    /// A kept run whose issue is prose and whose card holds a generated reproducer.
    fn prose_run_with_generated(dir: &Path) -> (RunDirRef, String) {
        let (run, _seed, tip) = fixture_run(dir);
        let conn = Connection::open(run.dir.join("data/spectral/permagent.db")).unwrap();
        let meta = json!({
            "original_task_contract": {"text": "<issue>\nf returns the wrong value for 1\n</issue>"},
            "attempt_tips": [{"session_id": "s1", "branch": "goal/s1", "commit": tip, "standing": "verified_pass"}],
            "generated_reproducer": {
                "source": "generated", "status": "differs", "seed_validated": true,
                "file": ".permagent-reproducer/repro_size.py",
                "command": "python3 .permagent-reproducer/repro_size.py",
                "code": "from pkg.mod import f\nassert f(1) == 2\n"
            }
        });
        conn.execute(
            "UPDATE cards SET metadata_json = ?1 WHERE id = 'g1'",
            [meta.to_string()],
        )
        .unwrap();
        (run, tip)
    }

    #[test]
    fn x2b_a_generated_reproducer_stored_on_the_run_is_revalidated_at_seed_and_tip() {
        let dir = tempfile::tempdir().unwrap();
        let (run, tip) = prose_run_with_generated(dir.path());
        let scratch = dir.path().join("scratch");
        let mut task = task_with(&tip);
        let runner = GenRunner {
            tip_passes: true,
            seed_passes: false,
        };
        apply_offline_facts(&mut task, &run, &runner, &scratch, false).unwrap();
        let ev = &task.candidates[0].evidence;
        assert_eq!(ev.reproducer_passes, Some(true), "{:?}", ev.fact_notes);
        let cached: ReplayFacts =
            serde_json::from_str(&std::fs::read_to_string(run.dir.join(FACTS_FILE)).unwrap())
                .unwrap();
        assert_eq!(
            cached.tips[&tip].reproducer.as_ref().unwrap().status,
            "differs"
        );
        // The same file failing with the change is a failed reproducer.
        let mut failing = task_with(&tip);
        let runner = GenRunner {
            tip_passes: false,
            seed_passes: false,
        };
        apply_offline_facts(&mut failing, &run, &runner, &scratch, true).unwrap();
        // Ruling 12: a generated reproducer that still fails is not conclusive.
        assert_eq!(failing.candidates[0].evidence.reproducer_passes, None);
        assert!(failing.candidates[0]
            .evidence
            .fact_notes
            .iter()
            .any(|n| n.contains("not conclusive")));
        // A file that passes on the seed does not reproduce the issue: no fact.
        let mut vacuous = task_with(&tip);
        let runner = GenRunner {
            tip_passes: true,
            seed_passes: true,
        };
        apply_offline_facts(&mut vacuous, &run, &runner, &scratch, true).unwrap();
        let ev = &vacuous.candidates[0].evidence;
        assert!(ev.reproducer_passes.is_none(), "{:?}", ev.fact_notes);
        assert!(
            ev.fact_notes
                .iter()
                .any(|n| n.contains("does not reproduce")),
            "{:?}",
            ev.fact_notes
        );
    }

    #[test]
    fn x2b_judging_a_generated_reproducer_requires_a_seed_failure_for_the_issue() {
        let side = |ok: bool, text: &str| Side::Completed {
            ok,
            output: text.to_string(),
        };
        assert_eq!(
            judge_generated_reproducer(side(false, "AssertionError"), side(true, "")).status,
            "differs"
        );
        let still_fails = judge_generated_reproducer(
            side(false, "AssertionError"),
            side(false, "AssertionError"),
        );
        assert_eq!(still_fails.status, "not_run");
        assert_eq!(still_fails.why.as_deref(), Some(GENERATED_STILL_FAILS_WHY));
        for seed in [
            side(true, ""),
            side(false, "ModuleNotFoundError: No module named 'x'"),
            Side::Unusable("it timed out".into()),
        ] {
            assert_eq!(
                judge_generated_reproducer(seed, side(true, "")).status,
                "not_run"
            );
        }
        // A tip that breaks the file is not a failed reproducer.
        assert_eq!(
            judge_generated_reproducer(side(false, "assert"), side(false, "NameError: x")).status,
            "not_run"
        );
        // The card record reads, and a path that climbs out of the tree does not.
        let meta = json!({"generated_reproducer": {
            "file": ".permagent-reproducer/a.py", "command": "python3 a", "code": "x"}});
        assert!(generated_reproducer_in(&meta).is_some());
        let bad = json!({"generated_reproducer": {
            "file": "../a.py", "command": "python3 a", "code": "x"}});
        assert!(generated_reproducer_in(&bad).is_none());
        assert!(generated_reproducer_in(&json!({})).is_none());
    }

    #[test]
    fn method_body_change_runs_method_tests_instead_of_broad_class_tests() {
        let dir = tempfile::tempdir().unwrap();
        let run_dir = dir.path().join("t-demo__task-3-1790000000003-0");
        let ws = run_dir.join("workspace");
        std::fs::create_dir_all(ws.join("pkg")).unwrap();
        std::fs::create_dir_all(ws.join("tests")).unwrap();
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .arg("-C")
                .arg(&ws)
                .args(["-c", "user.email=a@b.c", "-c", "user.name=x"])
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "{args:?}: {out:?}");
            String::from_utf8(out.stdout).unwrap().trim().to_string()
        };
        git(&["init", "-q", "-b", "main"]);
        let source = "class QuerySet:\n    def in_bulk(self, values):\n        return values\n";
        std::fs::write(ws.join("pkg/query.py"), source).unwrap();
        for name in ["basic", "queries", "objects", "other"] {
            std::fs::write(
                ws.join(format!("tests/test_{name}.py")),
                "from pkg.query import QuerySet\n# QuerySet\n# QuerySet\n",
            )
            .unwrap();
        }
        std::fs::write(
            ws.join("tests/test_lookup.py"),
            "def test_bulk():\n    assert manager.in_bulk([1]) == [1]\n",
        )
        .unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-qm", "seed"]);
        let seed = git(&["rev-parse", "HEAD"]);
        git(&["checkout", "-qb", "goal/s1"]);
        std::fs::write(
            ws.join("pkg/query.py"),
            source.replace("return values", "return []"),
        )
        .unwrap();
        git(&["commit", "-qam", "change method body"]);
        let tip = git(&["rev-parse", "HEAD"]);
        git(&["checkout", "-q", "main"]);
        let config_before = std::fs::read(ws.join(".git/config")).unwrap();

        struct MethodRunner(RefCell<Vec<String>>);
        impl CommandRunner for MethodRunner {
            fn run(&self, dir: &Path, command: &str, _: Duration) -> CommandOutput {
                self.0.borrow_mut().push(command.to_string());
                assert!(command.ends_with("tests/test_lookup.py"), "{command}");
                if dir.ends_with("seed") {
                    out(0, "1 passed")
                } else {
                    out(1, "FAILED tests/test_lookup.py::test_bulk - AssertionError")
                }
            }
        }
        let runner = MethodRunner(RefCell::new(Vec::new()));
        let run = RunDirRef {
            tier: "t".into(),
            task_id: "demo__task-3".into(),
            dir: run_dir,
            nanos: 1_790_000_000_003,
        };
        let mut task = task_with(&tip);
        apply_offline_facts(&mut task, &run, &runner, &dir.path().join("scratch"), false).unwrap();
        assert_eq!(runner.0.borrow().len(), 2);
        assert_eq!(task.candidates[0].evidence.newly_failing_tests, Some(true));
        let facts = load_cache(&run.dir.join(FACTS_FILE), &seed).unwrap();
        assert_eq!(facts.tips[&tip].scope, vec!["tests/test_lookup.py"]);
        assert_eq!(
            std::fs::read(ws.join(".git/config")).unwrap(),
            config_before
        );
        assert!(!ws.join(".git/info/attributes").exists());
        assert!(git(&["status", "--porcelain"]).is_empty());
        assert!(!dir
            .path()
            .join("scratch/demo__task-3-1790000000003")
            .exists());
    }

    /// Lane T2: the symbols a tip's diff changes, the seed test files that
    /// mention them, and the widened scope.
    #[test]
    fn t2_changed_symbols_come_from_hunk_headers_and_definition_lines() {
        let diff: Vec<String> = [
            "diff --git a/p/x.py b/p/x.py",
            "--- a/p/x.py",
            "+++ b/p/x.py",
            "@@ -10,2 +10,3 @@ class Printer(object):",
            "@@ -40,1 +41,1 @@ def parse_http_date(date):",
            "+    def render_item(self, x):",
            "-def fn():",
            "+def __dunder__():",
            "+def test_something():",
            "+    return 1",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert_eq!(
            changed_symbols(&diff),
            vec!["Printer", "parse_http_date", "render_item"]
        );
    }

    #[test]
    fn t2_touched_test_files_are_ranked_by_mentions_and_exclude_the_scope() {
        let counts: Vec<String> = [
            "abc123:tests/test_a.py:2",
            "abc123:tests/test_b.py:9",
            "abc123:pkg/helper.py:30",
            "abc123:tests/test_scope.py:50",
            "abc123:tests/test_c.py:2",
            "abc123:tests/test_d.py:1",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let files = touched_test_files(&counts, "abc123", &["tests/test_scope.py".to_string()]);
        assert_eq!(
            files,
            vec!["tests/test_b.py", "tests/test_a.py", "tests/test_c.py"]
        );
        assert!(files.len() <= MAX_TOUCHED_SCOPE_FILES);
        let scope = widen_scope(vec!["tests/test_scope.py".to_string()], files);
        assert_eq!(
            scope,
            vec![
                "tests/test_a.py",
                "tests/test_b.py",
                "tests/test_c.py",
                "tests/test_scope.py"
            ]
        );
    }

    /// A tip that changes `convert_value` is run against the seed test file that
    /// mentions it, even though its name does not match the changed module's, and
    /// a test that passes at the seed and fails at the tip is newly failing.
    #[test]
    fn t2_offline_replay_runs_the_whole_touched_file_and_finds_the_new_failure() {
        let dir = tempfile::tempdir().unwrap();
        let run_dir = dir.path().join("t-demo__task-9-1790000000009-0");
        let ws = run_dir.join("workspace");
        std::fs::create_dir_all(ws.join("pkg")).unwrap();
        std::fs::create_dir_all(ws.join("tests")).unwrap();
        let git = |args: &[&str]| {
            let o = Command::new("git")
                .arg("-C")
                .arg(&ws)
                .args(["-c", "user.email=a@b.c", "-c", "user.name=x"])
                .args(args)
                .output()
                .unwrap();
            assert!(o.status.success(), "git {args:?}: {o:?}");
            String::from_utf8_lossy(&o.stdout).trim().to_string()
        };
        git(&["init", "-q", "-b", "main"]);
        std::fs::write(
            ws.join("pkg/engine.py"),
            "def convert_value(x):\n    return str(x)\n",
        )
        .unwrap();
        std::fs::write(
            ws.join("tests/test_serialization.py"),
            "from pkg.engine import convert_value\n\n\ndef test_conv():\n    assert convert_value(1) == '1'\n",
        )
        .unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "seed"]);
        let seed = git(&["rev-parse", "HEAD"]);
        git(&["checkout", "-q", "-b", "goal/s1"]);
        std::fs::write(
            ws.join("pkg/engine.py"),
            "def convert_value(x):\n    return repr(x)\n",
        )
        .unwrap();
        git(&["commit", "-q", "-am", "fix"]);
        let tip = git(&["rev-parse", "HEAD"]);
        git(&["checkout", "-q", "main"]);
        let diff = git_lines(&ws, &["diff", "-U0", &seed, &tip, "--", "*.py"]).unwrap();
        let symbols = changed_symbols(&diff);
        assert_eq!(symbols, vec!["convert_value"], "{diff:?}");
        let counts = git_lines(
            &ws,
            &[
                "grep",
                "-c",
                "-w",
                "-F",
                "-e",
                "convert_value",
                &seed,
                "--",
                "*.py",
            ],
        )
        .unwrap();
        let touched = touched_test_files(&counts, &seed, &[]);
        assert_eq!(touched, vec!["tests/test_serialization.py"], "{counts:?}");
        // No test file is named like `engine`, so only the widening finds it.
        let seed_files = git_lines(&ws, &["ls-tree", "-r", "--name-only", &seed]).unwrap();
        let related = related_tests(&["pkg/engine.py".to_string()], &seed_files);
        assert!(related.is_empty(), "{related:?}");
        assert_eq!(
            widen_scope(related, touched),
            vec!["tests/test_serialization.py"]
        );
    }
}

// ---------------------------------------------------------------------------
// Lane G tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod consumers_tests {
    use super::*;

    const FIXTURE_DIFF: &str = "\
diff --git a/pkg/mono.py b/pkg/mono.py
--- a/pkg/mono.py
+++ b/pkg/mono.py
@@ -1,6 +1,6 @@ import os
 def itermonomials_like(a, b, commutative):
     if commutative:
-        total = max(a, b) + 1
+        total = max(a, b, 0) + 1
     else:
         total = max(a, b) + 1
     return total
diff --git a/tests/test_mono.py b/tests/test_mono.py
--- a/tests/test_mono.py
+++ b/tests/test_mono.py
@@ -1,2 +1,3 @@
 def test_a():
+    total = max(a, b) + 1
     pass
";

    fn run_git(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .status()
            .expect("git runs");
        assert!(status.success(), "git {args:?}");
    }

    fn write(dir: &Path, rel: &str, text: &str) {
        let path = dir.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// A repository with a seed and a tip that fixes only the first `max`.
    fn fixture() -> (tempfile::TempDir, String, String) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        run_git(root, &["init", "-q"]);
        let before = "def itermonomials_like(a, b, commutative):\n    if commutative:\n        total = max(a, b) + 1\n    else:\n        total = max(a, b) + 1\n    return total\n";
        write(root, "pkg/mono.py", before);
        write(
            root,
            "pkg/other.py",
            "class Other:\n    def itermonomials_like(self, a):\n        return a\n\nunrelated = 1\nx = max(a, b)\n",
        );
        write(
            root,
            "far/away.py",
            "def itermonomials_like(z):\n    return z\n",
        );
        write(root, "tests/test_mono.py", "def test_a():\n    pass\n");
        run_git(root, &["add", "."]);
        run_git(root, &["commit", "-q", "-m", "seed"]);
        let rev = |dir: &Path| {
            let out = Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(["rev-parse", "HEAD"])
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        let seed = rev(root);
        write(
            root,
            "pkg/mono.py",
            &before.replacen("max(a, b) + 1", "max(a, b, 0) + 1", 1),
        );
        write(
            root,
            "tests/test_mono.py",
            "def test_a():\n    total = max(a, b) + 1\n    pass\n",
        );
        run_git(root, &["commit", "-q", "-am", "tip"]);
        let tip = rev(root);
        (dir, seed, tip)
    }

    #[test]
    fn g1_changed_symbols_and_expressions_come_from_the_hunks() {
        let changes = parse_diff_changes(FIXTURE_DIFF);
        assert_eq!(changes.files, vec!["pkg/mono.py".to_string()]);
        assert_eq!(changes.symbols, vec!["itermonomials_like".to_string()]);
        // The definition line is context, so the signature did not change.
        assert!(changes.signature_changed.is_empty());
        assert_eq!(changes.removed.len(), 1);
        assert_eq!(changes.removed[0].line, 3);
        assert_eq!(changes.added[0].line, 3);
        assert_eq!(
            normalise_expression(&changes.removed[0].text).as_deref(),
            Some("total = max(a, b) + 1")
        );
        // Generic and structural lines are no expression.
        for text in [
            "    return x",
            "    else:",
            "# comment",
            "def foo(a, b):",
            "    pass",
        ] {
            assert!(normalise_expression(text).is_none(), "{text}");
        }
        // A changed definition line marks a signature change.
        let diff = "diff --git a/m.py b/m.py\n--- a/m.py\n+++ b/m.py\n@@ -1,2 +1,2 @@\n-def compute_value(a):\n+def compute_value(a, b):\n     return a\n";
        let changes = parse_diff_changes(diff);
        assert_eq!(changes.signature_changed, vec!["compute_value".to_string()]);
    }

    #[test]
    fn g2_untouched_siblings_are_found_and_the_unrelated_match_is_not() {
        let (dir, seed, tip) = fixture();
        let diff = git_text(dir.path(), &["diff", "-U3", &seed, &tip]).unwrap();
        let found = consumers_of_change(dir.path(), &tip, &diff);
        assert_eq!(
            found.changed_symbols,
            vec!["itermonomials_like".to_string()]
        );
        let sites: Vec<(String, usize, String)> = found
            .untouched_siblings
            .iter()
            .map(|s| (s.file.clone(), s.line, s.kind.clone()))
            .collect();
        // The repeated expression in the non-commutative arm, same file, first.
        assert_eq!(
            sites[0],
            (
                "pkg/mono.py".to_string(),
                5,
                KIND_OLD_EXPRESSION.to_string()
            ),
            "{sites:?}"
        );
        // Another definition of the changed method in the same package.
        assert!(
            sites.contains(&("pkg/other.py".to_string(), 2, KIND_OVERRIDE.to_string())),
            "{sites:?}"
        );
        // Not a sibling: a different expression, a definition in another
        // package, and the test file's copy of the expression.
        assert!(
            !sites.iter().any(|(f, _, _)| f == "far/away.py"),
            "{sites:?}"
        );
        assert!(
            !sites.iter().any(|(f, l, _)| f == "pkg/other.py" && *l == 6),
            "{sites:?}"
        );
        assert!(
            !sites.iter().any(|(f, _, _)| f.starts_with("tests/")),
            "{sites:?}"
        );
        assert!(!found.truncated);
        // The note is countable.
        let note = consumers_note(&found).unwrap();
        assert!(note.starts_with(CONSUMERS_NOTE_PREFIX), "{note}");
        assert_eq!(
            consumers_count_from_notes(&[note]),
            found.untouched_siblings.len()
        );
        assert_eq!(consumers_count_from_notes(&[]), 0);
    }

    #[test]
    fn g2b_a_signature_change_lists_the_other_callers() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        run_git(root, &["init", "-q"]);
        write(root, "pkg/m.py", "def compute_value(a):\n    return a\n");
        write(root, "pkg/user.py", "from m import compute_value\n\nvalue = compute_value(3)\n# compute_value(4) was removed\n");
        run_git(root, &["add", "."]);
        run_git(root, &["commit", "-q", "-m", "seed"]);
        let diff = "diff --git a/pkg/m.py b/pkg/m.py\n--- a/pkg/m.py\n+++ b/pkg/m.py\n@@ -1,2 +1,2 @@\n-def compute_value(a):\n+def compute_value(a, b):\n     return a\n";
        let found = consumers_of_change(root, "HEAD", diff);
        let calls: Vec<_> = found
            .untouched_siblings
            .iter()
            .filter(|s| s.kind == KIND_CALL_SITE)
            .collect();
        assert_eq!(calls.len(), 1, "{found:?}");
        assert_eq!((calls[0].file.as_str(), calls[0].line), ("pkg/user.py", 3));
    }

    #[test]
    fn g2c_ranking_prefers_proximity_and_the_list_is_capped() {
        let changed = vec!["pkg/a.py".to_string()];
        let site = |file: &str, line: usize, kind: &str| ChangeSibling {
            file: file.to_string(),
            line,
            kind: kind.to_string(),
            snippet: String::new(),
        };
        let mut sites = vec![
            site("far/z.py", 1, KIND_OLD_EXPRESSION),
            site("pkg/b.py", 1, KIND_OLD_EXPRESSION),
            site("pkg/a.py", 9, KIND_CALL_SITE),
            site("pkg/a.py", 2, KIND_NEW_EXPRESSION),
        ];
        for n in 0..8 {
            sites.push(site("pkg/a.py", 20 + n, KIND_OLD_EXPRESSION));
        }
        sites.push(site("pkg/a.py", 20, KIND_OLD_EXPRESSION));
        let (kept, truncated) = rank_siblings(sites, &changed);
        assert_eq!(kept.len(), CONSUMERS_CAP);
        assert!(truncated);
        // Same file first, old expressions before the rest of that file.
        assert!(kept.iter().all(|s| s.file == "pkg/a.py"), "{kept:?}");
        assert_eq!(kept[0].kind, KIND_OLD_EXPRESSION);
        // No duplicate place.
        let mut places: Vec<_> = kept.iter().map(|s| (s.file.clone(), s.line)).collect();
        places.dedup();
        assert_eq!(places.len(), kept.len());
        let (few, truncated) = rank_siblings(
            vec![
                site("far/z.py", 1, KIND_OVERRIDE),
                site("pkg/b.py", 1, KIND_OVERRIDE),
            ],
            &changed,
        );
        assert!(!truncated);
        assert_eq!(few[0].file, "pkg/b.py");
    }

    #[test]
    fn g4_the_tally_counts_false_alarms() {
        let mut tally = ConsumersTally::default();
        tally.count(true, 0);
        tally.count(true, 2);
        tally.count(false, 1);
        tally.count(false, 0);
        assert_eq!(tally.false_alarms(), 1);
        assert_eq!(
            tally.summary(),
            "change consumers: wrong tips with siblings 1/2, correct tips with siblings (false alarms) 1/2"
        );
    }
}
