//! The `verify` tool — close the coding loop by running the project's checks.
//!
//! The coding harness's robustness bar is *verify-then-fix*: after editing,
//! RUN the project's tests/build/lint, feed the FULL errors back, fix, and
//! repeat — bounded, then escalate. The agent could already do this ad hoc
//! through the generic `shell` tool; what was missing is making it RELIABLE:
//!
//! - **Deterministic detection.** A pure `detect_checks` maps a directory's
//!   marker files (`Cargo.toml`, `package.json` + its scripts, `go.mod`,
//!   `pyproject.toml`/…, a `Makefile` with a `test`/`check` target) to the
//!   right ordered check command(s). No per-task guessing.
//! - **Full error capture.** Error-guided fixing needs the *real* errors, so a
//!   failing check returns its combined stdout+stderr intact (not the generic
//!   shell tool's blind 50-line tail). When output is genuinely huge it is
//!   bounded head-AND-tail so the first compiler errors and the final summary
//!   both survive.
//! - **Structured pass/fail.** Success is a clean `CallToolResult::success`;
//!   failure is a `CallToolResult::error` (so `is_error` is set) carrying the
//!   failing command, its exit code, and the captured errors.
//!
//! ## Bounding is REUSED, not reinvented
//!
//! There is deliberately **no repair-round counter here**. The run-loop bound
//! is the existing [`crate::tool_monitor`] `ProgressMonitor` (loop-safety
//! #715): its **verify-loop signal (S6)** counts CONSECUTIVE identical `verify`
//! failures for a goal *across the edits between them* — the real fix-loop shape
//! (`verify` → `edit` → `verify` → …), which the plain S1/S2 identical-call run
//! misses because each interleaved edit breaks that run. S6 nudges at 2 and
//! escalates at 3. For that floor to bind, the *same* failure must render
//! *identically*, so [`normalize`] neutralizes the spans that vary between two
//! otherwise-identical re-runs on one machine — tempdir paths, ephemeral
//! `host:port` binds, pids, heap addresses, UUIDs, ISO-8601 timestamps, and
//! reported durations. A failure whose errors GENUINELY change hashes
//! differently and is treated as progress (the monitor's state-change
//! discriminator), which is correct: real fixing must pass through. On the Nth
//! identical failure the verifier-driven escalation controller
//! ([`crate::cost_router::VerifyEscalation`]) climbs the fix to a stronger
//! model.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use rmcp::model::{CallToolResult, Content};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::agents::platform_extensions::reproduce_step::{RunEnd, RunObservation};
use crate::agents::platform_extensions::worktree_env::{self, Ecosystem};

use super::issue_observable::{
    claim_issue_reproducer_run_at_candidate, extract_issue_observable, judge_reproducer_runs,
    judge_runner_reproducer_runs, note_issue_reproducer_result, off_target_detail,
    plan_reproducer_run, referenced_entry_points, reproducer_command, snippet_shape,
    IssueObservable, IssueReproducerRecord, ReproducerPlan, ReproducerSide, SnippetLang,
    SnippetShape, ISSUE_NAMES_NO_ENTRY_POINT,
};

/// Marker carried in `CallToolResult::structured_content` for the verifier's
/// machine-readable result. Consumers must use this field rather than parsing
/// the human-facing text content; the latter is intentionally free to change
/// and may contain untrusted command output.
pub const VERIFICATION_OBSERVATION_KIND: &str = "permagent.verification.v1";

/// Structured result emitted by the built-in `verify` tool. This is the
/// authoritative producer for harness verification telemetry.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VerificationObservation {
    pub kind: String,
    pub command: Option<String>,
    pub verdict: Option<String>,
    pub evidence: Option<String>,
    /// X-verify-2: when `verdict` is `"pass"`, why the pass does not count as
    /// real coverage — a syntax-only smoke check (`py_compile`/`node
    /// --check`, see [`Check::smoke_only`]), a "nothing to verify yet"
    /// no-checks pass, or a real check that nonetheless reported zero
    /// tests/assertions (see [`zero_test_marker`]). `None` for a pass that
    /// genuinely exercised something, and always `None` for a non-pass
    /// verdict. `#[serde(default)]` so an observation built before this field
    /// existed (a hand-built test fixture included) deserializes as `None` —
    /// a genuine pass — rather than failing to parse.
    #[serde(default)]
    pub vacuous_reason: Option<String>,
    /// Lane V1: which checks ran and what each could detect, and what
    /// happened to each acceptance criterion. Present on a pass; `None` on
    /// other verdicts and on an observation built before this field existed.
    #[serde(default)]
    pub record: Option<VerificationRecord>,
    /// AJ1: hash of the worktree content (HEAD plus tracked diff,
    /// [`crate::after_turn::tree_content_hash`]) when the pass ran. A later
    /// review credits the pass when the tree still hashes the same. `None`
    /// on an older observation or when the hash could not be computed.
    #[serde(default)]
    pub tree_hash_at_pass: Option<String>,
}

/// Lane V1: the [`VerificationRecord`] a verify result carries, if any.
pub fn verification_record(result: &CallToolResult) -> Option<VerificationRecord> {
    let value = result.structured_content.as_ref()?;
    let observation: VerificationObservation = serde_json::from_value(value.clone()).ok()?;
    if observation.kind != VERIFICATION_OBSERVATION_KIND {
        return None;
    }
    observation.record
}

/// Return true only for a successful, structured verifier observation.
///
/// The textual content on a tool result is presentation, not an approval
/// protocol: a response that merely says "PASS" (or an RPC success with no
/// observation) must never advance a completion gate. Keeping this predicate
/// beside the producer gives every consumer one authoritative contract.
pub fn is_authoritative_pass(result: &CallToolResult) -> bool {
    if result.is_error == Some(true) {
        return false;
    }
    let Some(value) = result.structured_content.as_ref() else {
        return false;
    };
    let Ok(observation) = serde_json::from_value::<VerificationObservation>(value.clone()) else {
        return false;
    };
    observation.kind == VERIFICATION_OBSERVATION_KIND
        && observation.verdict.as_deref() == Some("pass")
}

/// X-verify-2: why an authoritative PASS does not count as real coverage, if
/// any reason applies (see [`VerificationObservation::vacuous_reason`]).
/// `None` for a result that is not an authoritative pass at all (a failure is
/// never "vacuous" — it is just a failure, and is handled by ordinary
/// verify-loop logic) and for a genuine, non-vacuous pass.
pub fn vacuous_pass_reason(result: &CallToolResult) -> Option<String> {
    if !is_authoritative_pass(result) {
        return None;
    }
    let value = result.structured_content.as_ref()?;
    let observation: VerificationObservation = serde_json::from_value(value.clone()).ok()?;
    observation.vacuous_reason
}

/// G5 finding 1: the ONE predicate that means "this verify result is real
/// evidence a completion gate may act on" — an authoritative pass (see
/// [`is_authoritative_pass`]) that is ALSO not vacuous (see
/// [`vacuous_pass_reason`]). `messages_have_successful_verify`
/// (`orchestrator.rs`) is the sole caller and, through it, both
/// `maybe_hold_review` (the Review-transition gate) and
/// `auto_land_headless_goal` (the unattended landing path) — a smoke-only or
/// zero-tests pass must refuse both exactly as if verify had never run at
/// all, never just one of them.
pub fn is_genuine_pass(result: &CallToolResult) -> bool {
    is_authoritative_pass(result) && vacuous_pass_reason(result).is_none()
}

/// Lane R62b-3 (coordinator ruling on A61 miss 2): record what an evidence
/// reader did with one vacuous verify PASS. `credited` records
/// `verification_integrity.vacuous_passes`, the gated count of vacuous passes
/// accepted as verify evidence. Otherwise it records `vacuous_refused`, which
/// is observability only. Before this, `pass_result` counted `vacuous_passes`
/// for every vacuous PASS the tool RETURNED, so a harness that correctly
/// refused one (s3 named-check, msg 32-33 refused at msg 43/57) still failed
/// verification integrity. Counted once per `session_id` and tool-call id, so
/// the several readers that judge the same transcript (the after-turn guard,
/// the hold review, the headless landing gate) count one pass once.
pub fn record_vacuous_pass_judgement(session_id: &str, call_id: &str, credited: bool) {
    let key = if credited {
        "vacuous_passes"
    } else {
        "vacuous_refused"
    };
    crate::receipts::record_once(
        "verification_integrity",
        key,
        &format!("{session_id}\n{call_id}"),
    );
}

/// The verification boundary requested by the caller. `Auto` is deliberately
/// conservative: it scopes checks to the changed files and never upgrades a
/// docs or package change into a workspace-wide Rust test.
#[derive(Debug, Clone, Copy, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum VerificationScope {
    Auto,
    Docs,
    Rust,
    Integration,
}

/// Risk is metadata for the selection decision, not a reason to broaden a
/// check. High-risk changes still require the explicit `integration` boundary
/// to run a workspace-wide test.
#[derive(Debug, Clone, Copy, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum VerificationRisk {
    Low,
    Standard,
    High,
}

/// Per-check timeout when the caller does not specify one. Generous enough for
/// real builds/test suites, but bounded so a hung command can't wedge the
/// agent. A `timeout_secs` of 0 disables the timeout.
const DEFAULT_TIMEOUT_SECS: u64 = 600;

/// Failure output is returned in full up to this many lines; beyond it we keep
/// the head and the tail (below) with an elision in between. Large, because
/// error-guided fixing needs the real errors — but still bounded.
const MAX_OUTPUT_LINES: usize = 400;
/// Lines kept from the top when clamping (compiler errors lead the output).
const HEAD_LINES: usize = 250;
/// Lines kept from the bottom when clamping (the final summary trails it).
const TAIL_LINES: usize = 120;
/// Documentation checks must never turn a large or special file into an
/// unbounded verifier read. Two MiB is ample for a source document while
/// keeping the check deterministic and cheap.
const MAX_MARKDOWN_BYTES: u64 = 2 * 1024 * 1024;

/// Directory markers that identify a Python project.
const PYTHON_MARKERS: &[&str] = &[
    "pyproject.toml",
    "setup.py",
    "setup.cfg",
    "requirements.txt",
    "tox.ini",
];

// Volatile spans that differ between two OTHERWISE-identical failing re-runs on
// the same machine. Neutralizing them is what lets the loop guard's same-failure
// cap bind to a genuinely-repeated verify failure (see the module docs). Every
// pattern is deliberately NARROW: it collapses only its volatile token, never
// stable text — so two DIFFERENT failures still hash differently instead of
// colliding into a false "same failure" that would escalate real progress.
//
// [`normalize`] applies these in declaration order. UUIDs and timestamps run
// before the coarser address/port patterns so their internal `-`/`:`/`.` are not
// half-consumed.

/// A UUID (any version), e.g. `550e8400-e29b-41d4-a716-446655440000`.
static UUID_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b").unwrap()
});
/// ISO-8601 / RFC-3339 timestamps, e.g. `2026-07-16T12:34:56.789Z` or
/// `2026-07-16 12:34:56+01:00`.
static TIMESTAMP_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:?\d{2})?").unwrap()
});
/// macOS per-process temp root `/var/folders/<xx>/<hash>` — collapse the two
/// random components while keeping any stable `/T/…` suffix, so distinct files
/// under it still differ.
static VAR_FOLDERS_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"/var/folders/[^/\s]+/[^/\s]+").unwrap());
/// The `tempfile` crate's random component (`.tmpXXXXXX`) — used under `/tmp/…`
/// and elsewhere. Collapsing just this token preserves any stable path suffix.
static TMP_SUFFIX_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\.tmp[A-Za-z0-9]{4,}").unwrap());
/// An ephemeral `host:port` bind — an IPv4 dotted-quad followed by a port.
/// Anchored on the four octets so it can never touch a `file.rs:12` line number.
static IPV4_PORT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(?:\d{1,3}\.){3}\d{1,3}:\d{1,5}\b").unwrap());
/// A `localhost:<port>` bind (the port is the volatile half).
static LOCALHOST_PORT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\blocalhost:\d{1,5}\b").unwrap());
/// A pid, written `pid=1234`, `pid: 1234`, or `pid 1234`.
static PID_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\bpid[=:\s]\s*\d+").unwrap());
/// A heap/pointer address, e.g. `0x7ffee3b2a1c0`.
static HEX_ADDR_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b0x[0-9a-fA-F]+\b").unwrap());
/// Reported durations — the residual timing that varies even when nothing else
/// does. Longest unit first so the alternation prefers "seconds" over a bare "s".
static DURATION_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\d+\.\d+\s*(seconds|secs|ms|s)\b").unwrap());

#[derive(Debug, Deserialize, JsonSchema)]
pub struct VerifyParams {
    /// Explicit command to run instead of auto-detecting the project's checks,
    /// e.g. "cargo clippy -- -D warnings" or "npm run typecheck". When omitted,
    /// verify detects the project type and runs its build/test checks.
    pub command: Option<String>,
    /// Directory to verify. Relative paths resolve against the working
    /// directory; defaults to the working directory.
    pub path: Option<String>,
    /// Per-check timeout in seconds (default 600; 0 disables the timeout).
    pub timeout_secs: Option<u64>,
    /// Verification scope. Auto scopes checks from the changed files; use
    /// `integration` only at an intentional integration boundary.
    pub scope: Option<VerificationScope>,
    /// Optional risk annotation used in the selection rationale. It never
    /// silently broadens verification.
    pub risk: Option<VerificationRisk>,
    /// Changed paths supplied by the caller (relative to `path`). This avoids
    /// treating unrelated dirty worktree files as this task's scope. When
    /// omitted, tracked and untracked git changes under `path` are inspected.
    #[serde(alias = "files", alias = "changed_files")]
    pub changed_paths: Option<Vec<String>>,
    /// R21c: this goal's acceptance criteria, when known — pass them along so
    /// a project with no detectable test suite is not stuck with a
    /// syntax-only smoke check (or an honest NO CHECKS) as its only possible
    /// verdict. When the checks this tool would otherwise run are all smoke
    /// (or there are none at all), verify tries to compile each criterion
    /// into a small, mechanically-run probe: a plain file-existence claim
    /// ("`fizzbuzz.py` exists"), a function/class-definition claim ("defines
    /// a function named fizzbuzz"), or a backtick-quoted command's exit code
    /// ("`pytest -k smoke` exits 0"). A synthesized probe runs as a REAL
    /// check and can genuinely pass or fail; a criterion that matches none of
    /// these closed shapes is left alone — never approximated. See
    /// [`synthesize_probe_checks`].
    ///
    /// R21c-b: omitting this is FINE inside a dispatched goal worker session
    /// — a cheap model will not reliably think to pass it itself, so
    /// `verify_with_cwd` loads the calling session's own bound goal card's
    /// acceptance criteria automatically when this is `None`. See
    /// [`load_bound_goal_acceptance_criteria`].
    #[serde(alias = "acceptance_criteria_text")]
    pub acceptance_criteria: Option<Vec<String>>,
    /// 2026-09-29 (S1e, b2 forensics, pylint-4970): whether you reproduced
    /// the reported behaviour before changing the code. Set `false` when you
    /// tried and the bug did NOT show up (the report may describe another
    /// code path than the one you changed); `true` when it did. Leave it out
    /// when you have not tried. The host shows it, unchanged, to the
    /// reviewer and records it with the verification; it never fails the
    /// call.
    #[serde(default, alias = "reproduced_reported_behavior")]
    pub reproduced: Option<bool>,
}

/// How a check is executed: either a resolved program + args run directly (no
/// shell, no quoting — mirrors how the search tool runs ripgrep), or a raw
/// command string run through the platform shell (the explicit-`command` path).
#[derive(Debug, Clone, PartialEq)]
enum Exec {
    Direct {
        program: String,
        args: Vec<String>,
    },
    Shell(String),
    Markdown {
        files: Vec<PathBuf>,
    },
    /// R21c: an acceptance-criterion probe, evaluated in-process (or, for
    /// [`ProbeKind::CommandExitsZero`], by delegating to the ordinary
    /// `Shell` path) rather than treated as its own subprocess shape. See
    /// [`run_probe_check`].
    Probe(ProbeKind),
}

/// R21c: a mechanically-checkable condition synthesized from one acceptance
/// criterion. A small, CLOSED, documented set — extending it means adding a
/// variant here, never a best-effort string match at a call site. Never
/// constructed for a criterion this module cannot check for real; see
/// [`synthesize_probe_checks`].
#[derive(Debug, Clone, PartialEq)]
enum ProbeKind {
    /// A file exists at this path, relative to the verification root.
    FileExists(String),
    /// A function/class of this name is defined. `file`, when known (R21b's
    /// structured `probe:symbol_defined path=… symbol=… kind=…` grammar
    /// names it explicitly), narrows the search to exactly that file —
    /// otherwise every top-level file in the verification directory is
    /// scanned. See [`find_symbol_definition_in_file`] /
    /// [`find_symbol_definition`].
    SymbolDefined {
        symbol: String,
        kind: SymbolKind,
        file: Option<String>,
    },
    /// Running this command (through the platform shell) exits 0.
    CommandExitsZero(String),
}

/// The kind of symbol a [`ProbeKind::SymbolDefined`] probe looks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SymbolKind {
    Function,
    Class,
}

impl SymbolKind {
    fn label(self) -> &'static str {
        match self {
            SymbolKind::Function => "function",
            SymbolKind::Class => "class",
        }
    }
}

/// One check command to run: a human label plus how to execute it.
#[derive(Debug, Clone, PartialEq)]
struct Check {
    label: String,
    exec: Exec,
    /// X-verify-2: true only for a syntax-only smoke check
    /// (`py_compile`/`node --check`, see [`manifestless_checks`]) that never
    /// actually executes the code under test. `false` for every ordinary
    /// constructor below — set via [`Check::smoke_only`] at the two call sites
    /// that build one, so a check's "did this run real tests" status is
    /// explicit at construction rather than sniffed from its label text.
    is_smoke: bool,
}

impl Check {
    /// A check run directly as `program arg arg …` (no shell).
    fn direct(program: &str, args: &[&str]) -> Self {
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        Self::direct_owned(program, args)
    }

    fn direct_owned(program: &str, args: Vec<String>) -> Self {
        let label = if args.is_empty() {
            program.to_string()
        } else {
            format!("{program} {}", args.join(" "))
        };
        Self {
            label,
            exec: Exec::Direct {
                program: program.to_string(),
                args,
            },
            is_smoke: false,
        }
    }

    /// A check run through the platform shell (used for an explicit `command`).
    fn shell(command: &str) -> Self {
        Self {
            label: command.to_string(),
            exec: Exec::Shell(command.to_string()),
            is_smoke: false,
        }
    }

    fn markdown(files: Vec<PathBuf>) -> Self {
        Self {
            label: "bounded markdown hygiene checks".to_string(),
            exec: Exec::Markdown { files },
            is_smoke: false,
        }
    }

    /// R21c: a probe synthesized from an acceptance criterion (see
    /// [`synthesize_probe_checks`]). Deliberately NOT smoke-only: a probe
    /// mechanically checks something the criterion actually asked for (a
    /// file's presence, a symbol's definition, a command's exit code), so a
    /// pass here is real coverage, not a stand-in for it.
    fn probe(label: String, kind: ProbeKind) -> Self {
        Self {
            label,
            exec: Exec::Probe(kind),
            is_smoke: false,
        }
    }

    /// Mark this check as a syntax-only smoke (see [`Check::is_smoke`]).
    fn smoke_only(mut self) -> Self {
        self.is_smoke = true;
        self
    }

    /// The program whose absence would make this check unrunnable.
    fn program_name(&self) -> String {
        match &self.exec {
            Exec::Direct { program, .. } => program.clone(),
            // The missing program is the one the command line names, not the
            // shell that would have run it. Reporting "`shell` was not found on
            // PATH ... Install it" sent a local run looking for a tool called
            // `shell`; the tool actually missing was `npm`.
            Exec::Shell(command) => command
                .split_whitespace()
                .next()
                .unwrap_or("shell")
                .to_string(),
            Exec::Markdown { .. } => "markdown checker".to_string(),
            Exec::Probe(ProbeKind::CommandExitsZero(command)) => command
                .split_whitespace()
                .next()
                .unwrap_or("shell")
                .to_string(),
            Exec::Probe(_) => "verify's probe checker".to_string(),
        }
    }
}

/// The result of detecting a project's checks: either the ordered checks to run,
/// or a recognized project that simply has nothing runnable to verify yet (a
/// fresh scaffold). "No checks configured" is NOT a failure — surfacing it as one
/// would make a weak model chase a phantom failure on a brand-new project.
#[derive(Debug, Clone, PartialEq)]
enum DetectOutcome {
    Checks(Vec<Check>),
    NoChecksConfigured(String),
}

/// The outcome of running one check.
enum CheckOutcome {
    /// X-verify-2: carries the check's combined stdout+stderr even on
    /// success — previously discarded, which made it impossible to tell a
    /// real test pass from one that reported running zero tests
    /// (`zero_test_marker` inspects this).
    Passed {
        output: String,
    },
    Failed {
        exit_code: Option<i32>,
        output: String,
    },
    TimedOut,
    ToolMissing,
    SpawnError(String),
}

pub struct VerifyTool {
    /// The storage that owns this extension's sessions. Bound task, baseline and
    /// transcript reads must use the same manager that dispatched the worker.
    session_manager: Option<std::sync::Arc<crate::session::SessionManager>>,
    /// Lane R62b: the same login-shell PATH source the `shell` tool uses
    /// ([`super::shell::shared_login_path`]), so every check runs with the
    /// child environment the worker's own shell commands get.
    #[cfg(not(windows))]
    login_path: std::sync::Arc<super::shell::LoginPath>,
    /// Automatic Guard completion checks use a stricter child-process policy
    /// than interactive verification: scrubbed environment and mandatory
    /// no-outbound-network sandboxing.
    guard_completion: bool,
    /// Source Git objects used by a shared disposable clone are read-only.
    guard_read_only_paths: Vec<PathBuf>,
}

impl VerifyTool {
    pub fn new() -> Self {
        Self::with_optional_session_manager(None)
    }

    /// Bind worker-aware reads to the manager that owns this extension's sessions.
    pub fn with_session_manager(
        session_manager: std::sync::Arc<crate::session::SessionManager>,
    ) -> Self {
        Self::with_optional_session_manager(Some(session_manager))
    }

    fn with_optional_session_manager(
        session_manager: Option<std::sync::Arc<crate::session::SessionManager>>,
    ) -> Self {
        Self {
            session_manager,
            #[cfg(not(windows))]
            login_path: super::shell::shared_login_path(),
            guard_completion: false,
            guard_read_only_paths: Vec::new(),
        }
    }

    /// A tool whose checks run with exactly this login-shell PATH.
    #[cfg(all(test, not(windows)))]
    fn with_login_path(login_path: Option<&str>) -> Self {
        Self {
            session_manager: None,
            login_path: std::sync::Arc::new(super::shell::LoginPath::resolved(
                login_path.map(str::to_string),
            )),
            guard_completion: false,
            guard_read_only_paths: Vec::new(),
        }
    }

    /// Construct the daemon-owned Guard completion verifier. It is only
    /// supported where the kernel network sandbox is available.
    pub(crate) fn for_guard_completion(source_git_objects: PathBuf) -> Self {
        let mut tool = Self::new();
        tool.guard_completion = true;
        tool.guard_read_only_paths.push(source_git_objects);
        #[cfg(not(windows))]
        {
            tool.login_path = std::sync::Arc::new(super::shell::LoginPath::fixed(Some(
                "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin".to_string(),
            )));
        }
        tool
    }

    /// R21c-b: `session_id` is the CALLING session (the worker's own session,
    /// not a goal card id) — when `params.acceptance_criteria` is absent AND
    /// this session is a live, in-process goal worker (see
    /// [`load_bound_goal_acceptance_criteria`]), its bound goal card's own
    /// acceptance criteria are loaded and probed instead. `None` (an
    /// interactive session, a best-of-N candidate, or a session this process
    /// never dispatched as a goal worker) behaves exactly as before this
    /// lane: no criteria unless the caller supplies them explicitly.
    pub async fn verify_with_cwd(
        &self,
        params: VerifyParams,
        working_dir: Option<&Path>,
        session_id: Option<&str>,
    ) -> CallToolResult {
        let session_manager = self.session_manager.as_deref();
        let base_dir = resolve_dir(working_dir, params.path.as_deref());
        if self.guard_completion && super::shell::network_sandbox_launcher().is_none() {
            return error_result("Guard completion verification requires the macOS no-network sandbox; this platform is unsupported");
        }
        // 2026-09-29 (P1): a baseline run a killed process never finished
        // restoring is put back before anything is checked. Guard completion
        // does not perform baseline swaps, and its exact clean-HEAD preflight
        // must not mutate a candidate checkout before entering Seatbelt.
        if !self.guard_completion {
            recover_interrupted_baseline_swap(&base_dir);
        }

        // Lane R64a: resolved before detection (not after, as before this
        // lane) so auto-detection's own Python-test-runner probe
        // ([`pytest_importable`]) can use the SAME login-shell PATH a check
        // actually runs with, exactly like [`super::shell::child_process_env`]
        // already does for the checks themselves (R62b).
        #[cfg(not(windows))]
        let login_path = self.login_path.get().await;
        #[cfg(not(windows))]
        let login_path = login_path.as_deref();
        #[cfg(windows)]
        let login_path: Option<&str> = None;

        // R35b: set only when detection left nothing but a syntax-only smoke
        // check AND no acceptance-criteria probe could stand in for a real
        // one — the sole remaining path that used to score a smoke-only run
        // as a `pass_result` (and increment `vacuous_passes`). Carries the
        // honest [`no_real_checks_reason`] text so the run loop below can
        // report [`NO_CHECKS_VERDICT`] instead of a fabricated PASS, while a
        // genuine smoke FAILURE (a real syntax error) still surfaces as
        // `fail_result` exactly as before — this flag is only consulted on
        // the success path.
        let mut smoke_without_real_check: Option<String> = None;

        // Lane V1: what happened to each acceptance criterion, for the
        // verification record. Indexed by the criterion's position.
        let mut criteria_records: Vec<CriterionRecord> = Vec::new();
        // Lane V1: set on the explicit-command path, where a criterion probe
        // that cannot run is reported as not run instead of failing the call.
        let mut tolerate_unrunnable_criteria = false;

        // 2026-09-29 (M5): acceptance-criterion commands are checked against
        // the PATH this check runs with before they are probed — a program
        // that does not exist is NOT RUN with its reason, and `python` /
        // `pytest` are rewritten to the equivalent that exists.
        let resolves = |program: &str| program_resolves_for(&base_dir, login_path, program);

        // An explicit command replaces detection; otherwise detect the checks.
        // Each planned check carries the index of the criterion it probes.
        let planned: Vec<(Check, Option<usize>)> = match params.command.as_deref().map(str::trim) {
            Some("") => {
                return error_result(
                    "`command` cannot be empty — omit it to auto-detect the project's checks.",
                );
            }
            // Lane V1 (b0 forensics, pylint-4970): an explicit command used
            // to switch the goal card's acceptance criteria off entirely, so
            // a worker's `py_compile` was the only thing that ran. The
            // command and every checkable criterion now both run, and the
            // verdict is their combination.
            Some(command) => {
                let loaded_criteria: Vec<String> = match (&params.acceptance_criteria, session_id) {
                    (None, Some(session_id)) => {
                        load_bound_goal_acceptance_criteria(session_id, session_manager)
                            .await
                            .unwrap_or_default()
                    }
                    _ => Vec::new(),
                };
                let criteria: &[String] = params
                    .acceptance_criteria
                    .as_deref()
                    .unwrap_or(&loaded_criteria);
                let (probes, records) =
                    grounded_probe_checks(&base_dir, criteria, Some(command), &resolves);
                criteria_records = records;
                tolerate_unrunnable_criteria = true;
                std::iter::once((Check::shell(command), None))
                    .chain(
                        probes
                            .into_iter()
                            .map(|(probe, index)| (probe, Some(index))),
                    )
                    .collect()
            }
            None => {
                let outcome = select_checks_with_login_path(
                    &base_dir,
                    params.scope.unwrap_or(VerificationScope::Auto),
                    params.risk.unwrap_or(VerificationRisk::Standard),
                    params.changed_paths.as_deref(),
                    login_path,
                );
                // R21c-b: acceptance criteria are only ever CONSULTED when
                // detection would otherwise leave nothing genuine to run —
                // an all-smoke `Checks` outcome or `NoChecksConfigured` —
                // so the (possibly DB-backed, see
                // `load_bound_goal_acceptance_criteria`) load only happens
                // on that path, never on every ordinary auto-detected
                // `cargo test`/`npm test`/etc. call.
                let would_use_criteria = matches!(
                    outcome,
                    Ok(DetectOutcome::NoChecksConfigured(_))
                ) || matches!(&outcome, Ok(DetectOutcome::Checks(checks)) if checks.iter().all(|c| c.is_smoke));
                let loaded_criteria: Vec<String> =
                    if would_use_criteria && params.acceptance_criteria.is_none() {
                        match session_id {
                            Some(session_id) => {
                                load_bound_goal_acceptance_criteria(session_id, session_manager)
                                    .await
                                    .unwrap_or_default()
                            }
                            None => Vec::new(),
                        }
                    } else {
                        Vec::new()
                    };
                let criteria: &[String] = params
                    .acceptance_criteria
                    .as_deref()
                    .unwrap_or(&loaded_criteria);
                match outcome {
                    Ok(DetectOutcome::Checks(checks)) => {
                        // R21c: a syntax-only smoke check is the only
                        // coverage a manifestless single-file project gets
                        // today (X-verify-2) — the code is never actually
                        // executed, so this pass is always vacuous. If the
                        // acceptance criteria (explicit, or R21c-b's bound-
                        // goal fallback) carry conditions this tool can
                        // check mechanically, run THOSE as real checks
                        // instead — a probe is strictly more informative
                        // than "the file parses", so it replaces the smoke
                        // check rather than merely joining it.
                        if checks.iter().all(|check| check.is_smoke) {
                            let (probes, records) =
                                grounded_probe_checks(&base_dir, criteria, None, &resolves);
                            if probes.is_empty() {
                                // R35b: a smoke-only run is never scored as a
                                // PASS — run it anyway (a real syntax error
                                // must still surface as `fail_result` below),
                                // but a *successful* smoke check now reports
                                // honest `NO_CHECKS_VERDICT` instead of
                                // `pass_result`'s fabricated PASS.
                                smoke_without_real_check =
                                    Some(no_real_checks_reason(criteria.len()));
                                checks.into_iter().map(|check| (check, None)).collect()
                            } else {
                                criteria_records = records;
                                probes
                                    .into_iter()
                                    .map(|(probe, index)| (probe, Some(index)))
                                    .collect()
                            }
                        } else {
                            checks.into_iter().map(|check| (check, None)).collect()
                        }
                    }
                    // A recognized project with nothing to verify yet is not
                    // a failure — but prefer running mechanically-checkable
                    // acceptance criteria as real checks over an honest, but
                    // uninformative, NO CHECKS.
                    Ok(DetectOutcome::NoChecksConfigured(note)) => {
                        let (probes, records) =
                            grounded_probe_checks(&base_dir, criteria, None, &resolves);
                        if probes.is_empty() {
                            // M5: say which criteria could not run here and
                            // why, instead of dropping them silently.
                            let unrunnable: Vec<String> = records
                                .iter()
                                .filter(|r| r.status == CriterionStatus::NotRun)
                                .map(|r| {
                                    format!(
                                        "\"{}\" ({})",
                                        quote_criterion(&r.criterion),
                                        r.reason.as_deref().unwrap_or("not run")
                                    )
                                })
                                .collect();
                            if unrunnable.is_empty() {
                                return no_checks_result(&note);
                            }
                            return no_checks_result(&format!(
                                "{note} Acceptance criteria that cannot run on this host: {}.",
                                unrunnable.join("; ")
                            ));
                        }
                        criteria_records = records;
                        probes
                            .into_iter()
                            .map(|(probe, index)| (probe, Some(index)))
                            .collect()
                    }
                    Err(message) => return error_result(&message),
                }
            }
        };

        // 2026-09-29 (M5): a detected `pytest` whose executable is not on
        // this PATH runs as `<python> -m pytest` when an interpreter is (b0:
        // pytest existed only as a `python3` module).
        let planned: Vec<(Check, Option<usize>)> = planned
            .into_iter()
            .map(|(check, criterion)| (ground_detected_check(check, &resolves), criterion))
            .collect();

        // 2026-09-29 (b1 forensics): what this branch changed — read once,
        // and only when a check that runs code is planned — for scoping a
        // bare test command (P3), judging reach (P1) and spotting a
        // redefined check (P2). `None` outside a repository or with nothing
        // changed; every analysis then stays `unknown`, as before.
        let change: Option<ChangeSet> = if planned
            .iter()
            .any(|(check, _)| check_classification(check, &base_dir).class == CheckClass::Genuine)
        {
            change_set(&base_dir)
        } else {
            None
        };
        // P3: a bare `pytest` / `go test ./...` — auto-detected, or an
        // acceptance criterion — runs only the tests that reference the
        // change, when they can be found. A command the caller typed
        // explicitly runs as typed (under the time box).
        let explicit_command = params.command.is_some();
        let mut scopes: Vec<Option<String>> = Vec::with_capacity(planned.len());
        let planned: Vec<(Check, Option<usize>)> = planned
            .into_iter()
            .enumerate()
            .map(|(position, (check, criterion))| {
                let typed_by_caller = explicit_command && position == 0 && criterion.is_none();
                // Lane V2 (b14, django-11790): the auto-detected whole-suite
                // `python tests/runtests.py` (13,026 tests, 266-334 s a run,
                // three runs an attempt) runs only the related test labels.
                if !explicit_command && criterion.is_none() {
                    let hint: Vec<String> = match params.changed_paths.as_deref() {
                        Some(paths) if !paths.is_empty() => paths.to_vec(),
                        _ => change
                            .as_ref()
                            .map(|change| change.files.clone())
                            .unwrap_or_default(),
                    };
                    if let Some((scoped, note)) = scope_detected_runtests(&check, &base_dir, &hint)
                    {
                        scopes.push(Some(note));
                        return (scoped, criterion);
                    }
                }
                let scoped = change
                    .as_ref()
                    .filter(|_| !typed_by_caller)
                    .and_then(|change| scope_bare_check(&check, &base_dir, change));
                match scoped {
                    Some((scoped, note)) => {
                        scopes.push(Some(note));
                        (scoped, criterion)
                    }
                    None => {
                        scopes.push(None);
                        (check, criterion)
                    }
                }
            })
            .collect();

        // P3: every check is time-boxed by `min(configured timeout, the
        // run's remaining wall clock − the reserve for review and landing)`.
        // A verify with no calling session is part of landing itself (the
        // hold's fresh verify, salvage) and keeps back only the landing
        // margin — the reserve exists for it.
        let configured_secs = params.timeout_secs.unwrap_or(DEFAULT_TIMEOUT_SECS);
        let configured = (configured_secs > 0).then(|| Duration::from_secs(configured_secs));
        let reserve = if session_id.is_some() {
            crate::agents::platform_extensions::goal_engine::run_wall_reserve()
        } else {
            crate::agents::platform_extensions::goal_engine::landing_check_wall_margin()
        };
        let time_box = crate::agents::platform_extensions::goal_engine::check_time_box(
            configured,
            crate::agents::platform_extensions::goal_engine::remaining_run_wall(),
            reserve,
        );
        if time_box.is_some_and(|t| t.as_secs() == 0) {
            return no_wall_time_result();
        }
        let wall_bound = match (time_box, configured) {
            (Some(bound), Some(configured)) => bound < configured,
            (Some(_), None) => true,
            _ => false,
        };
        let timeout_secs = time_box.map_or(0, |t| t.as_secs());
        let mut ran_scopes: Vec<Option<String>> = Vec::with_capacity(planned.len());
        let mut ran_elapsed: Vec<Duration> = Vec::with_capacity(planned.len());

        // Fail-fast: run checks in order, returning the first failure with its
        // full errors (you can't meaningfully test what won't build).
        // X-verify-2: each check's own (successful) output is kept so
        // `pass_result` can tell a real test pass from one that reports zero
        // tests ran.
        // Lane V1: only the checks that actually ran are kept (a criterion
        // probe that could not run beside an explicit command is recorded as
        // not run instead), each with the criterion it probes.
        let mut ran_checks: Vec<Check> = Vec::with_capacity(planned.len());
        let mut passed_outputs: Vec<String> = Vec::with_capacity(planned.len());
        let mut ran_criteria: Vec<Option<usize>> = Vec::with_capacity(planned.len());
        // T1: checks that failed only on tests failing on the baseline too,
        // by index into `ran_checks`, and the baseline re-runs spent so far.
        let mut pre_existing: Vec<(usize, PreExistingFailures)> = Vec::new();
        let mut failure_baseline_runs = 0usize;
        for (position, (check, criterion)) in planned.iter().enumerate() {
            let scope = scopes.get(position).cloned().flatten();
            // Build output a check regenerates (a sitemap, a lockfile) must
            // not be mistaken for the worker's edits by a later checkpoint
            // commit: `record_build_side_effects` remembers what it dirtied.
            let started = std::time::Instant::now();
            let outcome =
                crate::agents::platform_extensions::orchestrator::record_build_side_effects(
                    &base_dir,
                    run_check_with_guard_policy(
                        check,
                        &base_dir,
                        timeout_secs,
                        login_path,
                        self.guard_completion,
                        &self.guard_read_only_paths,
                    ),
                )
                .await;
            let elapsed = started.elapsed();
            let unrunnable = match criterion {
                Some(_) if tolerate_unrunnable_criteria => {
                    unrunnable_criterion_reason(check, &outcome, timeout_secs)
                }
                _ => None,
            };
            if let (Some(index), Some(reason)) = (*criterion, unrunnable) {
                // AT2: a criterion whose run was classed `environment` (a
                // dependency it cannot import, a runner that refused to
                // start) is a dropped criterion, not one that "did not run".
                if unrunnable_criterion_is_environment(check, &outcome) {
                    criteria_records[index].status = CriterionStatus::Dropped;
                    criteria_records[index].reason = Some(format!(
                        "dropped: it cannot run in this environment ({reason})"
                    ));
                } else {
                    criteria_records[index].status = CriterionStatus::NotRun;
                    criteria_records[index].reason = Some(reason);
                }
                continue;
            }
            match outcome {
                CheckOutcome::Passed { output } => {
                    if let Some(index) = *criterion {
                        criteria_records[index].status = CriterionStatus::Passed;
                        criteria_records[index].reason = None;
                    }
                    ran_checks.push(check.clone());
                    passed_outputs.push(output);
                    ran_criteria.push(*criterion);
                    ran_scopes.push(scope);
                    ran_elapsed.push(elapsed);
                    continue;
                }
                CheckOutcome::Failed { exit_code, output } => {
                    // pytest exits 5 when it collected no tests — a fresh scaffold
                    // with no tests yet, not a real failure. Treat as no-checks so
                    // the model doesn't chase a phantom failure.
                    if is_no_tests_collected(check, exit_code) {
                        return no_checks_result(&format!(
                            "`{}` collected no tests (pytest exit 5) — there are no tests \
                             to run yet.",
                            check.label
                        ));
                    }
                    // jest/vitest exit 1 with "no tests found" when zero test files
                    // match — same empty-scaffold case as pytest exit 5.
                    if is_no_test_files_found(check, exit_code, &output) {
                        return no_checks_result(&format!(
                            "`{}` found no test files (the runner exited 1 with \"no tests \
                             found\") — there are no tests to run yet.",
                            check.label
                        ));
                    }
                    // A Guard completion run never replays candidate-authored
                    // checks against a baseline checkout. Any failed check is
                    // simply non-passing; the independent Guard gate can
                    // diagnose it under its own confined runner.
                    if self.guard_completion {
                        return fail_result(check, exit_code, &output);
                    }
                    // The program that ran (e.g. `python3`, `node`) was found and
                    // started, but a package it tried to import/require is not
                    // installed for THAT interpreter — a dependency-provisioning
                    // gap, not a defect in the code under test. See
                    // `missing_import_dependency`. 2026-09-29 (M1): only a
                    // package that is not part of this repository — a module
                    // the change itself broke is a code failure.
                    if let Some(dep) =
                        missing_external_dependency(&output, Some(base_dir.as_path()))
                    {
                        return environment_dependency_result(check, exit_code, &output, &dep);
                    }
                    // 2026-09-29 (M1): exit 126/127, a missing program or
                    // interpreter, a runner whose plugins could not load —
                    // ENVIRONMENT, never a code failure.
                    if let Some(reason) = environment_block_reason(
                        exit_code,
                        &output,
                        Some(check.program_name().as_str()),
                        Some(base_dir.as_path()),
                    ) {
                        let hint = rewrite_hint(check, &resolves);
                        return environment_blocked_result(
                            check,
                            exit_code,
                            &output,
                            &reason,
                            hint.as_deref(),
                        );
                    }
                    // Lane V2 (b14): the dispatch-time baseline record (X1) on
                    // the goal card already names the tests that fail before
                    // any edit; a check failing only on those needs no re-run
                    // (Django's whole-suite re-run never fit the 30 s cap).
                    if criterion.is_none()
                        && check_classification(check, &base_dir).class == CheckClass::Genuine
                    {
                        if let Some(session_id) = session_id {
                            if let Some(record) =
                                load_bound_goal_baseline(session_id, session_manager).await
                            {
                                if let Some(found) =
                                    pre_existing_from_baseline_record(&record, check, &output)
                                {
                                    pre_existing.push((ran_checks.len(), found));
                                    ran_checks.push(check.clone());
                                    passed_outputs.push(output);
                                    ran_criteria.push(*criterion);
                                    ran_scopes.push(scope);
                                    ran_elapsed.push(elapsed);
                                    continue;
                                }
                            }
                        }
                    }
                    // 2026-09-29 (b3 forensics, sphinx-10323): a genuine
                    // check that fails is re-run once on the baseline, so a
                    // failure that pre-dates the change is not reported as
                    // the worker's to fix.
                    let baseline_change = change.as_ref().filter(|_| {
                        criterion.is_none()
                            && discrimination_enabled()
                            && failure_baseline_runs < FAILURE_BASELINE_MAX_RUNS
                            && check_classification(check, &base_dir).class == CheckClass::Genuine
                    });
                    let Some(baseline_change) = baseline_change else {
                        return fail_result(check, exit_code, &output);
                    };
                    failure_baseline_runs += 1;
                    match failure_baseline(
                        check,
                        &base_dir,
                        baseline_change,
                        exit_code,
                        &output,
                        elapsed,
                        timeout_secs,
                        login_path,
                    )
                    .await
                    {
                        FailureBaseline::PreExisting(found) => {
                            pre_existing.push((ran_checks.len(), found));
                            ran_checks.push(check.clone());
                            passed_outputs.push(output);
                            ran_criteria.push(*criterion);
                            ran_scopes.push(scope);
                            ran_elapsed.push(elapsed);
                            continue;
                        }
                        other => {
                            return fail_result_against_baseline(
                                check,
                                exit_code,
                                &output,
                                Some(&other),
                            );
                        }
                    }
                }
                // 2026-09-29 (P3): a check cut off by its time box is NOT
                // RUN (`timed_out`), never a code failure.
                CheckOutcome::TimedOut => {
                    return timed_out_result(check, timeout_secs, scope.as_deref(), wall_bound);
                }
                // 2026-09-29 (M1): a check whose program is not on PATH could
                // not start — ENVIRONMENT, never an error to fix in code.
                CheckOutcome::ToolMissing => {
                    let reason = format!(
                        "`{}` was not found on PATH, so `{}` could not run",
                        check.program_name(),
                        check.label
                    );
                    let hint = rewrite_hint(check, &resolves);
                    return environment_blocked_result(check, None, "", &reason, hint.as_deref());
                }
                CheckOutcome::SpawnError(error) => {
                    return error_result(&format!("Could not run `{}`: {error}", check.label));
                }
            }
        }

        // R35b: every check that ran passed. A smoke-only run with no
        // acceptance-criteria probe to back it up is never reported as a
        // PASS (see `smoke_without_real_check` above) — report the honest
        // `NO_CHECKS_VERDICT` instead. Every other outcome (a real check
        // passed, or a probe stood in for the smoke check) is an unchanged,
        // genuine `pass_result`.
        match smoke_without_real_check {
            Some(reason) => no_checks_result(&reason),
            None => {
                let mut record = verification_record_for(
                    &ran_checks,
                    &ran_criteria,
                    &criteria_records,
                    &base_dir,
                );
                // S1e: the worker's own statement about reproducing the
                // reported behaviour, carried as given.
                record.reproduced = params.reproduced;
                for (index, scope) in ran_scopes.into_iter().enumerate() {
                    if let Some(entry) = record.checks.get_mut(index) {
                        entry.scope = scope;
                    }
                }
                // T1/T3: a check that failed only on pre-existing failures
                // keeps a state of its own; what the baseline run showed is
                // its discrimination (the same failures on both sides show
                // nothing), so it is not run against the baseline again.
                for (index, found) in pre_existing {
                    if let Some(entry) = record.checks.get_mut(index) {
                        let (verdict, detail) = found.discrimination();
                        entry.discriminates = verdict;
                        entry.discrimination_detail = Some(detail);
                        entry.pre_existing_failures = Some(found);
                    }
                }
                if let Some(change) = &change {
                    self.judge_checks_against_change(
                        &mut record,
                        &ran_checks,
                        &ran_elapsed,
                        &base_dir,
                        change,
                        session_id,
                        session_manager,
                        timeout_secs,
                        login_path,
                    )
                    .await;
                    judge_against_issue_observable(
                        &mut record,
                        &ran_checks,
                        &base_dir,
                        change,
                        session_id,
                        session_manager,
                        timeout_secs,
                        login_path,
                    )
                    .await;
                }
                pass_result_with_record(&ran_checks, &passed_outputs, &base_dir, record)
            }
        }
    }

    /// 2026-09-29 (b1 forensics): for every genuine check that passed, record
    /// whether it reaches the change (P1), whether the diff redefined it
    /// (P2), and whether it discriminates (P1): an earlier failing run of the
    /// same command before the worker's last edit counts; otherwise a fast
    /// check is re-run once with the changed files restored to the baseline.
    #[allow(clippy::too_many_arguments)]
    async fn judge_checks_against_change(
        &self,
        record: &mut VerificationRecord,
        ran_checks: &[Check],
        ran_elapsed: &[Duration],
        dir: &Path,
        change: &ChangeSet,
        session_id: Option<&str>,
        session_manager: Option<&crate::session::SessionManager>,
        timeout_secs: u64,
        login_path: Option<&str>,
    ) {
        // Only a live goal worker's own transcript is read (the same
        // in-memory registry check `load_bound_goal_acceptance_criteria`
        // makes before touching the database).
        let goal_worker_session = session_id.filter(|session_id| {
            crate::agents::platform_extensions::orchestrator::live_goal_worker_card_for_session(
                session_id,
            )
            .is_some()
        });
        let failing_before_an_edit = match goal_worker_session {
            Some(session_id) => commands_failing_before_an_edit(&transcript_events(
                &session_transcript_rows(session_id, session_manager).await,
            )),
            None => std::collections::HashSet::new(),
        };
        let mut baseline_runs = 0usize;
        for (index, check) in ran_checks.iter().enumerate() {
            let Some(entry) = record.checks.get_mut(index) else {
                continue;
            };
            if entry.class != CheckClass::Genuine {
                continue;
            }
            let (reaches, reach_detail) = evaluate_reach(check, dir, change);
            entry.reaches_change = reaches;
            entry.reach_detail = Some(reach_detail);
            entry.definition_changed = definition_change(check, dir, change);
            if entry.definition_changed.is_some() || entry.pre_existing_failures.is_some() {
                continue;
            }
            if reaches != ReachesChange::No
                && check_command_text(check)
                    .map(|command| normalized_command(&command))
                    .is_some_and(|command| failing_before_an_edit.contains(&command))
            {
                entry.discriminates = Discriminates::Yes;
                entry.discrimination_detail = Some(
                    "the same command failed earlier in this session, before the last edit, and \
                     passes now"
                        .to_string(),
                );
                if let Some(pattern) = mechanism_coupling(check, dir, change) {
                    entry.discriminates = Discriminates::MechanismCoupled;
                    entry.discrimination_detail = Some(format!(
                        "it failed before the last edit and passes now, but its source {pattern}"
                    ));
                }
                continue;
            }
            let elapsed = ran_elapsed.get(index).copied().unwrap_or_default();
            let eligible = discrimination_enabled()
                && reaches != ReachesChange::No
                && baseline_runs < DISCRIMINATION_MAX_RUNS
                && elapsed < Duration::from_secs(DISCRIMINATION_MAX_CHECK_SECS);
            if !eligible {
                if elapsed >= Duration::from_secs(DISCRIMINATION_MAX_CHECK_SECS) {
                    entry.discrimination_detail = Some(format!(
                        "not re-run on the baseline: it took {}s (the limit is {}s)",
                        elapsed.as_secs(),
                        DISCRIMINATION_MAX_CHECK_SECS
                    ));
                }
                continue;
            }
            baseline_runs += 1;
            // The baseline run gets the time the passing run took, doubled,
            // with a floor, and never more than the check's own time box.
            let budget = (elapsed.as_secs() * 2 + 10).min(DISCRIMINATION_MAX_CHECK_SECS * 2);
            let budget = if timeout_secs > 0 {
                budget.min(timeout_secs)
            } else {
                budget
            };
            let (verdict, detail) =
                baseline_discrimination(check, dir, change, budget, login_path).await;
            entry.discriminates = verdict;
            entry.discrimination_detail = Some(detail);
        }
    }
}

/// Lane V1: why a criterion probe run beside an explicit command could not
/// actually check anything — the tool is missing, it timed out or could not
/// start, its interpreter lacks a dependency, or it collected no tests. Such a
/// criterion is reported as not run, by name, instead of failing the whole
/// call; `None` when the probe really ran (pass or genuine failure).
fn unrunnable_criterion_reason(
    check: &Check,
    outcome: &CheckOutcome,
    timeout_secs: u64,
) -> Option<String> {
    match outcome {
        CheckOutcome::Passed { .. } => None,
        CheckOutcome::Failed { exit_code, output } => {
            if is_no_tests_collected(check, *exit_code)
                || is_no_test_files_found(check, *exit_code, output)
            {
                return Some("it collected no tests".to_string());
            }
            // A probe runs through the shell, so a missing program is the
            // shell's 127 (126: found but not executable), never ToolMissing.
            if matches!(exit_code, Some(126) | Some(127)) {
                return Some(format!(
                    "its command could not be started (shell exit {})",
                    exit_code.unwrap_or_default()
                ));
            }
            if let Some(dep) = missing_import_dependency(output) {
                return Some(format!(
                    "its interpreter or runtime cannot import `{dep}` (an environment gap)"
                ));
            }
            // 2026-09-29 (M1): the same environment shapes verify itself
            // reports as ENVIRONMENT (a missing program, a runner whose
            // plugins could not load).
            environment_block_reason(
                *exit_code,
                output,
                Some(check.program_name().as_str()),
                None,
            )
        }
        CheckOutcome::TimedOut => Some(format!(
            "timed_out: it did not finish within its {timeout_secs}s time box (not a code failure)"
        )),
        CheckOutcome::ToolMissing => {
            Some(format!("`{}` was not found on PATH", check.program_name()))
        }
        CheckOutcome::SpawnError(error) => Some(format!("it could not start: {error}")),
    }
}

/// AT2: whether a criterion probe that could not run failed for an
/// environment reason: its interpreter cannot import a dependency, or its
/// runner refused to start ([`environment_block_reason`]). A missing program
/// (shell 126/127, tool not on PATH), a timeout and "collected no tests" are
/// not included: they keep their "not run" status.
fn unrunnable_criterion_is_environment(check: &Check, outcome: &CheckOutcome) -> bool {
    let CheckOutcome::Failed { exit_code, output } = outcome else {
        return false;
    };
    if is_no_tests_collected(check, *exit_code)
        || is_no_test_files_found(check, *exit_code, output)
        || matches!(exit_code, Some(126) | Some(127))
    {
        return false;
    }
    missing_import_dependency(output).is_some()
        || environment_block_reason(
            *exit_code,
            output,
            Some(check.program_name().as_str()),
            None,
        )
        .is_some()
}

/// R35b: the honest verdict text for "detection left nothing but a
/// syntax-only smoke check, and none of the `unparsed` supplied acceptance
/// criteria (explicit, or R21c-b's bound-goal fallback) compiled into a
/// mechanically-checkable probe" — the sole remaining path that used to let
/// `pass_result` score a smoke-only run as a PASS (X-verify-2/R21c/A32 root
/// cause 2). `unparsed` is `0` when no criteria were supplied at all (still
/// honestly "nothing to run"), matching [`NO_CHECKS_VERDICT`]'s own contract:
/// neither a pass nor a fail, just an honest account of what was tried.
fn no_real_checks_reason(unparsed: usize) -> String {
    format!(
        "no executable checks derived from the supplied criteria ({unparsed} unparsed); run \
         the test suite or name a check"
    )
}

impl Default for VerifyTool {
    fn default() -> Self {
        Self::new()
    }
}

/// Resolve the directory to verify: an absolute `path` as-is, a relative `path`
/// against the working dir, or the working dir itself.
fn resolve_dir(working_dir: Option<&Path>, path: Option<&str>) -> PathBuf {
    let base = working_dir
        .map(Path::to_path_buf)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."));
    match path {
        Some(path) => {
            let candidate = Path::new(path);
            if candidate.is_absolute() {
                candidate.to_path_buf()
            } else {
                base.join(candidate)
            }
        }
        None => base,
    }
}

/// Return the pool belonging to the extension's session manager, falling
/// back to the process singleton for standalone `VerifyTool::new()` callers.
async fn bound_goal_pool(
    session_manager: Option<&crate::session::SessionManager>,
) -> Option<sqlx::Pool<sqlx::Sqlite>> {
    match session_manager {
        Some(manager) => manager.pool_clone().await.ok(),
        None => crate::session::SessionManager::instance()
            .pool_clone()
            .await
            .ok(),
    }
}

/// R21c-b: when a worker calls `verify` without `acceptance_criteria`, load
/// its bound goal card's own criteria so a cheap model — which will not
/// reliably think to pass the param itself — still gets probe checks for a
/// manifestless goal. The goal-worker registry avoids a DB round trip for
/// interactive sessions and candidates. A missing card, DB error, or empty
/// criteria remains a best-effort enrichment and leaves ordinary verify
/// behavior unchanged.
async fn load_bound_goal_acceptance_criteria(
    session_id: &str,
    session_manager: Option<&crate::session::SessionManager>,
) -> Option<Vec<String>> {
    let card_id =
        crate::agents::platform_extensions::orchestrator::live_goal_worker_card_for_session(
            session_id,
        )?;
    let pool = bound_goal_pool(session_manager).await?;
    let card = match crate::cards::get_card(&pool, &card_id).await {
        Ok(Some(card)) => card,
        _ => return None,
    };
    let criteria: Vec<String> = card
        .metadata_json
        .get("acceptance_criteria")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if criteria.is_empty() {
        None
    } else {
        Some(criteria)
    }
}

/// AG1 (b7 forensics): the bound goal's id and its original task text (the
/// contract the reviewer also gets), read like
/// [`load_bound_goal_acceptance_criteria`]. `None` on any failure or when the
/// session is not a live goal worker; the caller then judges nothing.
async fn load_bound_goal_task_text(
    session_id: &str,
    session_manager: Option<&crate::session::SessionManager>,
) -> Option<(String, String)> {
    let card_id =
        crate::agents::platform_extensions::orchestrator::live_goal_worker_card_for_session(
            session_id,
        )?;
    let pool = bound_goal_pool(session_manager).await?;
    let card = match crate::cards::get_card(&pool, &card_id).await {
        Ok(Some(card)) => card,
        _ => return None,
    };
    let text = crate::agents::platform_extensions::orchestrator::goal_task_contract_text(
        &card.metadata_json,
    )?;
    Some((card_id, text))
}

/// Lane V2: the bound goal card's dispatch-time `baseline_tests` record (X1),
/// read like [`load_bound_goal_task_text`]. `None` on any failure or when the
/// card carries no readable record.
async fn load_bound_goal_baseline(
    session_id: &str,
    session_manager: Option<&crate::session::SessionManager>,
) -> Option<crate::agents::platform_extensions::baseline_tests::BaselineTests> {
    let card_id =
        crate::agents::platform_extensions::orchestrator::live_goal_worker_card_for_session(
            session_id,
        )?;
    let pool = bound_goal_pool(session_manager).await?;
    let card = match crate::cards::get_card(&pool, &card_id).await {
        Ok(Some(card)) => card,
        _ => return None,
    };
    crate::agents::platform_extensions::baseline_tests::BaselineTests::from_card_metadata(
        &card.metadata_json,
    )
}

/// Lane V2: the runner name the X1 baseline record uses (`runner`) for a
/// check, from its label: `pytest` (also `python -m pytest`), `runtests`,
/// `cargo`, `go`. `None` for anything else, which never matches a record.
fn baseline_runner_of_check(check: &Check) -> Option<&'static str> {
    let words: Vec<&str> = check.label.split_whitespace().collect();
    let first = program_base(words.first()?);
    if first == "pytest" || first == "py.test" {
        Some("pytest")
    } else if is_python_interpreter(&first) {
        if words.get(1) == Some(&"-m") && words.get(2) == Some(&"pytest") {
            Some("pytest")
        } else if matches!(
            words.get(1),
            Some(&"tests/runtests.py") | Some(&"runtests.py")
        ) {
            Some("runtests")
        } else {
            None
        }
    } else if first == "cargo" {
        Some("cargo")
    } else if first == "go" {
        Some("go")
    } else {
        None
    }
}

/// `source` of a [`PreExistingFailures`] read from the X1 baseline record.
const PRE_EXISTING_SOURCE_RECORD: &str = "baseline_record";
/// `source` of one found by re-running the check on the baseline.
const PRE_EXISTING_SOURCE_RERUN: &str = "rerun";

/// Lane V2 (pure): the failures of `output` that all fail in the dispatch-time
/// baseline `record` (status `ok`, same runner as `check`). `None` unless the
/// output names its failing tests and EVERY one is in the record's set: a
/// failure the record does not hold may be new, so the caller falls back to
/// the baseline re-run for the truth.
fn pre_existing_from_baseline_record(
    record: &crate::agents::platform_extensions::baseline_tests::BaselineTests,
    check: &Check,
    output: &str,
) -> Option<PreExistingFailures> {
    if !record.is_ok() || baseline_runner_of_check(check)? != record.runner {
        return None;
    }
    let ids = failing_test_ids(output);
    if ids.is_empty() {
        return None;
    }
    let split = crate::agents::platform_extensions::baseline_tests::newly_failing(
        record,
        &ids.iter().cloned().collect::<Vec<_>>(),
    );
    if !split.comparable || !split.new.is_empty() {
        return None;
    }
    Some(PreExistingFailures {
        count: split.pre_existing.len(),
        ids: split.pre_existing,
        fixed_by_change: Vec::new(),
        rule: Some(RULE_IN_BASELINE_RECORD.to_string()),
        source: Some(PRE_EXISTING_SOURCE_RECORD.to_string()),
    })
}

/// The rule that called a failure pre-existing from the X1 record.
const RULE_IN_BASELINE_RECORD: &str =
    "the test failed in the dispatch-time baseline record, before any edit";

/// Most related test labels a detected `runtests.py` check is scoped to.
const DETECTED_SCOPE_MAX_LABELS: usize = 4;

/// Lane V2 (b14, django-11790; 13,026 tests, 266-334 s a run, three runs in
/// one attempt, never a verified pass): a detected bare `python
/// tests/runtests.py` scoped to the labels related to `hint` (the changed
/// paths) by the X1 baseline's own rules, capped at
/// [`DETECTED_SCOPE_MAX_LABELS`]; the scoped command is the one that runs and
/// is reported. `None` (the whole suite runs, as before) when the check is
/// not a bare runtests check or nothing related is found. A bare `pytest` is
/// scoped by [`scope_bare_check`].
fn scope_detected_runtests(check: &Check, dir: &Path, hint: &[String]) -> Option<(Check, String)> {
    let Exec::Direct { program, args } = &check.exec else {
        return None;
    };
    if !is_python_interpreter(&program_base(program))
        || args.len() != 1
        || !matches!(args[0].as_str(), "tests/runtests.py" | "runtests.py")
    {
        return None;
    }
    // The directories directly under `tests/`, as the baseline reads them.
    let mut files: Vec<String> = std::fs::read_dir(dir.join("tests"))
        .ok()?
        .flatten()
        .filter(|entry| entry.path().is_dir())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .map(|name| format!("tests/{name}/_"))
        .collect();
    files.sort();
    let labels = crate::agents::platform_extensions::baseline_tests::scoped_check_selection(
        &check.label,
        hint,
        &files,
        DETECTED_SCOPE_MAX_LABELS,
    )?;
    if labels.is_empty() {
        return None;
    }
    let mut new_args = args.clone();
    new_args.extend(labels.iter().cloned());
    let scoped = Check {
        is_smoke: check.is_smoke,
        ..Check::direct_owned(program, new_args)
    };
    let note = format!(
        "scoped from `{}` to the related test label(s): {}",
        check.label,
        labels.join(", ")
    );
    Some((scoped, note))
}

/// Most test files read to match a check against the issue's entry points.
const ENTRY_POINT_MAX_TEST_FILES: usize = 25;

/// AG2: everything a check's run can be told to call — its command (heredoc
/// bodies included), the inline code it runs, the script it runs, the test
/// files it names — and whether that is all of it (`false` when the runner
/// collects tests on its own or names more files than are read). `None` when
/// nothing but the bare command could be read.
fn check_reference_texts(check: &Check, dir: &Path) -> Option<(Vec<String>, bool)> {
    let read = |path: &Path| -> Option<String> {
        std::fs::metadata(path)
            .ok()
            .filter(|m| m.len() <= MECHANISM_SOURCE_MAX_BYTES)?;
        std::fs::read_to_string(path).ok()
    };
    let mut texts: Vec<String> = check_command_text(check).into_iter().collect();
    // Inline code (a heredoc, `-c`, `-e`) is part of the command text itself.
    let mut readable = texts.iter().any(|command| {
        command.contains("<<")
            || command
                .split_whitespace()
                .any(|word| matches!(word, "-c" | "-e" | "--eval" | "-p"))
    });
    let mut complete = true;
    let (invocations, sources) = check_invocations(check, dir);
    for source in &sources {
        if let DefinitionSource::TestFile(path) | DefinitionSource::ShellScript(path) = source {
            match read(path.as_path()) {
                Some(text) => {
                    texts.push(text);
                    readable = true;
                }
                None => complete = false,
            }
        }
    }
    for invocation in &invocations {
        match reach_target(invocation, dir) {
            Some(ReachTarget::Code(code)) => {
                texts.push(code);
                readable = true;
            }
            Some(ReachTarget::Script(path)) => match read(path.as_path()) {
                Some(text) => {
                    texts.push(text);
                    readable = true;
                }
                None => complete = false,
            },
            Some(ReachTarget::Tests { files, collected }) => {
                if collected || files.len() > ENTRY_POINT_MAX_TEST_FILES {
                    complete = false;
                }
                for file in files.iter().take(ENTRY_POINT_MAX_TEST_FILES) {
                    if let Some(text) = read(file.as_path()) {
                        texts.push(text);
                        readable = true;
                    }
                }
            }
            Some(ReachTarget::Unknown(_)) | None => {}
        }
    }
    readable.then_some((texts, complete))
}

fn append_discrimination_detail(entry: &mut CheckRecord, text: &str) {
    entry.discrimination_detail = Some(match entry.discrimination_detail.take() {
        Some(detail) => format!("{detail}; {text}"),
        None => text.to_string(),
    });
}

/// AG2: a check that discriminates ([`Discriminates::Yes`]) stays so only when
/// its command or source references an entry point the issue names. One that
/// references none, while the issue names some, is
/// [`Discriminates::OffTarget`]. An issue that names none leaves today's rule
/// and says so; a check whose source cannot be read is left as it was, and
/// says so.
fn apply_entry_point_rule(
    record: &mut VerificationRecord,
    ran_checks: &[Check],
    dir: &Path,
    observable: &IssueObservable,
) {
    for (index, check) in ran_checks.iter().enumerate() {
        let Some(entry) = record.checks.get_mut(index) else {
            continue;
        };
        if entry.discriminates != Discriminates::Yes {
            continue;
        }
        if observable.entry_points.is_empty() {
            append_discrimination_detail(entry, ISSUE_NAMES_NO_ENTRY_POINT);
            continue;
        }
        let Some((texts, complete)) = check_reference_texts(check, dir) else {
            append_discrimination_detail(
                entry,
                "the check's source could not be read to match the issue's entry points",
            );
            continue;
        };
        let referenced = referenced_entry_points(&texts, &observable.entry_points);
        if !referenced.is_empty() {
            append_discrimination_detail(
                entry,
                &format!(
                    "it exercises the issue's entry point(s) {}",
                    referenced
                        .iter()
                        .map(|n| format!("`{n}`"))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            );
        } else if complete {
            entry.discriminates = Discriminates::OffTarget;
            entry.discrimination_detail = Some(off_target_detail(observable));
        } else {
            append_discrimination_detail(
                entry,
                "the host read only part of what the check runs, so it could not tell whether it \
                 exercises the issue's entry points",
            );
        }
    }
}

/// AG3: one side of the reproducer run, as [`judge_reproducer_runs`] reads it.
fn reproducer_side(outcome: CheckOutcome) -> ReproducerSide {
    match outcome {
        CheckOutcome::Passed { output } => ReproducerSide::Completed { ok: true, output },
        CheckOutcome::Failed {
            exit_code: None, ..
        } => ReproducerSide::Unusable(
            "it terminated without a normal exit status (signal)".to_string(),
        ),
        CheckOutcome::Failed { output, .. } => ReproducerSide::Completed { ok: false, output },
        CheckOutcome::TimedOut => ReproducerSide::Unusable("it timed out".to_string()),
        CheckOutcome::ToolMissing => {
            ReproducerSide::Unusable("its interpreter is not installed".to_string())
        }
        CheckOutcome::SpawnError(error) => ReproducerSide::Unusable(error),
    }
}

/// Removes the scratch test file a runner-run reproducer wrote, however the
/// run ends.
struct ScratchReproducerFile(PathBuf);

impl Drop for ScratchReproducerFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// AG3: run the issue's own reproducer (the first fenced snippet the host can
/// run) with the change and with the changed files at the baseline, within
/// the same time box a baseline check gets, and remember the comparison for
/// the goal's review. Bounded per goal ([`claim_issue_reproducer_run`]); a
/// snippet the host will not run is recorded and skipped.
async fn run_issue_reproducer(
    goal_id: &str,
    observable: &IssueObservable,
    dir: &Path,
    change: &ChangeSet,
    timeout_secs: u64,
    login_path: Option<&str>,
) {
    if observable.reproducers.is_empty() {
        return;
    }
    let Some((snippet, command)) = observable
        .reproducers
        .iter()
        .find_map(|s| reproducer_command(s).ok().map(|c| (s, c)))
    else {
        let why = observable
            .reproducers
            .iter()
            .find_map(|s| reproducer_command(s).err())
            .unwrap_or_default();
        note_issue_reproducer_result(goal_id, IssueReproducerRecord::not_run(why));
        return;
    };
    // A snippet that only defines things prints nothing and exits 0 however
    // the code behaves, so it is never run directly: through the project's
    // test runner when there is one, otherwise not at all.
    let pytest_available = snippet.lang == SnippetLang::Python
        && snippet_shape(snippet) == SnippetShape::DefinesTests
        && pytest_importable(dir, login_path);
    let plan = plan_reproducer_run(snippet, pytest_available);
    if let ReproducerPlan::NotRun(why) = &plan {
        note_issue_reproducer_result(goal_id, IssueReproducerRecord::not_run(why.clone()));
        return;
    }
    let before = super::issue_observable::reproducer_candidate_hash(dir);
    if !claim_issue_reproducer_run_at_candidate(goal_id, before.as_deref()) {
        return;
    }
    let budget = if timeout_secs > 0 {
        timeout_secs.min(DISCRIMINATION_MAX_CHECK_SECS)
    } else {
        DISCRIMINATION_MAX_CHECK_SECS
    };
    let mut record = match plan {
        ReproducerPlan::Runner {
            file,
            program,
            args,
            label,
        } => {
            let path = dir.join(file);
            if path.exists() {
                IssueReproducerRecord::not_run(format!(
                    "`{file}` already exists in the worktree, so the reproducer was not written"
                ))
            } else if let Err(error) = std::fs::write(&path, format!("{}\n", snippet.code)) {
                IssueReproducerRecord::not_run(format!(
                    "the reproducer's scratch test file could not be written: {error}"
                ))
            } else {
                let _scratch = ScratchReproducerFile(path);
                let check = Check::direct_owned(&program, args);
                let current = run_check(&check, dir, budget, login_path).await;
                match run_check_on_baseline(&check, dir, change, budget, login_path).await {
                    Ok((baseline, _)) => judge_runner_reproducer_runs(
                        snippet.lang,
                        &label,
                        reproducer_side(baseline),
                        reproducer_side(current),
                    ),
                    Err(why) => IssueReproducerRecord::not_run(format!(
                        "the baseline for the issue's reproducer could not be set up: {why}"
                    )),
                }
            }
        }
        _ => {
            let check = Check::shell(&command);
            let current = run_check(&check, dir, budget, login_path).await;
            match run_check_on_baseline(&check, dir, change, budget, login_path).await {
                Ok((baseline, _)) => judge_reproducer_runs(
                    snippet.lang,
                    reproducer_side(baseline),
                    reproducer_side(current),
                ),
                Err(why) => IssueReproducerRecord::not_run(format!(
                    "the baseline for the issue's reproducer could not be set up: {why}"
                )),
            }
        }
    };
    record.bind_candidate_run(
        before,
        super::issue_observable::reproducer_candidate_hash(dir),
    );
    tracing::info!(
        goal_id = %goal_id,
        status = ?record.status,
        "verify: ran the issue's own reproducer with and without the change",
    );
    note_issue_reproducer_result(goal_id, record);
}

/// Worker-ended finalization uses the existing bounded runners. The caller
/// must first establish that this checkout is the clean committed candidate.
/// Baseline discovery deliberately stays in the goal's branch worktree rather
/// than inferring a seed from a detached candidate's HEAD.
pub(crate) async fn finalize_reproducer_evidence(goal_id: &str, task: &str, dir: &Path) {
    if discrimination_enabled() {
        if let Some(change) = change_set(dir) {
            run_issue_reproducer(
                goal_id,
                &extract_issue_observable(task),
                dir,
                &change,
                DISCRIMINATION_MAX_CHECK_SECS,
                None,
            )
            .await;
        }
    }
    crate::agents::platform_extensions::reproduce_step::on_finalize(goal_id, dir).await;
}

/// X2b: one run of a generated reproducer, as the step's validation reads it.
fn generated_observation(outcome: CheckOutcome) -> RunObservation {
    match outcome {
        CheckOutcome::Passed { output } => RunObservation {
            end: RunEnd::Exited(Some(0)),
            output,
        },
        CheckOutcome::Failed { exit_code, output } => RunObservation {
            end: RunEnd::Exited(exit_code),
            output,
        },
        CheckOutcome::TimedOut => RunObservation {
            end: RunEnd::TimedOut,
            output: String::new(),
        },
        CheckOutcome::ToolMissing => RunObservation {
            end: RunEnd::Unavailable("its interpreter is not installed".to_string()),
            output: String::new(),
        },
        CheckOutcome::SpawnError(error) => RunObservation {
            end: RunEnd::Unavailable(error),
            output: String::new(),
        },
    }
}

/// X2b: run a generated reproducer's shell `command` in `dir` as it is now (a
/// candidate tip, or the seed before the worker has edited), within
/// `timeout_secs`.
pub(crate) async fn run_generated_reproducer(
    dir: &Path,
    command: &str,
    timeout_secs: u64,
    login_path: Option<&str>,
) -> RunObservation {
    let check = Check::shell(command);
    generated_observation(run_check(&check, dir, timeout_secs, login_path).await)
}

/// X2b: run a generated reproducer with the worker's changed source files
/// restored to the baseline (the seed), for a reproducer whose seed run could
/// not be made before the worker edited. Nothing changed yet means the tree
/// IS the seed and the command runs as it is. `Err` when the baseline could
/// not be set up (the scratch file is never one of the files restored).
pub(crate) async fn run_generated_reproducer_on_baseline(
    dir: &Path,
    command: &str,
    timeout_secs: u64,
    login_path: Option<&str>,
) -> Result<RunObservation, String> {
    let Some(change) = change_set(dir) else {
        return Ok(run_generated_reproducer(dir, command, timeout_secs, login_path).await);
    };
    let check = Check::shell(command);
    let (outcome, _) =
        run_check_on_baseline(&check, dir, &change, timeout_secs, login_path).await?;
    Ok(generated_observation(outcome))
}

/// AG1-AG3: judge the passing checks, and run the issue's reproducer, against
/// what the bound goal's task text says the issue observes. A no-op for a
/// session that is not a live goal worker.
#[allow(clippy::too_many_arguments)]
async fn judge_against_issue_observable(
    record: &mut VerificationRecord,
    ran_checks: &[Check],
    dir: &Path,
    change: &ChangeSet,
    session_id: Option<&str>,
    session_manager: Option<&crate::session::SessionManager>,
    timeout_secs: u64,
    login_path: Option<&str>,
) {
    let Some(session_id) = session_id else {
        return;
    };
    let Some((goal_id, task_text)) = load_bound_goal_task_text(session_id, session_manager).await
    else {
        return;
    };
    let observable = extract_issue_observable(&task_text);
    apply_entry_point_rule(record, ran_checks, dir, &observable);
    if discrimination_enabled() {
        run_issue_reproducer(&goal_id, &observable, dir, change, timeout_secs, login_path).await;
    }
    // X2b: a generated reproducer waits for a tip to run at (and, when the
    // bootstrap was pending at dispatch, for its second chance to be made).
    crate::agents::platform_extensions::reproduce_step::on_verify(&goal_id, dir, login_path).await;
}

// --- detection (pure over the directory's marker files) ---------------------

/// Detect the ordered check command(s) for the project rooted at `dir`, with
/// no login-shell PATH available. Equivalent to
/// [`detect_checks_with_login_path`] with `login_path: None` — every caller
/// outside this module's own tests only ever needs labels
/// ([`detect_check_labels`]), never a real run, so `None` here changes
/// nothing they observe.
fn detect_checks(dir: &Path) -> Result<DetectOutcome, String> {
    detect_checks_with_login_path(dir, None)
}

/// Lane R64a: the same detection [`detect_checks`] always did, plus the
/// login-shell PATH so the manifestless-Python branch can probe for a real
/// test runner ([`pytest_importable`]) on the SAME `python3` a check would
/// actually run under (R62b: `verify`'s own child processes already get this
/// PATH via [`super::shell::child_process_env`] — this lane extends it to
/// detection's own probing, not just execution).
/// Precedence is language-native first (unambiguous), then a Makefile fallback.
/// Returns an actionable `Err` when nothing runnable is found so the caller can
/// surface it instead of silently doing nothing.
fn detect_checks_with_login_path(
    dir: &Path,
    login_path: Option<&str>,
) -> Result<DetectOutcome, String> {
    if dir.join("Cargo.toml").exists() {
        // `cargo test` compiles first, so it catches build errors and test
        // failures in one command.
        return Ok(DetectOutcome::Checks(vec![Check::direct(
            "cargo",
            &["test"],
        )]));
    }
    if dir.join("go.mod").exists() {
        return Ok(DetectOutcome::Checks(vec![
            Check::direct("go", &["build", "./..."]),
            Check::direct("go", &["test", "./..."]),
        ]));
    }
    if dir.join("package.json").exists() {
        // Lane V1 (b12: Django ships a `package.json` for its JS assets): a
        // Python runner beside the Node manifest is returned too, Node first,
        // so a Python goal still has a Python check. Callers choose by
        // ecosystem (`ecosystem_pick`, lanes X5a/X5b).
        let node = node_checks(dir);
        return match python_runner_check(dir) {
            Some(python) => match node {
                Ok(DetectOutcome::Checks(mut checks)) => {
                    checks.push(python);
                    Ok(DetectOutcome::Checks(checks))
                }
                _ => Ok(DetectOutcome::Checks(vec![python])),
            },
            None => node,
        };
    }
    // A Python project marker alone is not evidence pytest is the test
    // runner — `requirements.txt`/`setup.py`/etc. exist on plenty of Python
    // projects that use `unittest`, a bespoke runner, or nothing yet.
    // Confidently proposing pytest anyway is how a bare-assert test module
    // with a `sys.exit()` at import time (a real shape seen live) ends in a
    // 40-line pytest INTERNALERROR instead of an actionable result. Only
    // commit to pytest when the project actually declares it.
    if let Some(python) = python_runner_check(dir) {
        return Ok(DetectOutcome::Checks(vec![python]));
    }
    if let Some(target) = makefile_check_target(dir) {
        return Ok(DetectOutcome::Checks(vec![Check::direct(
            "make",
            &[target.as_str()],
        )]));
    }
    // Manifestless shapes: no Cargo/go/npm/Python/Makefile marker at all (or a
    // Python marker with no pytest evidence), but a single runnable file or an
    // obviously-a-test file is sitting right there. Run THAT, directly, with
    // the right runtime — never guess at a framework that might not even be
    // installed, and never require a manifest just to run one script.
    match manifestless_checks(dir, login_path) {
        Ok(Some(checks)) => return Ok(DetectOutcome::Checks(checks)),
        Ok(None) => {}
        // Lane R64a: a manifestless Python test file that DEFINES tests but
        // has no runner, and for which neither `pytest` nor a usable
        // `unittest.TestCase` runner is available — report this honestly as
        // NO CHECKS rather than falling back to the vacuous plain-script run
        // R62b-2 had to flag after the fact (dschat r63 s6
        // `select-named-check-uses-verify-tool`).
        Err(reason) => return Ok(DetectOutcome::NoChecksConfigured(reason)),
    }
    Err(
        "Could not detect the project type (looked for Cargo.toml, go.mod, \
         package.json, a Python project marker, or a Makefile with a test/check \
         target). Pass an explicit `command` to run this project's checks."
            .to_string(),
    )
}

/// The ordered check-command labels `detect_checks` would run for `dir`
/// (e.g. `["cargo test"]`), exposed for callers outside this module that need
/// to ground a claim in what this repo can actually verify (Z1, harness loop
/// Round C — `decompose_roadmap`'s acceptance criteria previously referenced
/// a command or file this repo does not have; see
/// `orchestrator::RepoFacts`). Deliberately the same detector `verify` itself
/// runs, so the two surfaces cannot drift apart. Empty when nothing could be
/// detected — the caller decides how to degrade, never guesses a command
/// here.
pub(crate) fn detect_check_labels(dir: &Path) -> Vec<String> {
    match detect_checks(dir) {
        Ok(DetectOutcome::Checks(checks)) => checks.into_iter().map(|c| c.label).collect(),
        Ok(DetectOutcome::NoChecksConfigured(_)) | Err(_) => Vec::new(),
    }
}

/// Lane V1 (b12: Django): the repository's own unittest-based runner script,
/// `tests/runtests.py` (or a root `runtests.py`), when it is a file. Django
/// declares no pytest marker, so without this a Django checkout had no Python
/// check at all.
pub(crate) fn runtests_script(dir: &Path) -> Option<&'static str> {
    ["tests/runtests.py", "runtests.py"]
        .into_iter()
        .find(|rel| dir.join(rel).is_file())
}

/// Lane V1: the Python family's one check, in order: `pytest` when the
/// project declares it (marker file AND a Python project marker), else
/// `python <runtests.py>` ([`runtests_script`]), else none (today's
/// manifestless handling then applies).
fn python_runner_check(dir: &Path) -> Option<Check> {
    let has_marker = PYTHON_MARKERS
        .iter()
        .any(|marker| dir.join(marker).exists());
    if has_marker && has_pytest_marker(dir) {
        return Some(Check::direct("pytest", &[]));
    }
    runtests_script(dir).map(|script| Check::direct("python", &[script]))
}

/// True when the project actually declares pytest as its test runner:
/// `pytest.ini`, a `[tool.pytest...]` table in `pyproject.toml`, or a
/// `conftest.py` anywhere at the root. A bare Python marker
/// (`requirements.txt`, `setup.py`, ...) is not enough on its own.
fn has_pytest_marker(dir: &Path) -> bool {
    if dir.join("pytest.ini").exists() || dir.join("conftest.py").exists() {
        return true;
    }
    let declares = |file: &str, table: &str| {
        std::fs::read_to_string(dir.join(file))
            .map(|content| content.contains(table))
            .unwrap_or(false)
    };
    // 2026-09-29 (M2): `setup.cfg`'s `[tool:pytest]` and `tox.ini`'s
    // `[pytest]` declare pytest just as plainly (sphinx uses the former).
    declares("pyproject.toml", "[tool.pytest")
        || declares("setup.cfg", "[tool:pytest]")
        || declares("tox.ini", "[pytest]")
}

/// A file name that is obviously a test/check file by naming convention,
/// independent of any manifest: `test_*.py`, `*_test.py`, `check.*`,
/// `test*.mjs`, or anything with a `.test.` segment (`foo.test.js`).
fn is_test_like_filename(name: &str) -> bool {
    if name.starts_with("check.") {
        return true;
    }
    if name.ends_with(".py") {
        return name.starts_with("test_") || name.ends_with("_test.py");
    }
    if name.starts_with("test") && name.ends_with(".mjs") {
        return true;
    }
    name.contains(".test.")
}

/// The path (relative to `dir` when possible) of the first manifestless test
/// file found: preferring a `tests/` directory's own matches, falling back to
/// the project root. Entries are sorted so the result is deterministic.
fn find_manifestless_test_file(dir: &Path) -> Option<PathBuf> {
    let matches_in = |scan_dir: &Path| -> Vec<PathBuf> {
        let mut found: Vec<PathBuf> = std::fs::read_dir(scan_dir)
            .map(|entries| {
                entries
                    .flatten()
                    .map(|entry| entry.path())
                    .filter(|path| {
                        path.is_file()
                            && path
                                .file_name()
                                .and_then(|n| n.to_str())
                                .is_some_and(is_test_like_filename)
                    })
                    .collect()
            })
            .unwrap_or_default();
        found.sort();
        found
    };

    let tests_dir = dir.join("tests");
    let candidates = if tests_dir.is_dir() {
        matches_in(&tests_dir)
    } else {
        Vec::new()
    };
    let candidates = if candidates.is_empty() {
        matches_in(dir)
    } else {
        candidates
    };
    candidates.into_iter().next()
}

/// `path` made relative to `dir` for a clean, non-absolute check label —
/// falls back to the path as given when it is not actually under `dir`.
fn relative_to(dir: &Path, path: &Path) -> String {
    path.strip_prefix(dir)
        .unwrap_or(path)
        .to_string_lossy()
        .into_owned()
}

/// The direct-run command for a manifestless file, chosen by extension.
/// `Ok(None)` for an extension with no safe default runtime (the caller falls
/// back to the single-file heuristics below). `Err` only for a `.py` file
/// that is pytest-style (see [`python_test_file_check`]) but has no runner
/// this machine can actually execute — the caller reports that honestly
/// rather than falling back to a script run that would silently pass without
/// running a single test (Lane R64a).
fn direct_run_check(
    dir: &Path,
    path: &Path,
    login_path: Option<&str>,
) -> Result<Option<Check>, String> {
    let rel = relative_to(dir, path);
    match path.extension().and_then(|e| e.to_str()) {
        Some("py") => python_test_file_check(dir, &rel, login_path).map(Some),
        Some("mjs") | Some("js") => Ok(Some(Check::direct_owned("node", vec![rel]))),
        _ => Ok(None),
    }
}

/// Every file directly in `dir` (non-recursive) whose extension is `ext`.
fn files_with_extension(dir: &Path, ext: &str) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| {
                    path.is_file() && path.extension().and_then(|e| e.to_str()) == Some(ext)
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The manifestless-project fallback: no Cargo/go/npm/Python/Makefile check
/// applies, but the directory shape still has something obviously runnable.
/// Tried in order: (a) a `tests/`-dir or test-named file, run directly; (b) a
/// single lone `.py` file, syntax-smoke-checked (never run — it might not be
/// a script meant to execute cleanly on its own); (c) a single lone `.mjs`/
/// `.js` file, syntax-checked the same way. `Ok(None)` when none of these
/// shapes match, so the caller's actionable "could not detect" error still
/// fires. `Err` when (a) found a pytest-style test file with no runner this
/// machine can execute (Lane R64a; see [`direct_run_check`]) — never silently
/// falls through to a script run that would pass without running a test.
fn manifestless_checks(dir: &Path, login_path: Option<&str>) -> Result<Option<Vec<Check>>, String> {
    if let Some(test_file) = find_manifestless_test_file(dir) {
        if let Some(check) = direct_run_check(dir, &test_file, login_path)? {
            return Ok(Some(vec![check]));
        }
    }

    let py_files = files_with_extension(dir, "py");
    if py_files.len() == 1 {
        let rel = relative_to(dir, &py_files[0]);
        // X-verify-2: `py_compile` only parses the file — it never executes a
        // line of it, so a PASS here must never be reported (or trusted by a
        // consumer) as if real tests ran.
        return Ok(Some(vec![Check::direct_owned(
            "python3",
            vec!["-m".to_string(), "py_compile".to_string(), rel],
        )
        .smoke_only()]));
    }

    let js_files: Vec<PathBuf> = files_with_extension(dir, "mjs")
        .into_iter()
        .chain(files_with_extension(dir, "js"))
        .collect();
    if js_files.len() == 1 {
        let rel = relative_to(dir, &js_files[0]);
        // X-verify-2: `node --check` is the JS equivalent of `py_compile` —
        // syntax-only, never executed.
        return Ok(Some(vec![Check::direct_owned(
            "node",
            vec!["--check".to_string(), rel],
        )
        .smoke_only()]));
    }

    Ok(None)
}

/// Select checks for the current change set. This is intentionally separate
/// from marker-file detection: the latter remains a useful pure fallback and
/// its language behavior is stable, while the generic tool must not turn a
/// docs-only or narrow Rust edit into a workspace build.
///
/// Test-only entry point with no login-shell PATH available — equivalent to
/// [`select_checks_with_login_path`] with `login_path: None`, which is
/// exactly the login PATH lane R62b's tests already fix it to (the cell is
/// never initialized in a test build; see
/// [`super::shell::shared_login_path`]).
#[cfg(test)]
fn select_checks(
    dir: &Path,
    scope: VerificationScope,
    risk: VerificationRisk,
    supplied_changes: Option<&[String]>,
) -> Result<DetectOutcome, String> {
    select_checks_with_login_path(dir, scope, risk, supplied_changes, None)
}

/// Lane R64a: the same selection [`select_checks`] always did, plus the
/// login-shell PATH ([`super::shell::child_process_env`]'s source, R62b) so
/// the manifestless-Python branch's runner probe ([`pytest_importable`]) sees
/// the same `python3` a check actually runs with.
fn select_checks_with_login_path(
    dir: &Path,
    scope: VerificationScope,
    risk: VerificationRisk,
    supplied_changes: Option<&[String]>,
    login_path: Option<&str>,
) -> Result<DetectOutcome, String> {
    if scope == VerificationScope::Integration {
        if !dir.join("Cargo.toml").is_file() {
            return Err(
                "integration scope requires a Cargo workspace at the verification path".to_string(),
            );
        }
        return Ok(DetectOutcome::Checks(vec![Check::direct(
            "cargo",
            &["test", "--workspace", "--all-targets"],
        )]));
    }

    let mut git_context = None;
    let changes = match supplied_changes {
        Some(paths) => normalize_supplied_changes(dir, paths)?,
        None => match git_changes_under(dir) {
            Some(changes) => {
                git_context = Some((changes.root, changes.relative_dir));
                changes.paths
            }
            None if dir.join("Cargo.toml").is_file() => {
                return Ok(DetectOutcome::NoChecksConfigured(
                    "could not determine the changed files, so no Cargo check is inferred; pass an "
                        .to_string()
                        + "explicit command or provide `changed_paths`",
                ));
            }
            None => return detect_checks_with_login_path(dir, login_path),
        },
    };
    tracing::debug!(
        ?changes,
        supplied = supplied_changes.is_some(),
        "verify initial change set"
    );
    if changes.is_empty() {
        return Ok(DetectOutcome::NoChecksConfigured(
            "no changed files were found under this verification path — no scoped check is safe to infer"
                .to_string(),
        ));
    }

    let docs_only = changes.iter().all(|path| is_documentation_path(path));
    if scope == VerificationScope::Docs && !docs_only {
        return Err(
            "docs scope was requested, but the changed set includes non-documentation files; "
                .to_string(),
        );
    }
    if docs_only && matches!(scope, VerificationScope::Docs | VerificationScope::Auto) {
        // This check is deterministic, local, and does not compile anything.
        // It catches syntax-shaped defects without pretending to validate
        // prose meaning.
        return Ok(DetectOutcome::Checks(vec![markdown_check(dir, &changes)?]));
    }
    match scope {
        VerificationScope::Rust | VerificationScope::Auto => {
            if changes.iter().all(|path| is_rust_path(path)) {
                return narrow_rust_checks(dir, &changes);
            }
            if scope == VerificationScope::Rust {
                return Err(format!(
                    "scoped Rust verification cannot cover this change set (risk={risk:?}); \
                     pass `scope: \"integration\"` at the integration boundary or an explicit `command`",
                ));
            }
            if changes.iter().any(|path| is_rust_path(path)) {
                return Err("auto verification found a mixed Rust/non-Rust change set; provide `changed_paths` for this task or pass an explicit command (workspace-wide integration tests require `scope: \"integration\"`)".to_string());
            }
            // Preserve the existing language-native behavior for non-Rust
            // projects. A Cargo marker alone is not permission to run a broad
            // test when the changed set is unrelated to Rust.
            if dir.join("Cargo.toml").is_file() {
                if let Some((root, relative_dir)) = git_context {
                    let committed = changes_since_branch_fork_point(&root, &relative_dir);
                    if let Some(committed) = committed {
                        let mut union = changes;
                        union.extend(committed);
                        union.sort();
                        union.dedup();
                        tracing::debug!(?union, "verify using working-tree and fork-point union");
                        // Retry scoped selection on recognized paths in the union.
                        // Unmapped paths must not hide committed Rust work, nor
                        // authorize a workspace-wide check. Never filter by name.
                        let rust_paths: Vec<_> = union
                            .into_iter()
                            .filter(|path| is_rust_path(path))
                            .collect();
                        if !rust_paths.is_empty() {
                            return narrow_rust_checks(dir, &rust_paths);
                        }
                    }
                }
                return Ok(DetectOutcome::NoChecksConfigured("the changed files are not Rust, so no Cargo check is inferred; use the matching project check or an explicit command".to_string()));
            }
            // 2026-09-29 (M2): choose checks by what changed. A diff touching
            // only Python files is not judged by a JS suite because a
            // `package.json` exists (b0 sphinx: salvage ran karma on a
            // `.py`-only fix), and vice versa. When the working tree names
            // only files no ecosystem claims (a scratch note), the branch's
            // committed work is what changed.
            let mut changed = changed_ecosystems(&changes);
            if changed.is_empty() {
                if let Some((root, relative_dir)) = &git_context {
                    if let Some(committed) = changes_since_branch_fork_point(root, relative_dir) {
                        changed = changed_ecosystems(&committed);
                    }
                }
            }
            if changed.is_empty() {
                detect_checks_with_login_path(dir, login_path)
            } else {
                detect_checks_for_ecosystems(dir, &changed, login_path)
            }
        }
        VerificationScope::Docs => unreachable!("handled before scope dispatch"),
        VerificationScope::Integration => unreachable!(),
    }
}

/// 2026-09-29 (M2): the ecosystems of the changed (non-documentation) paths,
/// read from `worktree_env`'s ecosystem table — the one detector the
/// environment bootstrap, verification, salvage and the brief share.
pub(crate) fn changed_ecosystems(changes: &[String]) -> std::collections::BTreeSet<Ecosystem> {
    worktree_env::ecosystems_of_paths(
        changes
            .iter()
            .map(String::as_str)
            .filter(|path| !is_documentation_path(path)),
    )
}

/// 2026-09-29 (M2): the checks of each changed ecosystem, in the table's
/// order (a diff spanning Python and Node runs both suites). The same per-
/// language detection [`detect_checks_with_login_path`] uses, restricted to
/// `changed`; when none of them has a check here, the ecosystem-neutral
/// fallbacks (a Makefile target, a manifestless test file) still apply, and
/// otherwise the answer is "no checks for the changed code", said as such —
/// never another ecosystem's suite.
fn detect_checks_for_ecosystems(
    dir: &Path,
    changed: &std::collections::BTreeSet<Ecosystem>,
    login_path: Option<&str>,
) -> Result<DetectOutcome, String> {
    let mut checks: Vec<Check> = Vec::new();
    let mut why_none: Vec<String> = Vec::new();
    for ecosystem in changed {
        match ecosystem {
            Ecosystem::Rust => {
                if dir.join("Cargo.toml").exists() {
                    checks.push(Check::direct("cargo", &["test"]));
                } else {
                    why_none.push("no Cargo.toml here".to_string());
                }
            }
            Ecosystem::Go => {
                if dir.join("go.mod").exists() {
                    checks.push(Check::direct("go", &["build", "./..."]));
                    checks.push(Check::direct("go", &["test", "./..."]));
                } else {
                    why_none.push("no go.mod here".to_string());
                }
            }
            Ecosystem::Node => {
                if dir.join("package.json").exists() {
                    match node_checks(dir) {
                        Ok(DetectOutcome::Checks(found)) => checks.extend(found),
                        Ok(DetectOutcome::NoChecksConfigured(note)) => why_none.push(note),
                        Err(message) => why_none.push(message),
                    }
                } else {
                    why_none.push("no package.json here".to_string());
                }
            }
            Ecosystem::Python => {
                let has_marker = PYTHON_MARKERS
                    .iter()
                    .any(|marker| dir.join(marker).exists());
                if let Some(python) = python_runner_check(dir) {
                    checks.push(python);
                } else if has_marker {
                    why_none.push(
                        "the Python project does not declare pytest as its test runner".to_string(),
                    );
                } else {
                    why_none.push("no Python project marker here".to_string());
                }
            }
        }
    }
    if !checks.is_empty() {
        return Ok(DetectOutcome::Checks(checks));
    }
    if let Some(target) = makefile_check_target(dir) {
        return Ok(DetectOutcome::Checks(vec![Check::direct(
            "make",
            &[target.as_str()],
        )]));
    }
    match manifestless_checks(dir, login_path) {
        Ok(Some(found)) => return Ok(DetectOutcome::Checks(found)),
        Ok(None) => {}
        Err(reason) => return Ok(DetectOutcome::NoChecksConfigured(reason)),
    }
    let labels: Vec<&str> = changed.iter().map(|e| e.label()).collect();
    Ok(DetectOutcome::NoChecksConfigured(format!(
        "no checks for the changed code: the change touches {} files and no {} check was found \
         here ({}); the repository's checks for other languages do not exercise it, so none \
         was run.",
        labels.join(" and "),
        labels.join("/"),
        why_none.join("; ")
    )))
}

/// Documentation paths accepted by the lightweight markdown check. Some
/// projects keep their changelog and other repository prose in extensionless
/// files at the root; those should not fall through to an unrelated test suite
/// merely because the repository also has a package manifest.
fn is_documentation_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.starts_with("docs/")
        || lower.starts_with(".docs/")
        || matches!(
            lower.as_str(),
            "changes"
                | "changelog"
                | "readme"
                | "license"
                | "licence"
                | "authors"
                | "contributors"
                | "news"
                | "notice"
                | "copying"
        )
        || matches!(
            Path::new(&lower).extension().and_then(|e| e.to_str()),
            Some("md" | "mdx" | "markdown" | "rst" | "txt")
        )
}

fn is_rust_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".rs")
        || lower.ends_with("/cargo.toml")
        || lower == "cargo.toml"
        || lower.ends_with("/cargo.lock")
        || lower == "cargo.lock"
        || lower.ends_with("/.cargo/config")
        || lower.ends_with("/.cargo/config.toml")
        || lower == "build.rs"
        || lower.ends_with("/build.rs")
}

fn markdown_check(dir: &Path, paths: &[String]) -> Result<Check, String> {
    let root = git_root(dir).unwrap_or_else(|| dir.to_path_buf());
    let root = root.canonicalize().unwrap_or(root);
    let mut files = Vec::with_capacity(paths.len());
    for path in paths {
        let candidate = root.join(path);
        let metadata = std::fs::symlink_metadata(&candidate)
            .map_err(|error| format!("cannot inspect documentation path `{path}`: {error}"))?;
        if metadata.file_type().is_symlink() || !metadata.file_type().is_file() {
            return Err(format!(
                "documentation path `{path}` must be a regular file inside the verification root"
            ));
        }
        if metadata.len() > MAX_MARKDOWN_BYTES {
            return Err(format!(
                "documentation path `{path}` exceeds the {MAX_MARKDOWN_BYTES}-byte verification limit"
            ));
        }
        let canonical = candidate
            .canonicalize()
            .map_err(|error| format!("cannot resolve documentation path `{path}`: {error}"))?;
        if !canonical.starts_with(&root) {
            return Err(format!(
                "documentation path `{path}` resolves outside the verification repository"
            ));
        }
        files.push(canonical);
    }
    Ok(Check::markdown(files))
}

/// Validate caller-supplied paths and normalize them to repository-root
/// relative paths, matching the representation returned by
/// [`git_changes_under`]. This keeps subdirectory verification honest and
/// rejects absolute/traversal inputs before any filesystem access.
fn normalize_supplied_changes(dir: &Path, paths: &[String]) -> Result<Vec<String>, String> {
    let root = git_root(dir).unwrap_or_else(|| dir.to_path_buf());
    let root = root.canonicalize().unwrap_or(root);
    let dir = dir
        .canonicalize()
        .map_err(|error| format!("cannot resolve verification path: {error}"))?;
    if !dir.starts_with(&root) {
        return Err("verification path is outside the repository root".to_string());
    }
    let mut normalized = Vec::new();
    for raw in paths {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let supplied = Path::new(trimmed);
        if supplied.is_absolute()
            || supplied
                .components()
                .any(|component| !matches!(component, Component::Normal(_) | Component::CurDir))
        {
            return Err(format!(
                "changed path `{trimmed}` must be relative and cannot contain parent traversal"
            ));
        }
        let candidate = dir.join(supplied);
        let relative = candidate.strip_prefix(&root).map_err(|_| {
            format!("changed path `{trimmed}` resolves outside the verification repository")
        })?;
        let relative = relative
            .to_str()
            .ok_or_else(|| format!("changed path `{trimmed}` is not valid UTF-8"))?
            .to_string();
        if !relative.is_empty() {
            normalized.push(relative);
        }
    }
    normalized.sort();
    normalized.dedup();
    Ok(normalized)
}

struct GitChanges {
    root: PathBuf,
    relative_dir: PathBuf,
    paths: Vec<String>,
}

/// Resolve the repository root and return tracked/untracked paths below `dir`.
/// Retain the resolved context for a later fork-point fallback.
/// A failure is surfaced rather than falling back to a broad Cargo command.
fn git_changes_under(dir: &Path) -> Option<GitChanges> {
    let root = std::process::Command::new("git")
        .args(["-C", dir.to_str()?, "rev-parse", "--show-toplevel"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| PathBuf::from(s.trim()))?;
    let relative_dir = dir
        .canonicalize()
        .ok()?
        .strip_prefix(&root)
        .ok()?
        .to_path_buf();

    let tracked = std::process::Command::new("git")
        .args(["-C", root.to_str()?, "diff", "--name-only", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    let untracked = std::process::Command::new("git")
        .args([
            "-C",
            root.to_str()?,
            "ls-files",
            "--others",
            "--exclude-standard",
        ])
        .output()
        .ok()
        .filter(|o| o.status.success())?;

    let tracked_text = String::from_utf8_lossy(&tracked.stdout).into_owned();
    let untracked_text = String::from_utf8_lossy(&untracked.stdout).into_owned();
    let mut paths = tracked_text
        .lines()
        .chain(untracked_text.lines())
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .filter(|path| {
            let path = Path::new(path);
            relative_dir.as_os_str().is_empty() || path.starts_with(&relative_dir)
        })
        .map(ToOwned::to_owned)
        .collect::<Vec<_>>();
    paths.sort();
    paths.dedup();
    // Y10e: `diff HEAD` + `ls-files --others` describes the WORKING TREE, so
    // the instant a goal worker commits its work the change set goes empty and
    // `select_checks` answers "no changed files were found under this
    // verification path" — M15 fx05, fx08, fx09 and fx10 each burned a turn on
    // exactly that, having just committed on their `goal/<session>` branch.
    // The work is not gone, it is one commit down. Only in that case (nothing
    // uncommitted to describe, so today's answer is a useless NO CHECKS) widen
    // the base to this branch's fork point. See [`branch_fork_point`].
    if paths.is_empty() {
        if let Some(committed) = changes_since_branch_fork_point(&root, &relative_dir) {
            tracing::debug!(
                ?committed,
                "verify using fork-point diff for empty working tree"
            );
            paths = committed;
        }
    }
    Some(GitChanges {
        root,
        relative_dir,
        paths,
    })
}

/// Run `git -C root <args>` and return its stdout, or `None` on any failure.
fn git_stdout(root: &Path, args: &[&str]) -> Option<String> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    String::from_utf8(output.stdout).ok()
}

/// The local branch this repo's goal work eventually lands on, detected
/// without any card/DB context — `verify.rs` runs as a tool inside the
/// worktree only, and every `goal/<run-id>` branch (see
/// `goal_engine::goal_branch_name`) forks from this one, directly or
/// through a chain of redispatch attempts. Tried in order: the remote's own
/// recorded default branch (`refs/remotes/origin/HEAD`, set by `git remote
/// set-head`/a fresh clone), then the conventional local names `main` and
/// `master`. `None` when nothing matches, letting [`branch_fork_point`]
/// fall back to its pre-R54a approximation below.
pub(crate) fn detect_trunk_branch(root: &Path) -> Option<String> {
    if let Some(sym) = git_stdout(
        root,
        &[
            "symbolic-ref",
            "--quiet",
            "--short",
            "refs/remotes/origin/HEAD",
        ],
    ) {
        let sym = sym.trim();
        if !sym.is_empty() {
            return Some(sym.to_string());
        }
    }
    for candidate in ["main", "master"] {
        let refname = format!("refs/heads/{candidate}");
        if git_stdout(root, &["rev-parse", "--verify", "--quiet", &refname]).is_some() {
            return Some(candidate.to_string());
        }
    }
    None
}

/// Y10e: the commit this branch forked from.
///
/// This is what "the work this goal branch has done" means once the worker has
/// committed: a goal worktree checks out `goal/<session>` off the trunk, so the
/// trunk's own tip is reachable from some other ref and every commit the worker
/// made is not.
///
/// R54a (A51 analysis, "branch_fork_point"): prefer a TRUNK-relative fork
/// point — `git merge-base <trunk> HEAD` — over the old `--exclude`-based
/// approximation below whenever [`detect_trunk_branch`] can name the trunk.
/// The old walk treats ANY other local/remote branch as "already covering"
/// HEAD's commits, including this SAME goal's own prior-attempt sibling
/// branches (`goal/<run-id>` — Y16b mints a fresh one per redispatch and
/// never deletes the last one's), so a redispatched goal whose final
/// attempt makes only a small/no-op commit on top of real earlier progress
/// sees its own earlier commits treated as "covered by
/// goal/<earlier-session>" and narrows to just that last commit — the A51
/// Run 2 defect (verified diff = the empty checkpoint commit → NO CHECKS →
/// an unverified reviewer hallucinated a rejection of complete work).
/// `merge-base(trunk, HEAD)` sidesteps the ambiguity entirely: it is the
/// point this branch actually diverged from the project's landing branch,
/// unaffected by how many sibling attempt branches happen to still exist.
///
/// Falls back to the original `--exclude`-based walk only when no trunk can
/// be named (no remote configured and no local `main`/`master`) — itself
/// narrowed by this lane to also `--exclude=goal/*`: every `goal/<run-id>`
/// branch is, by the repo's own naming convention, ALWAYS a goal-attempt
/// branch (this goal's own prior attempts, or another goal's) and never a
/// long-lived integration branch, so none of them can legitimately be
/// "already covering" this branch's commits either. Deliberately narrow in
/// both paths — `None` on a detached HEAD (no branch to scope to), on a
/// branch with no unique commits (nothing was committed here), and when the
/// fork point would be a root commit with nothing to diff against.
fn branch_fork_point(root: &Path) -> Option<String> {
    let branch = git_stdout(root, &["rev-parse", "--abbrev-ref", "HEAD"])?;
    let branch = branch.trim();
    if branch.is_empty() || branch == "HEAD" {
        return None;
    }

    if let Some(trunk) = detect_trunk_branch(root) {
        if trunk != branch {
            if let Some(base) = git_stdout(root, &["merge-base", &trunk, "HEAD"]) {
                let base = base.trim().to_string();
                if !base.is_empty() {
                    return Some(base);
                }
            }
        }
    }

    // `--exclude` is matched against the ref name with the `refs/heads/`
    // prefix ALREADY STRIPPED when it feeds `--branches`, so the pattern is
    // the bare branch name. Spelled `refs/heads/<branch>` it matches nothing,
    // `--branches` re-includes this branch, every commit on it is excluded by
    // `--not`, and the walk returns empty — no fork point, no fallback.
    // `--exclude` patterns accumulate and apply to the `--branches`/
    // `--remotes` glob that follows, so `goal/*` drops every goal-attempt
    // branch from consideration alongside this branch itself.
    let exclude_self = format!("--exclude={branch}");
    let unique = git_stdout(
        root,
        &[
            "rev-list",
            "HEAD",
            "--not",
            &exclude_self,
            "--exclude=goal/*",
            "--branches",
            "--remotes",
        ],
    )?;
    // `rfind`, not `last()`: `rev-list` prints newest first, so the oldest
    // unique commit is the last non-empty line. Walking from the back is what
    // clippy's `double_ended_iterator_last` / `filter_next` pair insists on;
    // the element chosen is identical.
    let oldest = unique
        .lines()
        .map(str::trim)
        .rfind(|line| !line.is_empty())?;
    // A root commit has no parent: `rev-parse --verify` fails and we stop,
    // rather than diffing the whole history and calling it a scoped check.
    let parent = format!("{oldest}^");
    let sha = git_stdout(root, &["rev-parse", "--verify", "--quiet", &parent])?;
    let sha = sha.trim().to_string();
    if sha.is_empty() {
        return None;
    }
    Some(sha)
}

/// The paths changed since [`branch_fork_point`], filtered to `relative_dir`
/// exactly as the working-tree scan is. `None` when there is no fork point to
/// measure from, so the caller keeps its existing (empty) answer.
fn changes_since_branch_fork_point(root: &Path, relative_dir: &Path) -> Option<Vec<String>> {
    let base = branch_fork_point(root)?;
    let text = git_stdout(root, &["diff", "--name-only", &base])?;
    let mut paths = text
        .lines()
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .filter(|path| {
            let path = Path::new(path);
            relative_dir.as_os_str().is_empty() || path.starts_with(relative_dir)
        })
        .map(ToOwned::to_owned)
        .collect::<Vec<_>>();
    paths.sort();
    paths.dedup();
    if paths.is_empty() {
        return None;
    }
    Some(paths)
}

/// Build package/target-scoped Cargo checks. Package names come from the
/// nearest manifest rather than directory spelling, and target files receive
/// a target selector so a single binary/integration test does not fan out to
/// every workspace member.
fn narrow_rust_checks(dir: &Path, changes: &[String]) -> Result<DetectOutcome, String> {
    let repo_root = git_root(dir)
        .or_else(|| dir.canonicalize().ok())
        .ok_or_else(|| "could not resolve the Cargo repository root".to_string())?;
    let mut packages = Vec::new();
    let mut targets = Vec::new();
    for changed in changes {
        let path = repo_root.join(changed);
        let Some(manifest) = nearest_manifest(&path, &repo_root) else {
            return Err(format!(
                "changed Rust path `{changed}` is not inside a Cargo package; pass `scope: \"integration\"` or an explicit `command`"
            ));
        };
        let package = cargo_package_name(&manifest)
            .ok_or_else(|| format!("could not read package name from {}", manifest.display()))?;
        if !packages.contains(&package) {
            packages.push(package);
        }
        if let Some(target) = cargo_target_selector(&path, &manifest) {
            if !targets.contains(&target) {
                targets.push(target);
            }
        }
    }
    if packages.is_empty() {
        return Err("no impacted Cargo package found for the Rust change".to_string());
    }
    let mut args = vec!["test".to_string()];
    for package in packages {
        args.extend(["-p".to_string(), package]);
    }
    // One target selector is safe and useful for a narrow target change. If a
    // package has several targets changed, package-level tests cover them all
    // without inventing an invalid multi-target Cargo command.
    if targets.len() == 1 {
        args.extend(targets.remove(0));
    }
    Ok(DetectOutcome::Checks(vec![Check::direct_owned(
        "cargo", args,
    )]))
}

fn git_root(dir: &Path) -> Option<PathBuf> {
    std::process::Command::new("git")
        .args(["-C", dir.to_str()?, "rev-parse", "--show-toplevel"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| PathBuf::from(s.trim()))
}

fn nearest_manifest(path: &Path, root: &Path) -> Option<PathBuf> {
    let mut cursor = if path.is_dir() {
        path.to_path_buf()
    } else {
        path.parent()?.to_path_buf()
    };
    loop {
        let manifest = cursor.join("Cargo.toml");
        if manifest.is_file() {
            return Some(manifest);
        }
        if cursor == root || !cursor.pop() {
            return None;
        }
    }
}

fn cargo_package_name(manifest: &Path) -> Option<String> {
    let text = std::fs::read_to_string(manifest).ok()?;
    let mut in_package = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_package = trimmed == "[package]";
            continue;
        }
        if !in_package || trimmed.starts_with('#') {
            continue;
        }
        let Some((key, value)) = trimmed.split_once('=') else {
            continue;
        };
        if key.trim() != "name" {
            continue;
        }
        let name = value.split('#').next()?.trim().trim_matches('"');
        if !name.is_empty() {
            return Some(name.to_string());
        }
    }
    None
}

fn cargo_target_selector(path: &Path, manifest: &Path) -> Option<Vec<String>> {
    let package_root = manifest.parent()?;
    let relative = path.strip_prefix(package_root).ok()?;
    let mut components = relative.components();
    match (components.next()?.as_os_str().to_str()?, components.next()?) {
        ("tests", name) if relative.extension().and_then(|e| e.to_str()) == Some("rs") => {
            Some(vec![
                "--test".to_string(),
                name.as_os_str()
                    .to_str()?
                    .trim_end_matches(".rs")
                    .to_string(),
            ])
        }
        ("examples", name) if relative.extension().and_then(|e| e.to_str()) == Some("rs") => {
            Some(vec![
                "--example".to_string(),
                name.as_os_str()
                    .to_str()?
                    .trim_end_matches(".rs")
                    .to_string(),
            ])
        }
        ("src", name) if name.as_os_str().to_str()? == "bin" => components
            .next()
            .and_then(|name| name.as_os_str().to_str())
            .map(|name| {
                vec![
                    "--bin".to_string(),
                    name.trim_end_matches(".rs").to_string(),
                ]
            }),
        _ => None,
    }
}

/// Node checks: prefer lightweight `typecheck` (or `tsc --noEmit` on Next.js
/// repos where `build` is `next build`, which writes ~1.2 GB of `.next/` and
/// often requires production secrets/network), otherwise run `build`, then
/// `test` via the package manager the lockfile implies. The `npm init`
/// placeholder test script is NOT a real check (see [`is_placeholder_test`]).
fn node_checks(dir: &Path) -> Result<DetectOutcome, String> {
    let pm = detect_node_package_manager(dir);
    let scripts = read_package_scripts(dir);
    let run_script = |script| {
        if node_manager_uses_corepack(pm) {
            Check::direct("corepack", &[pm, "run", script])
        } else {
            Check::direct(pm, &["run", script])
        }
    };
    let run_tsc = || {
        if node_manager_uses_corepack(pm) {
            Check::direct("corepack", &[pm, "exec", "tsc", "--noEmit"])
        } else if pm == "npm" {
            Check::direct("npx", &["tsc", "--noEmit"])
        } else {
            Check::direct(pm, &["exec", "tsc", "--noEmit"])
        }
    };
    let mut checks = Vec::new();
    let heavy_next_build = scripts
        .get("build")
        .is_some_and(|cmd| is_heavy_next_build(cmd));
    let placeholder_test = scripts
        .get("test")
        .is_some_and(|cmd| is_placeholder_test(cmd));
    let has_real_test = scripts.contains_key("test") && !placeholder_test;

    if scripts.contains_key("typecheck") {
        checks.push(run_script("typecheck"));
    } else if heavy_next_build && dir.join("tsconfig.json").is_file() {
        checks.push(run_tsc());
    } else if scripts.contains_key("build") && (!heavy_next_build || !has_real_test) {
        checks.push(run_script("build"));
    }
    // A real `test` script is a check; the `npm init` placeholder ("no test
    // specified" && exit 1) is not — running it always FAILs, which on a fresh
    // scaffold would trap the loop chasing a phantom failure.
    if has_real_test {
        checks.push(run_script("test"));
    }
    if !checks.is_empty() {
        return Ok(DetectOutcome::Checks(checks));
    }
    if placeholder_test {
        return Ok(DetectOutcome::NoChecksConfigured(
            "package.json has only the default `npm init` placeholder test script \
             (\"Error: no test specified\") and no build script — there are no real \
             checks to run yet."
                .to_string(),
        ));
    }
    Err(format!(
        "package.json defines no `build` or `test` script for {pm}. Pass an explicit \
         `command` (e.g. \"{pm} run <script>\")."
    ))
}

/// Detect heavy Next.js production builds (`next build`) that write gigabytes
/// of `.next/` artifacts and frequently require production secrets or network
/// (e.g. `next/font/google`) unavailable in isolated goal worktrees.
fn is_heavy_next_build(script: &str) -> bool {
    let s = script.to_ascii_lowercase();
    s.contains("next build")
}

/// The `npm init` default test script — `echo "Error: no test specified" && exit 1`.
/// It is a placeholder, not a real check. Matched loosely on its two invariant
/// fragments so whitespace/quoting variations still classify.
fn is_placeholder_test(script: &str) -> bool {
    let s = script.to_ascii_lowercase();
    s.contains("no test specified") && s.contains("exit 1")
}

/// pytest exits 5 when it collected no tests — a fresh scaffold with no tests
/// yet, not a real failure. Exit 5 is pytest-specific, so this is gated to the
/// pytest check; another tool's exit 5 stays a genuine failure.
fn is_no_tests_collected(check: &Check, exit_code: Option<i32>) -> bool {
    exit_code == Some(5)
        && matches!(&check.exec, Exec::Direct { program, args }
            if program.as_str() == "pytest"
                // 2026-09-29: the `<python> -m pytest` form `ground_detected_check` runs.
                || (is_python_interpreter(&program_base(program))
                    && args.first().map(String::as_str) == Some("-m")
                    && args.get(1).map(String::as_str) == Some("pytest")))
}

/// jest and vitest exit 1 with "No tests found" / "No test files found" when
/// zero test files match — a fresh Node scaffold with no tests yet, not a real
/// failure. A genuine jest/vitest assertion failure ALSO exits 1, so the marker
/// string is the only discriminator; the program+args gate keeps another tool's
/// exit 1 from being swallowed. Narrow on purpose.
fn is_no_test_files_found(check: &Check, exit_code: Option<i32>, output: &str) -> bool {
    if exit_code != Some(1) {
        return false;
    }
    let is_node_test = matches!(
        &check.exec,
        Exec::Direct { program, args }
            if (matches!(program.as_str(), "npm" | "pnpm" | "yarn" | "bun")
                && args.as_slice() == ["run", "test"])
                || (program == "corepack" && args.len() == 3
                    && matches!(args[0].as_str(), "pnpm" | "yarn")
                    && args[1..] == ["run", "test"])
    );
    if !is_node_test {
        return false;
    }
    let lower = output.to_ascii_lowercase();
    lower.contains("no tests found") || lower.contains("no test files found")
}

/// Matches a check's failure output against the handful of standard ways an
/// interpreter/runtime reports "I started fine, but a package you asked me to
/// import/require is not installed for me" — as opposed to a defect in the
/// code under test. Two Python shapes both occur in the wild for the exact
/// same underlying gap and must both be caught:
/// - `python3 -m X` when `X` isn't importable prints
///   `<interpreter path>: No module named X` (no exception, no quotes).
/// - code that does `import X` prints a traceback ending
///   `ModuleNotFoundError: No module named 'X'` (quoted).
///
/// Node's `require`/`import` resolution failure and Ruby's `LoadError` follow
/// the same "found the runtime, not the package" shape and are cheap to cover
/// alongside Python since `verify` already special-cases pytest/jest/vitest
/// elsewhere in this file. Captures the missing package name for the hint.
static MISSING_IMPORT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?m)No module named '?([\w][\w.\-]*)'?|Cannot find module '([^']+)'|cannot load such file -- (\S+)"#,
    )
    .unwrap()
});

/// Returns the missing package/module name when `output` looks like a check
/// failed because the interpreter/runtime that ran it could not IMPORT a
/// dependency — see [`MISSING_IMPORT_RE`] — distinct from
/// [`CheckOutcome::ToolMissing`] (the executable itself was never found on
/// PATH, e.g. no `pytest` binary at all: that case already gets its own clear
/// "install it" message in `verify_with_cwd`). This is the sibling gap: the
/// interpreter (e.g. `python3`) IS on PATH and DID run, but a package it
/// tried to import is missing for that specific interpreter — often because a
/// machine has more than one `python3` and only one of them has the package.
/// A model that treats this as an ordinary test failure and starts editing
/// application code to "fix" it is chasing an environment gap, not a bug.
fn missing_import_dependency(output: &str) -> Option<String> {
    let caps = MISSING_IMPORT_RE.captures(output)?;
    caps.iter()
        .skip(1)
        .flatten()
        .next()
        .map(|m| m.as_str().to_string())
}

// ── 2026-09-29 (M1): what "blocked by the environment" means ────────────────
//
// b0 sphinx forensics: `bash: python: command not found` (exit 127) was
// reported as FAIL ("fix what these errors point to"), and salvage read
// `sh: ./node_modules/.bin/karma: No such file or directory` as a genuine
// code failure, so a correct committed fix never reached review. A check
// whose command could not start, whose interpreter lacks a package that is
// not part of the repository, or whose runner could not load its plugins or
// config says nothing about the code under test. Those shapes are one verdict,
// ENVIRONMENT, everywhere a verify result is read — the worker's own verify
// calls and salvage's.

/// Every package name the output says could not be imported, in order.
fn missing_import_names(output: &str) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for caps in MISSING_IMPORT_RE.captures_iter(output) {
        if let Some(name) = caps.iter().skip(1).flatten().next() {
            let name = name.as_str().to_string();
            if !names.contains(&name) {
                names.push(name);
            }
        }
    }
    names
}

/// Whether module `name` (dotted, or a Node specifier) is part of the
/// repository at `dir` rather than a dependency: a relative Node specifier,
/// or a top-level Python package/module present at the root, under `src/` or
/// under `lib/`.
fn module_is_in_repo(name: &str, dir: &Path) -> bool {
    if name.starts_with('.') || name.starts_with('/') {
        return true;
    }
    let top = name
        .split(['.', '/'])
        .next()
        .unwrap_or(name)
        .trim()
        .to_string();
    if top.is_empty() {
        return false;
    }
    ["", "src", "lib"].iter().any(|base| {
        let root = if base.is_empty() {
            dir.to_path_buf()
        } else {
            dir.join(base)
        };
        root.join(&top).join("__init__.py").is_file()
            || root.join(format!("{top}.py")).is_file()
            || (root.join(&top).is_dir()
                && !files_with_extension(&root.join(&top), "py").is_empty())
    })
}

/// 2026-09-29 (M1): the first package the output says could not be
/// imported that is NOT part of the repository at `dir` (every one when `dir`
/// is unknown). A missing module that IS in the repository is the change
/// breaking its own imports — a code failure, never an environment gap.
pub(crate) fn missing_external_dependency(output: &str, dir: Option<&Path>) -> Option<String> {
    missing_import_names(output)
        .into_iter()
        .find(|name| dir.is_none_or(|dir| !module_is_in_repo(name, dir)))
}

/// A shell (or `env`, or the kernel) reporting that the program it was asked
/// to run does not exist or cannot be executed.
static MISSING_PROGRAM_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?m)^(?:[\w./-]*/)?(?:sh|bash|zsh|dash|ksh)(?::\s*\d+)?:\s*(?:line \d+:\s*)?(?:command not found:\s*(\S+)|([^\s:]+):\s*(?:command not found|not found|No such file or directory|Permission denied)\s*$)|(?m)^(?:[\w./-]*/)?env:\s*['‘"]?([^'’"\s:]+)['’"]?:\s*No such file or directory|(?m)^(\S+): bad interpreter:"#,
    )
    .unwrap()
});

/// The program a shell said it could not find or start, if any.
pub(crate) fn missing_program(output: &str) -> Option<String> {
    let caps = MISSING_PROGRAM_RE.captures(output)?;
    caps.iter()
        .skip(1)
        .flatten()
        .next()
        .map(|m| m.as_str().trim().to_string())
}

/// A test runner that stopped before running anything because its plugins or
/// configuration could not load (pytest's usage error for an option a missing
/// plugin would have added, a plugin that failed to register).
///
/// 2026-09-30 (AE1, b7 pytest-7982 forensics): a runner that refuses to start
/// over its own setup, configuration or version is the same verdict. Seen:
/// `ERROR: .../pyproject.toml: 'minversion' requires pytest-2.0, actual
/// pytest-0.1.dev2+g…` (a source checkout reports a placeholder version), which
/// no rule recognised, so a correct committed fix read as a code failure.
/// Also: pytest's `usage:` banner and `ImportError while loading conftest`,
/// jest's `Validation Error:`, vite/vitest's `failed to load config`, cargo's
/// missing manifest and go's missing main module. Each says the runner never
/// reached the code under test.
static RUNNER_SETUP_FAILURE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?m)^ERROR: usage: [^\n]*\n[^\n]*error: unrecognized arguments: |PluginValidationError|^ERROR: [^\n]*'minversion' requires|^ERROR: [^\n]*Missing required plugins|ImportError while loading conftest|^usage: (?:pytest|py\.test)\b|Validation Error:|[Ff]ailed to load config from|could not find `Cargo\.toml` in|go: cannot find main module",
    )
    .unwrap()
});

/// pytest's exit statuses for "usage error" (4), "internal error" (3) and
/// "interrupted" (2). With no test collected they mean the run never began.
const PYTEST_REFUSED_EXIT_CODES: [i32; 3] = [2, 3, 4];

/// Signals that a pytest run got as far as collecting (or failing to import)
/// the tests themselves; exit 2 with any of these is the CODE failing to
/// collect, not the runner refusing to start.
static PYTEST_COLLECTION_PROGRESS_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?m)collected [1-9]\d* items?|errors? during collection|ImportError while importing test module|SyntaxError|IndentationError",
    )
    .unwrap()
});

/// 2026-09-30 (AE1): whether `output` is a pytest run that ended with a usage,
/// internal or interrupted status (`exit_code` 2/3/4) before collecting any
/// test. Exit 4 needs nothing more; 2 and 3 need pytest evidence in the output
/// (or the check's own `program`) so another tool's exit 2 is not swept in.
fn pytest_refused_to_start(exit_code: Option<i32>, output: &str, program: Option<&str>) -> bool {
    let Some(code) = exit_code.filter(|c| PYTEST_REFUSED_EXIT_CODES.contains(c)) else {
        return false;
    };
    if PYTEST_COLLECTION_PROGRESS_RE.is_match(output) {
        return false;
    }
    let is_pytest = program
        .is_some_and(|p| matches!(program_base(p).as_str(), "pytest" | "py.test"))
        || output.contains("pytest");
    code == 4 || is_pytest
}

/// 2026-09-30 (AE1): whether the diff itself added, renamed or removed the
/// module `name` (dotted): some path in `changed` is exactly the module's file
/// or package `__init__.py`, at the root, under `src/` or `lib/`. A missing
/// import of such a module is the change breaking its own imports.
fn module_path_in_changes(name: &str, changed: &[String]) -> bool {
    let rel = name.replace('.', "/");
    let forms = [format!("{rel}.py"), format!("{rel}/__init__.py")];
    changed.iter().any(|path| {
        let path = path.trim_start_matches("./");
        forms.iter().any(|form| {
            path == form
                || ["src/", "lib/"]
                    .iter()
                    .any(|base| path.strip_prefix(base) == Some(form.as_str()))
                || path.ends_with(&format!("/{form}"))
        })
    })
}

/// 2026-09-30 (AE1): every path the branch changed in `dir`, deletions and
/// renames' old names included (uncommitted, untracked, and committed since the
/// fork point), or `None` when `dir` is not a git checkout.
fn all_changed_paths(dir: &Path) -> Option<Vec<String>> {
    let root = git_root(dir)?;
    let mut paths: Vec<String> = Vec::new();
    let mut bases = vec!["HEAD".to_string()];
    if let Some(fork) = branch_fork_point(&root) {
        bases.push(fork);
    }
    for base in &bases {
        if let Some(text) = git_stdout(&root, &["diff", "--name-only", "--no-renames", base]) {
            paths.extend(text.lines().map(|l| l.trim().to_string()));
        }
    }
    if let Some(text) = git_stdout(&root, &["ls-files", "--others", "--exclude-standard"]) {
        paths.extend(text.lines().map(|l| l.trim().to_string()));
    }
    paths.retain(|p| !p.is_empty());
    Some(paths)
}

/// 2026-09-30 (AE1): what [`environment_block_reason_with`] needs to know about
/// the host that the output alone cannot say.
pub(crate) struct EnvironmentFacts<'a> {
    /// Whether the host's bootstrap for an ecosystem failed for this worktree.
    pub bootstrap_failed: &'a dyn Fn(Ecosystem) -> bool,
    /// Whether the diff added, renamed or removed the (dotted) module.
    pub diff_touches_module: &'a dyn Fn(&str) -> bool,
}

/// npm/pnpm/yarn reporting that the script's own command exited 127.
static PACKAGE_SCRIPT_127_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?mi)^(?:npm|pnpm|yarn)(?: ERR!| error)? (?:code|errno) 127\b").unwrap()
});

/// 2026-09-29 (M1): why a failed check says nothing about the code under
/// test, or `None` when it might (a genuine failure). ALWAYS environment:
/// exit 126/127, and a shell reporting a missing program (or one under
/// `node_modules/.bin`) when the exit status or the check's own program
/// confirms it; also a package the interpreter cannot import that is not part
/// of the repository at `dir`, and a runner whose plugins/config could not
/// load. `program` is the program the check itself runs, when known.
pub(crate) fn environment_block_reason(
    exit_code: Option<i32>,
    output: &str,
    program: Option<&str>,
    dir: Option<&Path>,
) -> Option<String> {
    // The git and bootstrap lookups run only when the output names a module
    // the repository itself contains (see the own-package rule below).
    let bootstrap_failed = |ecosystem: Ecosystem| {
        dir.and_then(worktree_env::goal_worktree_run_id)
            .is_some_and(|run_id| {
                let relevant = std::collections::BTreeSet::from([ecosystem]);
                matches!(
                    worktree_env::environment_readiness(&run_id, Some(&relevant)),
                    worktree_env::EnvironmentReadiness::Failed(_)
                )
            })
    };
    let diff_touches_module = |name: &str| {
        dir.and_then(all_changed_paths)
            .is_some_and(|changed| module_path_in_changes(name, &changed))
    };
    environment_block_reason_with(
        exit_code,
        output,
        program,
        dir,
        &EnvironmentFacts {
            bootstrap_failed: &bootstrap_failed,
            diff_touches_module: &diff_touches_module,
        },
    )
}

/// [`environment_block_reason`] with the host facts supplied (tests).
pub(crate) fn environment_block_reason_with(
    exit_code: Option<i32>,
    output: &str,
    program: Option<&str>,
    dir: Option<&Path>,
    facts: &EnvironmentFacts<'_>,
) -> Option<String> {
    let missing = missing_program(output);
    if let Some(missing) = missing.as_deref() {
        let confirmed = matches!(exit_code, Some(126) | Some(127))
            || missing.contains("node_modules/.bin/")
            || program.is_some_and(|p| program_base(p) == program_base(missing))
            || PACKAGE_SCRIPT_127_RE.is_match(output);
        if confirmed {
            return Some(format!(
                "`{missing}` could not be found or started here{}",
                exit_code.map_or(String::new(), |c| format!(" (exit {c})"))
            ));
        }
    }
    match exit_code {
        Some(127) => {
            return Some(
                "the command could not be found here (exit 127: command not found)".to_string(),
            )
        }
        Some(126) => {
            return Some(
                "the command was found but could not be executed here (exit 126)".to_string(),
            )
        }
        _ => {}
    }
    if let Some(dep) = missing_external_dependency(output, dir) {
        return Some(format!(
            "the interpreter/runtime cannot import `{dep}`, which is not part of this repository \
             (a missing dependency)"
        ));
    }
    // 2026-09-30 (AE1, b7 astropy-14309): the host's Python bootstrap failed, so
    // the repository's own package was never installed into the interpreter and
    // `No module named '<own package>'` says nothing about the change. A module
    // the diff itself added, renamed or removed stays a code failure.
    if dir.is_some()
        && output.contains("No module named")
        && (facts.bootstrap_failed)(Ecosystem::Python)
    {
        let names = missing_import_names(output);
        if let Some(name) = names
            .first()
            .filter(|_| names.iter().all(|name| !(facts.diff_touches_module)(name)))
        {
            return Some(format!(
                "the interpreter cannot import `{name}`, this repository's own package, and the \
                 host's Python environment bootstrap failed (the package was never installed)"
            ));
        }
    }
    if pytest_refused_to_start(exit_code, output, program) {
        return Some(format!(
            "pytest stopped with a usage/configuration/internal status (exit {}) before \
             collecting any test: the runner could not start here",
            exit_code.unwrap_or_default()
        ));
    }
    if RUNNER_SETUP_FAILURE_RE.is_match(output) {
        return Some(
            "the test runner stopped before running any test: its plugins or configuration could \
             not load here"
                .to_string(),
        );
    }
    if let Some(reason) = missing_build_env_or_offline_font_fetch(output) {
        return Some(reason);
    }
    None
}

/// Detect environment-only build failures in isolated worktrees: offline
/// `next/font/google` DNS errors or missing production runtime secrets
/// (e.g. `DATABASE_URL` / Supabase keys required at Next.js build time).
fn missing_build_env_or_offline_font_fetch(output: &str) -> Option<String> {
    let lower = output.to_ascii_lowercase();
    if (lower.contains("next/font")
        || lower.contains("google fonts")
        || lower.contains("fonts.googleapis.com"))
        && (lower.contains("failed to fetch")
            || lower.contains("enotfound")
            || lower.contains("eai_again")
            || lower.contains("network"))
    {
        return Some(
            "build failed fetching external Google Fonts in an offline worktree (environment, not a code error)"
                .to_string(),
        );
    }
    if lower.contains("missing required environment variable")
        || lower.contains("database_url is not set")
        || lower.contains("database_url is required")
        || lower.contains("supabase_url") && lower.contains("required")
    {
        return Some(
            "build failed because a required runtime/production environment variable is absent in this isolated worktree"
                .to_string(),
        );
    }
    None
}

// ── 2026-09-29 (M5): check a command against the PATH a worker will have ────

/// Words a shell runs itself; never looked up on PATH.
const SHELL_BUILTINS: &[&str] = &[
    "cd", "exit", "export", "set", "unset", "source", ".", "test", "[", "[[", "true", "false",
    "echo", "printf", "eval", "exec", "shift", "read", "wait", "command", "type", "pwd", ":", "if",
    "then", "else", "elif", "fi", "for", "do", "done", "while", "until", "case", "esac", "(", "{",
    "!", "time", "ulimit", "umask", "alias", "trap", "return", "local", "builtin",
];

/// What checking one command against the host found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GroundedCommand {
    /// Every program it names resolves; it runs as written.
    Runnable,
    /// It runs once an obviously equivalent form is used (`python` →
    /// `python3` when only `python3` exists; `pytest` → `python -m pytest`).
    Rewritten { command: String, note: String },
    /// A program it names cannot be found.
    Unrunnable { program: String, reason: String },
}

/// The index of a segment's program among its words: after `VAR=value`
/// assignments and an `env` launcher with its own assignments/options.
fn program_word_index(words: &[String]) -> Option<usize> {
    let mut i = 0;
    while i < words.len() && is_shell_assignment(&words[i]) {
        i += 1;
    }
    if words.get(i).map(String::as_str) == Some("env") {
        i += 1;
        while i < words.len() && (is_shell_assignment(&words[i]) || words[i].starts_with('-')) {
            i += 1;
        }
    }
    (i < words.len()).then_some(i)
}

/// Replace the first whole-word occurrence of `word` in `text`.
fn replace_first_word(text: &str, word: &str, replacement: &str) -> Option<String> {
    let mut search_from = 0;
    while let Some(found) = text.get(search_from..).and_then(|s| s.find(word)) {
        let start = search_from + found;
        let end = start + word.len();
        let before_ok = start == 0
            || text
                .get(..start)
                .and_then(|s| s.chars().last())
                .is_some_and(|c| c.is_whitespace() || c == '(');
        let after_ok = end == text.len()
            || text
                .get(end..)
                .and_then(|s| s.chars().next())
                .is_some_and(|c| c.is_whitespace() || c == ')' || c == ';');
        if before_ok && after_ok {
            return Some(format!(
                "{}{replacement}{}",
                text.get(..start).unwrap_or(""),
                text.get(end..).unwrap_or("")
            ));
        }
        search_from = end;
    }
    None
}

/// 2026-09-29 (M5): check `command` against the host before it is promised
/// to a worker as something it can run. `resolves(program)` answers whether a
/// program exists on the PATH the worker will have (builtins are handled
/// here). Every `;`/`&&`/`||` segment's program (the first of a pipeline) is
/// checked; `python` is rewritten to `python3` when only `python3` exists,
/// `pytest`/`py.test` to `<python> -m pytest` and `pip` to `<python> -m pip`
/// when the runner itself is not on PATH but an interpreter is.
pub fn ground_command(command: &str, resolves: &dyn Fn(&str) -> bool) -> GroundedCommand {
    let exists = |program: &str| SHELL_BUILTINS.contains(&program) || resolves(program);
    let interpreter = || ["python", "python3"].into_iter().find(|p| resolves(p));
    let segments = split_shell_segments(command);
    let mut rewritten_any = false;
    let mut notes: Vec<String> = Vec::new();
    let mut rendered: Vec<String> = Vec::with_capacity(segments.len());
    for segment in &segments {
        let first_part = segment.text.split('|').next().unwrap_or(&segment.text);
        let words = shell_words(first_part);
        let mut text = segment.text.clone();
        if let Some(index) = program_word_index(&words) {
            let program = words[index].trim_start_matches('(').to_string();
            if !program.is_empty() && !exists(&program) {
                let replacement = match program.as_str() {
                    "python" if resolves("python3") => Some((
                        "python3".to_string(),
                        "`python` is not on PATH here, `python3` is".to_string(),
                    )),
                    "pytest" | "py.test" => interpreter().map(|py| {
                        (
                            format!("{py} -m pytest"),
                            format!("`{program}` is not on PATH here; `{py} -m pytest` runs it"),
                        )
                    }),
                    "pip" | "pip3" => interpreter().map(|py| {
                        (
                            format!("{py} -m pip"),
                            format!("`{program}` is not on PATH here; `{py} -m pip` runs it"),
                        )
                    }),
                    _ => None,
                };
                match replacement.and_then(|(with, note)| {
                    replace_first_word(&text, &program, &with).map(|t| (t, note))
                }) {
                    Some((new_text, note)) => {
                        text = new_text;
                        rewritten_any = true;
                        notes.push(note);
                    }
                    None => {
                        return GroundedCommand::Unrunnable {
                            reason: format!(
                                "`{program}` is not on the PATH a worker has in this worktree, \
                                 so `{}` cannot run here",
                                shown_command(command)
                            ),
                            program,
                        }
                    }
                }
            }
        }
        let joined = match segment.connector_before {
            None => text,
            Some(ShellConnector::And) => format!("&& {text}"),
            Some(ShellConnector::Or) => format!("|| {text}"),
            Some(ShellConnector::Seq) => format!("; {text}"),
        };
        rendered.push(joined);
    }
    if !rewritten_any {
        return GroundedCommand::Runnable;
    }
    GroundedCommand::Rewritten {
        command: rendered.join(" ").replace(" ; ", "; "),
        note: notes.join("; "),
    }
}

/// 2026-09-29 (M5): whether `program` resolves for a check run in `dir` —
/// on the same PATH the worker's shell and verify's checks get
/// ([`super::shell::child_process_env`]: the worktree's prepared environment
/// first, then the login-shell PATH), falling back to this process's PATH.
pub(crate) fn program_resolves_for(dir: &Path, login_path: Option<&str>, program: &str) -> bool {
    if SHELL_BUILTINS.contains(&program) {
        return true;
    }
    let env = super::shell::child_process_env(Some(dir), login_path);
    let path = env
        .iter()
        .find(|(key, _)| key == "PATH")
        .map(|(_, value)| value.clone())
        .or_else(|| login_path.map(str::to_string))
        .or_else(|| std::env::var("PATH").ok());
    crate::agents::platform_extensions::worktree_env::resolve_program(program, path.as_deref(), dir)
        .is_some()
}

/// The command an acceptance criterion would run, in the shapes the probe
/// synthesis reads (`` `cmd` exits N ``, `` run `cmd` ``, `` `cmd` passes ``,
/// a plain known command line).
pub(crate) fn criterion_command(criterion: &str) -> Option<String> {
    let text = criterion
        .strip_prefix(UNVERIFIED_MARKER_PREFIX)
        .unwrap_or(criterion)
        .trim();
    let captured = COMMAND_EXACT_LINES_RE
        .captures(text)
        .or_else(|| COMMAND_EXIT_RE.captures(text))
        .and_then(|caps| caps.get(1).map(|m| m.as_str().trim().to_string()));
    if captured.is_some() {
        return captured;
    }
    let plain = PLAIN_COMMAND_EXIT_RE
        .captures(text)
        .or_else(|| COMMAND_PASSES_RE.captures(text))
        .or_else(|| RUN_COMMAND_RE.captures(text))
        .and_then(|caps| caps.get(1).map(|m| m.as_str().trim().to_string()))?;
    let first = shell_words(&plain).into_iter().next()?;
    is_known_program(&first).then_some(plain)
}

/// 2026-09-29 (M5): every command in `text` a worker would be asked to run,
/// in order, deduplicated: a line's criterion command ([`criterion_command`]:
/// `` `cmd` exits N ``, `` run `cmd` ``, …, whatever its program), and any
/// other backtick-quoted span whose program the classification table knows.
pub(crate) fn commands_named_in(text: &str) -> Vec<String> {
    static SPAN_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"`([^`\n]{2,300})`").unwrap());
    let mut out: Vec<String> = Vec::new();
    for line in text.lines() {
        let line = line
            .trim()
            .trim_start_matches(['-', '*'])
            .trim_start()
            .trim_start_matches("Acceptance criterion:")
            .trim();
        if let Some(command) = criterion_command(line) {
            if !out.contains(&command) {
                out.push(command);
            }
        }
    }
    for caps in SPAN_RE.captures_iter(text) {
        let span = caps[1].trim().to_string();
        let Some(first) = shell_words(&span).into_iter().next() else {
            continue;
        };
        if span.contains(' ') && is_known_program(&first) && !out.contains(&span) {
            out.push(span);
        }
    }
    out
}

/// One acceptance criterion after [`ground_command`]: the text to probe
/// (rewritten when needed), or why it cannot run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GroundedCriterion {
    AsWritten,
    Rewritten { text: String, note: String },
    Unrunnable { reason: String },
}

/// 2026-09-29 (M5): ground one criterion's command against the host.
pub fn ground_criterion(criterion: &str, resolves: &dyn Fn(&str) -> bool) -> GroundedCriterion {
    let Some(command) = criterion_command(criterion) else {
        return GroundedCriterion::AsWritten;
    };
    match ground_command(&command, resolves) {
        GroundedCommand::Runnable => GroundedCriterion::AsWritten,
        GroundedCommand::Rewritten {
            command: rewritten,
            note,
        } => GroundedCriterion::Rewritten {
            text: criterion.replacen(&command, &rewritten, 1),
            note,
        },
        GroundedCommand::Unrunnable { reason, .. } => GroundedCriterion::Unrunnable { reason },
    }
}

/// 2026-09-29 (M5): a detected `pytest`/`py.test` check whose executable does
/// not resolve becomes `<python> -m pytest …` when an interpreter does; any
/// other check is returned unchanged.
fn ground_detected_check(check: Check, resolves: &dyn Fn(&str) -> bool) -> Check {
    let Exec::Direct { program, args } = &check.exec else {
        return check;
    };
    if !matches!(program.as_str(), "pytest" | "py.test") || resolves(program) {
        return check;
    }
    let Some(python) = ["python", "python3"].into_iter().find(|p| resolves(p)) else {
        return check;
    };
    let mut grounded_args = vec!["-m".to_string(), "pytest".to_string()];
    grounded_args.extend(args.iter().cloned());
    let mut grounded = Check::direct_owned(python, grounded_args);
    grounded.is_smoke = check.is_smoke;
    grounded
}

// ── 2026-09-29 (S2, b2 forensics, sphinx-10323): criteria must be runnable ──
// where the change lives. The goal's only acceptance criterion was `npm run
// test`, written for a Python fix after the Node bootstrap had failed; the
// reviewer then answered UNCERTAIN because it had not been run.

/// The ecosystem a command belongs to, from the program it runs (the first
/// segment of a `cd x && …` chain that names one): Node package managers and
/// runners, Python interpreters and runners, `cargo`/`rustc`, `go`. `None`
/// for anything else (a shell builtin, `make`, an unknown program): such a
/// command is never dropped for its ecosystem.
pub(crate) fn command_ecosystem(command: &str) -> Option<Ecosystem> {
    for segment in split_shell_segments(command) {
        let first_part = segment.text.split('|').next().unwrap_or(&segment.text);
        let words = shell_words(first_part);
        let Some(index) = program_word_index(&words) else {
            continue;
        };
        let base = program_base(words[index].trim_start_matches('('));
        let found = if NODE_PACKAGE_MANAGERS.contains(&base.as_str())
            || matches!(
                base.as_str(),
                "node" | "npx" | "tsc" | "jest" | "vitest" | "mocha" | "karma"
            ) {
            Some(Ecosystem::Node)
        } else if is_python_interpreter(&base)
            || matches!(
                base.as_str(),
                "pytest" | "py.test" | "tox" | "nox" | "pip" | "pip3" | "coverage"
            )
        {
            Some(Ecosystem::Python)
        } else if matches!(base.as_str(), "cargo" | "rustc") {
            Some(Ecosystem::Rust)
        } else if base == "go" {
            Some(Ecosystem::Go)
        } else {
            None
        };
        if found.is_some() {
            return found;
        }
    }
    None
}

/// Pure: why an acceptance criterion's command is dropped from the criteria,
/// or `None` to keep it. Dropped when (i) its ecosystem is not one the
/// change touches (`changed` empty means "not known": nothing is dropped on
/// that ground), or (ii) that ecosystem's environment bootstrap failed
/// (`bootstrap_failed`). A criterion with no command, or a command no
/// ecosystem claims, is kept.
pub(crate) fn criterion_drop_reason(
    criterion: &str,
    changed: &std::collections::BTreeSet<Ecosystem>,
    bootstrap_failed: &dyn Fn(Ecosystem) -> bool,
) -> Option<String> {
    let command = criterion_command(criterion)?;
    let ecosystem = command_ecosystem(&command)?;
    if !changed.is_empty() && !changed.contains(&ecosystem) {
        let touched: Vec<&str> = changed.iter().map(|e| e.label()).collect();
        return Some(format!(
            "dropped: `{}` is a {} command, but the change is in {} files, where it cannot show \
             the change works",
            shown_command(&command),
            ecosystem.label(),
            touched.join("/")
        ));
    }
    if bootstrap_failed(ecosystem) {
        return Some(format!(
            "dropped: the {} environment bootstrap failed, so `{}` cannot run here",
            ecosystem.label(),
            shown_command(&command)
        ));
    }
    None
}

/// What [`criterion_drop_reason`] reads about `dir`: the ecosystems of what
/// the branch changed (the working tree plus commits since the fork point;
/// empty when not a git checkout) and the ecosystems whose host bootstrap
/// failed for this goal worktree.
fn criteria_ecosystem_context(
    dir: &Path,
) -> (
    std::collections::BTreeSet<Ecosystem>,
    std::collections::BTreeSet<Ecosystem>,
) {
    let mut paths: Vec<String> = Vec::new();
    if let Some(changes) = git_changes_under(dir) {
        if let Some(committed) =
            changes_since_branch_fork_point(&changes.root, &changes.relative_dir)
        {
            paths.extend(committed);
        }
        paths.extend(changes.paths);
    }
    let changed = changed_ecosystems(&paths);
    let mut failed = std::collections::BTreeSet::new();
    if let Some(run_id) = worktree_env::goal_worktree_run_id(dir) {
        for ecosystem in [
            Ecosystem::Python,
            Ecosystem::Node,
            Ecosystem::Rust,
            Ecosystem::Go,
        ] {
            let relevant = std::collections::BTreeSet::from([ecosystem]);
            if matches!(
                worktree_env::environment_readiness(&run_id, Some(&relevant)),
                worktree_env::EnvironmentReadiness::Failed(_)
            ) {
                failed.insert(ecosystem);
            }
        }
    }
    (changed, failed)
}

/// [`synthesize_probe_checks`] over criteria grounded against the host
/// ([`ground_criterion`]): a rewritten criterion is probed in its runnable
/// form (the check's label says so), and one whose program cannot be found
/// gets no probe — it is recorded as NOT RUN with the reason, never run into
/// a certain exit 127 and never reported as a code failure.
fn grounded_probe_checks(
    dir: &Path,
    criteria: &[String],
    explicit_command: Option<&str>,
    resolves: &dyn Fn(&str) -> bool,
) -> (Vec<(Check, usize)>, Vec<CriterionRecord>) {
    let grounded: Vec<GroundedCriterion> = criteria
        .iter()
        .map(|criterion| ground_criterion(criterion, resolves))
        .collect();
    let texts: Vec<String> = criteria
        .iter()
        .zip(&grounded)
        .map(|(criterion, g)| match g {
            GroundedCriterion::Rewritten { text, .. } => text.clone(),
            _ => criterion.clone(),
        })
        .collect();
    // S2: a command that cannot run where the change lives is dropped from
    // the criteria, with the reason on the record.
    let (changed, bootstrap_failed) = criteria_ecosystem_context(dir);
    let dropped: Vec<Option<String>> = criteria
        .iter()
        .map(|criterion| {
            criterion_drop_reason(criterion, &changed, &|e| bootstrap_failed.contains(&e))
                .or_else(|| whole_suite_superseded_reason(criterion, criteria))
        })
        .collect();
    let (probes, mut records) = synthesize_probe_checks(dir, &texts, explicit_command);
    let mut kept = Vec::with_capacity(probes.len());
    for (mut probe, index) in probes {
        if dropped[index].is_some() && records[index].status != CriterionStatus::CoveredByCommand {
            continue;
        }
        match &grounded[index] {
            GroundedCriterion::Unrunnable { reason } => {
                records[index].status = CriterionStatus::NotRun;
                records[index].reason = Some(format!("un-runnable on this host: {reason}"));
                continue;
            }
            GroundedCriterion::Rewritten { note, .. } => {
                probe.label = format!("{} (rewritten for this host: {note})", probe.label);
            }
            GroundedCriterion::AsWritten => {}
        }
        kept.push((probe, index));
    }
    for (record, original) in records.iter_mut().zip(criteria) {
        record.criterion = original.clone();
    }
    for (record, reason) in records.iter_mut().zip(&dropped) {
        if let Some(reason) = reason {
            if matches!(
                record.status,
                CriterionStatus::NotRun | CriterionStatus::NotCheckable
            ) {
                record.status = CriterionStatus::Dropped;
                record.reason = Some(reason.clone());
            }
        }
    }
    (kept, records)
}

pub(crate) fn node_manager_uses_corepack(manager: &str) -> bool {
    matches!(manager, "pnpm" | "yarn")
        && which::which(manager).is_err()
        && which::which("corepack").is_ok()
}

/// Prefer an explicit packageManager. An extra stale lock must not force a
/// missing executable when the repo also supports the installed manager.
pub(crate) fn detect_node_package_manager(dir: &Path) -> &'static str {
    detect_node_package_manager_with(dir, |program| which::which(program).is_ok())
}

fn detect_node_package_manager_with(dir: &Path, available: impl Fn(&str) -> bool) -> &'static str {
    let package: serde_json::Value = std::fs::read_to_string(dir.join("package.json"))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    if let Some(declared) = package
        .get("packageManager")
        .and_then(|value| value.as_str())
    {
        match declared.split('@').next().unwrap_or_default() {
            "npm" => return "npm",
            "pnpm" => return "pnpm",
            "yarn" => return "yarn",
            "bun" => return "bun",
            _ => {}
        }
    }
    if dir.join("pnpm-lock.yaml").exists() {
        let requires_pnpm = dir.join("pnpm-workspace.yaml").exists()
            || package
                .get("scripts")
                .and_then(|value| value.as_object())
                .is_some_and(|scripts| {
                    scripts
                        .values()
                        .any(|script| script.as_str().is_some_and(|text| text.contains("pnpm")))
                });
        if !requires_pnpm
            && dir.join("package-lock.json").exists()
            && !available("pnpm")
            && available("npm")
        {
            return "npm";
        }
        "pnpm"
    } else if dir.join("yarn.lock").exists() {
        "yarn"
    } else if dir.join("bun.lockb").exists() || dir.join("bun.lock").exists() {
        "bun"
    } else {
        "npm"
    }
}

/// Script name → command from `package.json`'s `scripts` object. Tolerant: a
/// missing or malformed file yields an empty map rather than an error. The
/// command text is needed to tell a real `test` script from the `npm init`
/// placeholder.
fn read_package_scripts(dir: &Path) -> HashMap<String, String> {
    let Ok(text) = std::fs::read_to_string(dir.join("package.json")) else {
        return HashMap::new();
    };
    let Ok(json) = serde_json::from_str::<serde_json::Value>(&text) else {
        return HashMap::new();
    };
    json.get("scripts")
        .and_then(|scripts| scripts.as_object())
        .map(|scripts| {
            scripts
                .iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_string()))
                .collect()
        })
        .unwrap_or_default()
}

/// The Makefile target to run, preferring `test` over `check`. `None` when
/// there is no Makefile or it exposes neither target.
fn makefile_check_target(dir: &Path) -> Option<String> {
    let path = ["Makefile", "makefile", "GNUmakefile"]
        .iter()
        .map(|name| dir.join(name))
        .find(|candidate| candidate.exists())?;
    let text = std::fs::read_to_string(&path).ok()?;
    let has_target = |name: &str| {
        let colon = format!("{name}:");
        let assign = format!("{name}:=");
        let spaced = format!("{name} :");
        text.lines().any(|line| {
            (line.starts_with(&colon) && !line.starts_with(&assign)) || line.starts_with(&spaced)
        })
    };
    if has_target("test") {
        Some("test".to_string())
    } else if has_target("check") {
        Some("check".to_string())
    } else {
        None
    }
}

// --- execution --------------------------------------------------------------

/// The process a `Direct` or `Shell` check spawns (`None` for the in-process
/// markdown and probe checks). Lane R62b: the child gets
/// [`super::shell::child_process_env`], the same environment the `shell` tool
/// gives the worker's commands. Before this, checks inherited the process
/// PATH, so `python3` could resolve to a different interpreter than the one
/// the worker had just used successfully in its shell.
fn check_command(
    check: &Check,
    dir: &Path,
    login_path: Option<&str>,
    guard_completion: bool,
    guard_scratch: Option<&Path>,
    guard_read_only_paths: &[PathBuf],
) -> Option<tokio::process::Command> {
    if guard_completion {
        let sandbox = super::shell::network_sandbox_launcher()?;
        let scratch = guard_scratch?;
        let profile = guard_completion_sandbox_profile(dir, scratch, guard_read_only_paths)?;
        let mut command = tokio::process::Command::new(sandbox);
        command.args(["-p", profile.as_str()]);
        match &check.exec {
            Exec::Direct { program, args } => {
                command.arg(program).args(args);
            }
            Exec::Shell(command_line) => {
                #[cfg(not(windows))]
                {
                    let shell = if Path::new("/bin/bash").is_file() {
                        "bash"
                    } else {
                        "sh"
                    };
                    let shell_path = if shell == "bash" {
                        "/bin/bash"
                    } else {
                        "/bin/sh"
                    };
                    command.arg(shell_path);
                    if shell == "bash" {
                        command.arg("-o").arg("pipefail");
                    }
                    let script = if shell == "bash" {
                        format!("export SHELLOPTS; {command_line}")
                    } else {
                        command_line.clone()
                    };
                    command.arg("-c").arg(script);
                }
                #[cfg(windows)]
                {
                    let _ = command_line;
                    return None;
                }
            }
            Exec::Markdown { .. } | Exec::Probe(_) => return None,
        }
        command.current_dir(dir).env_clear();
        command.envs(crate::security_autopatch::gate_env(std::env::vars()));
        command
            .env("HOME", scratch)
            .env("TMPDIR", scratch)
            .env("CARGO_TARGET_DIR", scratch.join("cargo-target"))
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .env("PYTHONPYCACHEPREFIX", scratch.join("pycache"));
        if let Some(path) = login_path {
            command.env("PATH", path);
        }
        return Some(command);
    }
    let mut command = match &check.exec {
        Exec::Direct { program, args } => {
            let mut command = tokio::process::Command::new(program);
            command.args(args);
            command
        }
        Exec::Shell(command_line) => shell_command(command_line),
        Exec::Markdown { .. } | Exec::Probe(_) => return None,
    };
    command
        .current_dir(dir)
        .envs(super::shell::child_process_env(Some(dir), login_path));
    Some(command)
}

fn seatbelt_path(path: &Path) -> Option<String> {
    let path = path.to_str()?;
    Some(format!(
        "\"{}\"",
        path.replace('\\', "\\\\").replace('"', "\\\"")
    ))
}

#[cfg(target_os = "macos")]
fn uid_login_home() -> Option<PathBuf> {
    use std::ffi::CStr;
    let size = unsafe { libc::sysconf(libc::_SC_GETPW_R_SIZE_MAX) };
    let mut buffer = vec![0u8; if size > 0 { size as usize } else { 16 * 1024 }];
    let mut entry = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut result = std::ptr::null_mut();
    let status = unsafe {
        libc::getpwuid_r(
            libc::geteuid(),
            entry.as_mut_ptr(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            &mut result,
        )
    };
    if status != 0 || result.is_null() {
        return None;
    }
    let entry = unsafe { entry.assume_init() };
    if entry.pw_dir.is_null() {
        return None;
    }
    let path = unsafe { CStr::from_ptr(entry.pw_dir) }.to_string_lossy();
    (!path.is_empty()).then(|| PathBuf::from(path.as_ref()))
}

#[cfg(not(target_os = "macos"))]
fn uid_login_home() -> Option<PathBuf> {
    None
}

/// Guard tests run in a disposable worktree under private scratch. They may
/// read that tree and selected source Git objects, but cannot read the
/// operator's home/Keychain, access the network, or write Git metadata.
fn guard_completion_sandbox_profile(
    dir: &Path,
    scratch: &Path,
    read_only_paths: &[PathBuf],
) -> Option<String> {
    let mut homes = vec![PathBuf::from("/Users")];
    if let Some(home) = uid_login_home() {
        homes.push(home);
    }
    if let Some(home) = std::env::var_os("HOME")
        .map(PathBuf::from)
        .and_then(|p| p.canonicalize().ok())
    {
        homes.push(home);
    }
    // HOME can be overridden for a test process; also deny the conventional
    // login home derived from the daemon's account name.
    if let Some(user) = std::env::var_os("USER") {
        let login_home = PathBuf::from("/Users").join(user);
        if let Ok(home) = login_home.canonicalize() {
            if !homes.contains(&home) {
                homes.push(home);
            }
        }
    }
    let dir = dir.canonicalize().ok()?;
    let scratch = scratch.canonicalize().ok()?;
    let scratch_root = dir.parent()?.canonicalize().ok()?;
    if !dir.starts_with(&scratch_root) || !scratch.starts_with(&scratch_root) {
        return None;
    }
    let output = std::process::Command::new("/usr/bin/git")
        .args([
            "-C",
            dir.to_str()?,
            "rev-parse",
            "--path-format=absolute",
            "--git-common-dir",
        ])
        .env_clear()
        .env("HOME", &scratch)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let common = PathBuf::from(String::from_utf8(output.stdout).ok()?.trim())
        .canonicalize()
        .ok()?;
    let worktree = seatbelt_path(&dir)?;
    let scratch = seatbelt_path(&scratch)?;
    let scratch_root = seatbelt_path(&scratch_root)?;
    let common = seatbelt_path(&common)?;
    let git_marker = seatbelt_path(&dir.join(".git"))?;
    let mut deny_homes = String::new();
    let mut deny_keychains = String::new();
    for home in homes {
        let keychain_path = home.join("Library/Keychains");
        let home = seatbelt_path(&home)?;
        let keychains = seatbelt_path(&keychain_path)?;
        deny_homes.push_str(&format!("(deny file-read* (subpath {home}))"));
        deny_keychains.push_str(&format!("(deny file-read* (subpath {keychains}))"));
    }
    let mut extra_reads = String::new();
    let mut extra_write_denies = String::new();
    for path in read_only_paths {
        let literal = seatbelt_path(&path.canonicalize().ok()?)?;
        extra_reads.push_str(&format!("(allow file-read* (subpath {literal}))"));
        extra_write_denies.push_str(&format!("(deny file-write* (subpath {literal}))"));
    }
    Some(format!(
        "(version 1)(allow default)\
         (deny network-outbound)(deny network-inbound)(deny network-bind)\
         {deny_homes}\
         (allow file-read* (subpath {worktree}))\
         (allow file-read* (subpath {scratch}))\
         (allow file-read* (subpath {common}))\
         {extra_reads}\
         {deny_keychains}\
         (deny file-write* (subpath \"/\"))\
         (allow file-write* (subpath {scratch_root}))\
         (deny file-write* (literal {git_marker}))\
         (deny file-write* (subpath {common}))\
         {extra_write_denies}\
         (deny mach-lookup (global-name \"com.apple.securityd\"))\
         (deny mach-lookup (global-name \"com.apple.securityd.xpc\"))"
    ))
}

/// Stale-bytecode evidence (b5 sphinx forensics): a fixed file was byte-identical
/// to the reference fix 44 s in and was lost, because the "with the fix" check
/// ran baseline code from a `.pyc` whose recorded source mtime and size still
/// matched (the worker's `git checkout <base> -- f; run; git checkout HEAD -- f`
/// and the host's own baseline swap rewrite a file within one second). So no
/// check reads bytecode compiled from a different source state: the child never
/// writes bytecode and reads/writes it only under a directory created for this
/// one run. Both variables are inert for anything that is not Python.
const PYTHON_NO_BYTECODE_ENV: (&str, &str) = ("PYTHONDONTWRITEBYTECODE", "1");
/// The variable that points Python's bytecode cache at a per-run directory.
const PYTHON_PYCACHE_PREFIX_ENV: &str = "PYTHONPYCACHEPREFIX";

/// Give `command` the bytecode-isolating environment of one check run. The
/// returned directory is the run's private cache prefix; keep it alive for the
/// life of the child, and it is removed when dropped.
pub(crate) fn isolate_bytecode(command: &mut tokio::process::Command) -> Option<tempfile::TempDir> {
    command.env(PYTHON_NO_BYTECODE_ENV.0, PYTHON_NO_BYTECODE_ENV.1);
    let dir = tempfile::Builder::new()
        .prefix("permagent-pycache-")
        .tempdir()
        .ok()?;
    command.env(PYTHON_PYCACHE_PREFIX_ENV, dir.path());
    Some(dir)
}

async fn run_check(
    check: &Check,
    dir: &Path,
    timeout_secs: u64,
    login_path: Option<&str>,
) -> CheckOutcome {
    run_check_with_guard_policy(check, dir, timeout_secs, login_path, false, &[]).await
}

async fn run_check_with_guard_policy(
    check: &Check,
    dir: &Path,
    timeout_secs: u64,
    login_path: Option<&str>,
    guard_completion: bool,
    guard_read_only_paths: &[PathBuf],
) -> CheckOutcome {
    if let Exec::Markdown { files } = &check.exec {
        return run_markdown_checks(files, timeout_secs).await;
    }
    if let Exec::Probe(kind) = &check.exec {
        if guard_completion {
            return CheckOutcome::SpawnError(
                "acceptance-criterion command probes are disabled for Guard completion verification".into(),
            );
        }
        return run_probe_check(kind, dir, timeout_secs, login_path).await;
    }
    let guard_scratch = if guard_completion {
        let Some(root) = dir.parent() else {
            return CheckOutcome::SpawnError(
                "disposable checkout has no private scratch parent".into(),
            );
        };
        match tempfile::Builder::new()
            .prefix("guard-test-")
            .tempdir_in(root)
        {
            Ok(dir) => Some(dir),
            Err(error) => {
                return CheckOutcome::SpawnError(format!(
                    "could not create private verification scratch: {error}"
                ))
            }
        }
    } else {
        None
    };
    let Some(mut command) = check_command(
        check,
        dir,
        login_path,
        guard_completion,
        guard_scratch.as_ref().map(tempfile::TempDir::path),
        guard_read_only_paths,
    ) else {
        return CheckOutcome::SpawnError(
            "the required isolated Guard verification runner is unavailable for this check".into(),
        );
    };
    // Ordinary verification keeps its isolated bytecode cache. Guard mode
    // already points Python's cache at its private Seatbelt-allowed scratch;
    // the generic helper would create a cache outside that boundary.
    let _bytecode_dir = if guard_completion {
        None
    } else {
        isolate_bytecode(&mut command)
    };
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // Backstop only: it reaps the direct child. The group kill in
        // `wait_bounded_in_group` is what reaps the tree.
        .kill_on_drop(true);
    lead_own_process_group(&mut command);

    // permagent-dispatch: seam=verifier_command_v1 class=excluded reason=deterministic_local authority=verification_contract
    let child = match command.spawn() {
        Ok(child) => child,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return CheckOutcome::ToolMissing;
        }
        Err(error) => return CheckOutcome::SpawnError(error.to_string()),
    };

    match wait_bounded_in_group(child, timeout_secs, CHECK_OUTPUT_CAP_BYTES).await {
        BoundedRun::Exited(output) => {
            if output.status.success() {
                CheckOutcome::Passed {
                    output: combine_streams(&output.stdout, &output.stderr),
                }
            } else {
                CheckOutcome::Failed {
                    exit_code: output.status.code(),
                    output: combine_streams(&output.stdout, &output.stderr),
                }
            }
        }
        BoundedRun::TimedOut => CheckOutcome::TimedOut,
        BoundedRun::OutputCapExceeded => CheckOutcome::Failed {
            exit_code: None,
            output: output_cap_reason(CHECK_OUTPUT_CAP_BYTES),
        },
        BoundedRun::Io(error) => CheckOutcome::SpawnError(error),
    }
}

/// Most combined stdout+stderr a check or baseline run may produce before it is
/// killed and counted as failed. b19 (sphinx-doc__sphinx-9320): a runaway pytest
/// wrote a 15.7 GB capture temp file and took the disk below the benchmark's
/// floor; the harness's own capture was unbounded too, so a test that prints
/// forever could do the same to the host. 32 MiB is far above any real test
/// log (the verifier tails the output it shows) and far below a disk.
pub(crate) const CHECK_OUTPUT_CAP_BYTES: usize = 32 * 1024 * 1024;

/// The failure text for a check killed by [`CHECK_OUTPUT_CAP_BYTES`].
pub(crate) fn output_cap_reason(cap_bytes: usize) -> String {
    format!(
        "output exceeded {} MiB: the check was killed (a test that prints without end must not fill the disk)",
        cap_bytes / (1024 * 1024)
    )
}

/// Make the spawned child the leader of its own process group (unix) so a
/// timeout or cancel can kill the whole tree. b19: `bash -c "... python -m
/// pytest"` outlived its task by 36 minutes because dropping the `Child` kills
/// only `bash`; pytest was reparented to launchd and kept running. Windows has
/// no process groups here; `kill_on_drop` stays the only reaper there.
pub(crate) fn lead_own_process_group(command: &mut tokio::process::Command) {
    #[cfg(unix)]
    command.process_group(0);
    #[cfg(not(unix))]
    let _ = command;
}

/// How a [`wait_bounded_in_group`] run ended.
pub(crate) enum BoundedRun {
    Exited(std::process::Output),
    TimedOut,
    OutputCapExceeded,
    Io(String),
}

enum DrainStop {
    Cap,
    Io(std::io::Error),
}

/// Read `stream` to EOF, keeping at most `cap` bytes, and stop with
/// [`DrainStop::Cap`] as soon as `total` (shared by both streams) passes `cap`.
async fn drain_capped<R: tokio::io::AsyncRead + Unpin>(
    mut stream: R,
    total: &std::sync::atomic::AtomicUsize,
    cap: usize,
) -> Result<Vec<u8>, DrainStop> {
    use std::sync::atomic::Ordering;
    use tokio::io::AsyncReadExt;
    let mut kept = Vec::new();
    // Heap, not `[u8; N]`: this future is inlined into every check's future,
    // and a stack array here overflowed a test thread's 2 MiB stack (b19 gate).
    let mut buffer = vec![0_u8; 16 * 1024];
    loop {
        let read = stream.read(&mut buffer).await.map_err(DrainStop::Io)?;
        if read == 0 {
            return Ok(kept);
        }
        if total.fetch_add(read, Ordering::Relaxed) + read > cap {
            return Err(DrainStop::Cap);
        }
        kept.extend_from_slice(&buffer[..read]);
    }
}

/// `Child::wait_with_output` with the two holes b19 found closed: the wait is
/// bounded by `timeout_secs` (0 = unbounded) AND by `cap` bytes of combined
/// output, and every way out kills the child's whole process group (the child
/// must have been spawned with [`lead_own_process_group`]) BEFORE the `Child`
/// is dropped, so a grandchild like `pytest` under `bash -c` dies with it.
/// Stdout and stderr are drained concurrently so a chatty check cannot
/// deadlock on a full pipe.
pub(crate) async fn wait_bounded_in_group(
    mut child: tokio::process::Child,
    timeout_secs: u64,
    cap: usize,
) -> BoundedRun {
    let pid = child.id();
    let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
        return BoundedRun::Io("check stdout/stderr were not piped".to_string());
    };
    let total = std::sync::atomic::AtomicUsize::new(0);
    // Boxed for the same reason the drain buffer is heap-allocated: keep the
    // caller's future small.
    let work = Box::pin(async {
        tokio::try_join!(
            async { child.wait().await.map_err(DrainStop::Io) },
            drain_capped(stdout, &total, cap),
            drain_capped(stderr, &total, cap),
        )
    });
    let result = if timeout_secs > 0 {
        tokio::time::timeout(Duration::from_secs(timeout_secs), work)
            .await
            .ok()
    } else {
        Some(work.await)
    };
    // Whatever the outcome, nothing the check started may outlive it.
    if let Some(pid) = pid {
        crate::agents::platform_extensions::goal_engine::kill_process_group(pid);
    }
    let _ = child.start_kill();
    let _ = child.wait().await;
    match result {
        None => BoundedRun::TimedOut,
        Some(Ok((status, stdout, stderr))) => BoundedRun::Exited(std::process::Output {
            status,
            stdout,
            stderr,
        }),
        Some(Err(DrainStop::Cap)) => BoundedRun::OutputCapExceeded,
        Some(Err(DrainStop::Io(error))) => BoundedRun::Io(error.to_string()),
    }
}

/// Deterministic markdown hygiene for both tracked and newly-created files.
/// This intentionally checks syntax-shaped defects only: trailing whitespace,
/// empty inline destinations, and malformed reference definitions.
async fn run_markdown_checks(files: &[PathBuf], timeout_secs: u64) -> CheckOutcome {
    let reference = Regex::new(r"^\s*\[[^\]]+\]:\s*(\S.*)$").expect("static regex");
    let mut findings = Vec::new();
    for path in files {
        let path_for_read = path.clone();
        let read = tokio::task::spawn_blocking(move || -> std::io::Result<Vec<u8>> {
            let metadata = std::fs::symlink_metadata(&path_for_read)?;
            if metadata.file_type().is_symlink() || !metadata.file_type().is_file() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "not a regular non-symlink file",
                ));
            }
            if metadata.len() > MAX_MARKDOWN_BYTES {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "file exceeds markdown verification size limit",
                ));
            }
            let mut bytes = Vec::with_capacity(metadata.len() as usize);
            std::fs::File::open(&path_for_read)?
                .take(MAX_MARKDOWN_BYTES + 1)
                .read_to_end(&mut bytes)?;
            if bytes.len() as u64 > MAX_MARKDOWN_BYTES {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "file exceeds markdown verification size limit",
                ));
            }
            Ok(bytes)
        });
        let read = if timeout_secs > 0 {
            match tokio::time::timeout(Duration::from_secs(timeout_secs), read).await {
                Ok(result) => result,
                Err(_) => return CheckOutcome::TimedOut,
            }
        } else {
            read.await
        };
        let bytes = match read {
            Ok(Ok(bytes)) => bytes,
            Ok(Err(error)) => {
                findings.push(format!("{}: cannot read: {error}", path.display()));
                continue;
            }
            Err(error) => {
                findings.push(format!("{}: read task failed: {error}", path.display()));
                continue;
            }
        };
        let text = match String::from_utf8(bytes) {
            Ok(text) => text,
            Err(_) => {
                findings.push(format!("{}: not valid UTF-8", path.display()));
                continue;
            }
        };
        for (line_number, line) in text.lines().enumerate() {
            if line.ends_with(' ') || line.ends_with('\t') {
                findings.push(format!(
                    "{}:{}: trailing whitespace",
                    path.display(),
                    line_number + 1
                ));
            }
            if let Some(start) = line.find("](") {
                let destination = line.get(start + 2..).unwrap_or("");
                let inside_parens = destination
                    .split_once(')')
                    .map(|(inside, _)| inside)
                    .unwrap_or("");
                if !destination.contains(')') || inside_parens.trim().is_empty() {
                    findings.push(format!(
                        "{}:{}: inline link has an empty or unterminated destination",
                        path.display(),
                        line_number + 1
                    ));
                }
            }
            if line.contains("]: ") && !reference.is_match(line) {
                findings.push(format!(
                    "{}:{}: malformed link reference",
                    path.display(),
                    line_number + 1
                ));
            }
        }
    }
    if findings.is_empty() {
        CheckOutcome::Passed {
            output: String::new(),
        }
    } else {
        CheckOutcome::Failed {
            exit_code: Some(1),
            output: findings.join("\n"),
        }
    }
}

// ── R21c: acceptance-criteria probe checks ──────────────────────────────────
//
// When `select_checks` can offer nothing but a syntax-only smoke check (or
// nothing at all), the only way `verify` can produce a GENUINE, non-vacuous
// pass for a manifestless project is to check something the acceptance
// criteria actually asked for. This mirrors the file_exists/command_exit_zero
// vocabulary `orchestrator::checks_from_acceptance` already compiles from
// acceptance criteria for a different purpose (crediting a sibling goal's
// committed diff) — evaluated locally here for the same reason that code is
// evaluated locally there: this crate has no dependency on goose-server's
// `verification::checks`. `SymbolDefined` is new: neither that vocabulary nor
// checks.rs has a "does this symbol exist" check today, and the fizzbuzz-
// shaped defect this lane fixes needs exactly that.

/// Validate a probe-supplied path before any filesystem access (R44a/#A39):
/// reject an absolute path outright (a probe only ever checks inside the goal
/// worktree — the compiler that seeds these paths is supposed to have
/// relativised or dropped an absolute one already, but a probe must never
/// trust that and fall back to a silent host filesystem lookup) and reject
/// any path that could escape the worktree via `..` or another non-plain
/// component, mirroring the same guard [`normalize_supplied_changes`] already
/// applies to caller-supplied changed-file paths. Does not require the target
/// to exist — `FileExists` probes a path that may legitimately be absent —
/// so this only joins and validates, it never canonicalizes the candidate.
fn safe_probe_path(dir: &Path, rel_path: &str) -> Result<PathBuf, String> {
    let supplied = Path::new(rel_path);
    if supplied.is_absolute() {
        return Err(
            "is an absolute path — a probe can only check paths inside the goal worktree, \
             not the host filesystem"
                .to_string(),
        );
    }
    if supplied
        .components()
        .any(|component| !matches!(component, Component::Normal(_) | Component::CurDir))
    {
        return Err(
            "must be relative and cannot contain parent-directory traversal (`..`)".to_string(),
        );
    }
    Ok(dir.join(supplied))
}

/// Run one synthesized probe. `FileExists`/`SymbolDefined` are plain,
/// synchronous filesystem reads — cheap enough not to need the timeout.
/// `CommandExitsZero` delegates to the ordinary `Shell` path (same spawn,
/// timeout, and output-capture behavior as any other check) rather than
/// duplicating it.
async fn run_probe_check(
    kind: &ProbeKind,
    dir: &Path,
    timeout_secs: u64,
    login_path: Option<&str>,
) -> CheckOutcome {
    match kind {
        ProbeKind::FileExists(rel_path) => {
            let full_path = match safe_probe_path(dir, rel_path) {
                Ok(full_path) => full_path,
                Err(reason) => {
                    return CheckOutcome::SpawnError(format!(
                        "PROBE: cannot check `{rel_path}`: {reason}"
                    ));
                }
            };
            if full_path.is_file() {
                CheckOutcome::Passed {
                    output: format!("PROBE: `{rel_path}` exists."),
                }
            } else {
                CheckOutcome::Failed {
                    exit_code: None,
                    output: format!(
                        "PROBE: `{rel_path}` does not exist under `{}`.",
                        dir.display()
                    ),
                }
            }
        }
        ProbeKind::SymbolDefined { symbol, kind, file } => {
            let found = match file {
                Some(file) => {
                    if let Err(reason) = safe_probe_path(dir, file) {
                        return CheckOutcome::SpawnError(format!(
                            "PROBE: cannot check `{file}`: {reason}"
                        ));
                    }
                    find_symbol_definition_in_file(dir, file, symbol, *kind)
                }
                None => find_symbol_definition(dir, symbol, *kind),
            };
            match found {
                Some(location) => CheckOutcome::Passed {
                    output: format!(
                        "PROBE: {} `{symbol}` is defined at {location}.",
                        kind.label()
                    ),
                },
                None => CheckOutcome::Failed {
                    exit_code: None,
                    output: match file {
                        Some(file) => format!(
                            "PROBE: no {} named `{symbol}` was found in `{file}`.",
                            kind.label()
                        ),
                        None => format!(
                            "PROBE: no {} named `{symbol}` was found in the scanned source \
                             files under `{}`.",
                            kind.label(),
                            dir.display()
                        ),
                    },
                },
            }
        }
        ProbeKind::CommandExitsZero(command_line) => {
            // `run_check` -> `run_probe_check` -> `run_check` is a genuine
            // async cycle (a probe may resolve to an ordinary shell check),
            // so this edge must be boxed or the future would be infinitely
            // sized (E0733). One `Box::pin` anywhere in the cycle is enough;
            // put it here, on the rarer probe path, rather than taxing every
            // ordinary check.
            Box::pin(run_check(
                &Check::shell(command_line),
                dir,
                timeout_secs,
                login_path,
            ))
            .await
        }
    }
}

/// Bounded, best-effort symbol lookup (X-verify-3): a small, documented set of
/// per-language regexes for function/class definitions, scanned over the
/// verification directory's TOP-LEVEL files only — the same non-recursive
/// scope [`manifestless_checks`] itself uses, because the shape this probe
/// exists for is a small, manifestless scaffold, not a full repository walk.
/// Returns the first `relative/path:line` match, or `None`. A probe that
/// finds nothing here FAILS rather than being silently skipped: the scan
/// scope is part of what the probe mechanically checked, not a reason to call
/// the criterion unverifiable.
fn find_symbol_definition(dir: &Path, symbol: &str, kind: SymbolKind) -> Option<String> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_file())
        .collect();
    files.sort();
    for path in files {
        // A file whose extension has no pattern for `kind` is skipped, not a
        // reason to abandon the whole scan — `?` here would incorrectly bail
        // out of the entire function on the first unrecognized-extension
        // file (e.g. a README.md sorting before the actual source file).
        let Some(pattern) = symbol_pattern(&path, symbol, kind) else {
            continue;
        };
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        for (line_number, line) in text.lines().enumerate() {
            if pattern.is_match(line) {
                return Some(format!("{}:{}", relative_to(dir, &path), line_number + 1));
            }
        }
    }
    None
}

/// The same lookup as [`find_symbol_definition`], but scoped to exactly one
/// named file (R21b's structured `probe:symbol_defined path=… symbol=…
/// kind=…` grammar names the file explicitly, so there is no need to guess
/// via a directory scan — and no risk of matching a same-named symbol in an
/// unrelated file).
fn find_symbol_definition_in_file(
    dir: &Path,
    file: &str,
    symbol: &str,
    kind: SymbolKind,
) -> Option<String> {
    let path = dir.join(file);
    let pattern = symbol_pattern(&path, symbol, kind)?;
    let text = std::fs::read_to_string(&path).ok()?;
    for (line_number, line) in text.lines().enumerate() {
        if pattern.is_match(line) {
            return Some(format!("{file}:{}", line_number + 1));
        }
    }
    None
}

/// The per-language definition pattern for `symbol`, or `None` when the
/// file's extension has no recognized pattern for `kind` — the caller then
/// simply moves to the next file rather than matching a wrong language's
/// syntax.
fn symbol_pattern(path: &Path, symbol: &str, kind: SymbolKind) -> Option<Regex> {
    let escaped = regex::escape(symbol);
    let ext = path.extension().and_then(|e| e.to_str())?;
    let pattern = match (ext, kind) {
        ("py", SymbolKind::Function) => format!(r"^\s*(?:async\s+)?def\s+{escaped}\s*\("),
        ("py", SymbolKind::Class) => format!(r"^\s*class\s+{escaped}\s*[:\(]"),
        ("js" | "mjs" | "cjs" | "ts" | "tsx" | "jsx", SymbolKind::Function) => format!(
            r"^\s*(?:export\s+)?(?:default\s+)?(?:async\s+)?function\s*\*?\s+{escaped}\s*\(|^\s*(?:export\s+)?(?:const|let|var)\s+{escaped}\s*=\s*(?:async\s*)?(?:\(|function\b)"
        ),
        ("js" | "mjs" | "cjs" | "ts" | "tsx" | "jsx", SymbolKind::Class) => {
            format!(r"^\s*(?:export\s+)?(?:default\s+)?class\s+{escaped}\b")
        }
        ("rs", SymbolKind::Function) => {
            format!(r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?fn\s+{escaped}\s*[<(]")
        }
        ("rs", SymbolKind::Class) => {
            format!(r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:struct|enum|trait)\s+{escaped}\b")
        }
        ("go", SymbolKind::Function) => format!(r"^\s*func\s+(?:\([^)]*\)\s*)?{escaped}\s*\("),
        ("go", SymbolKind::Class) => format!(r"^\s*type\s+{escaped}\s+struct\b"),
        ("rb", SymbolKind::Function) => format!(r"^\s*def\s+(?:self\.)?{escaped}\b"),
        ("rb", SymbolKind::Class) => format!(r"^\s*class\s+{escaped}\b"),
        _ => return None,
    };
    Regex::new(&pattern).ok()
}

/// The marker `orchestrator::decompose_roadmap` prefixes a criterion with
/// when no repo check command grounds it — stripped, when present, before
/// probe matching so both the raw criterion and the marked form work.
const UNVERIFIED_MARKER_PREFIX: &str =
    "UNVERIFIED (no detected check command in this repo) — kept for human review: ";

/// "`<path>` exists" / "<path> exists" — a plain file-existence claim.
static FILE_EXISTS_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)`?([\w./-]+\.[A-Za-z0-9_]{1,10})`?\s+exists\b").unwrap());

/// "`<command>` exits 0" / "`<command>` exits with code 2".
static COMMAND_EXIT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)`([^`]{1,300})`\s+exits?(?:\s+with)?(?:\s+code)?\s+([0-9]{1,3})\b").unwrap()
});

/// "`<command>` exits 0 and prints exactly [the] N ... lines". This more
/// specific shape must be tried before [`COMMAND_EXIT_RE`] so verification
/// checks the observable output too, rather than stopping at the exit code.
static COMMAND_EXACT_LINES_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)`([^`]{1,300})`\s+exits?(?:\s+with)?(?:\s+code)?\s+0\s+and\s+prints?\s+exactly\s+(?:the\s+)?([0-9]{1,4})\b[^.]*\blines?\b",
    )
    .unwrap()
});

/// "defines a function named X" / "defines class X" / "function X is defined".
static SYMBOL_DEFINED_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\bdefines?\s+(?:a\s+)?(function|method|class)\s+(?:named\s+|called\s+)?`?(\w+)`?\b|\b(function|method|class)\s+(?:named\s+|called\s+)?`?(\w+)`?\s+is\s+defined\b",
    )
    .unwrap()
});

fn file_exists_probe(text: &str) -> Option<Check> {
    let caps = FILE_EXISTS_RE.captures(text)?;
    let path = caps.get(1)?.as_str().to_string();
    Some(Check::probe(
        format!("acceptance criterion: `{path}` exists"),
        ProbeKind::FileExists(path),
    ))
}

fn command_exit_probe(text: &str) -> Option<Check> {
    let caps = COMMAND_EXIT_RE.captures(text)?;
    let command = caps.get(1)?.as_str().trim().to_string();
    let expected: u16 = caps.get(2)?.as_str().parse().ok()?;
    exit_code_probe(command, expected)
}

/// Lane V1: a whole criterion that is a command line with no backticks —
/// "python3 -m pytest tests/x.py exits with code 0" (pylint-4970's card), or
/// "run `cmd`" / "`cmd` passes" with no exit phrase (read as exit 0). The
/// command must start with a program the classification table knows
/// ([`is_known_program`]), so prose such as "the suite passes" never becomes a
/// shell command.
static PLAIN_COMMAND_EXIT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)^(?:run\s+)?`?([^`]+?)`?\s+(?:exits?|returns?)(?:\s+with)?(?:\s+(?:exit\s+)?(?:code|status))?\s+([0-9]{1,3})\s*\.?$",
    )
    .unwrap()
});
/// Lane V1: "`cmd` passes" / "cmd succeeds" — exit 0. See [`PLAIN_COMMAND_EXIT_RE`].
static COMMAND_PASSES_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:run\s+)?`?([^`]+?)`?\s+(?:passes|succeeds)\s*\.?$").unwrap()
});
/// Lane V1: "run `cmd`" — exit 0. See [`PLAIN_COMMAND_EXIT_RE`].
static RUN_COMMAND_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^run\s+`([^`]+)`\s*\.?$").unwrap());

fn plain_command_probe(text: &str) -> Option<Check> {
    let (command, expected) = if let Some(caps) = PLAIN_COMMAND_EXIT_RE.captures(text) {
        (
            caps.get(1)?.as_str().trim().to_string(),
            caps.get(2)?.as_str().parse::<u16>().ok()?,
        )
    } else {
        let caps = COMMAND_PASSES_RE
            .captures(text)
            .or_else(|| RUN_COMMAND_RE.captures(text))?;
        (caps.get(1)?.as_str().trim().to_string(), 0)
    };
    let first = shell_words(&command).into_iter().next()?;
    if !is_known_program(&first) {
        return None;
    }
    exit_code_probe(command, expected)
}

/// The probe for "running `command` exits `expected`".
fn exit_code_probe(command: String, expected: u16) -> Option<Check> {
    if command.is_empty() {
        return None;
    }
    let probe_command = if expected == 0 {
        command.clone()
    } else {
        format!("( {command} ); _permagent_status=$?; test \"$_permagent_status\" -eq {expected}")
    };
    Some(Check::probe(
        format!("acceptance criterion: `{command}` exits {expected}"),
        ProbeKind::CommandExitsZero(probe_command),
    ))
}

fn command_exact_lines_probe(text: &str) -> Option<Check> {
    let caps = COMMAND_EXACT_LINES_RE.captures(text)?;
    let command = caps.get(1)?.as_str().trim().to_string();
    let expected: u16 = caps.get(2)?.as_str().parse().ok()?;
    if command.is_empty() {
        return None;
    }
    let probe_command = format!(
        "_permagent_output=$({command}); _permagent_status=$?; \
         test \"$_permagent_status\" -eq 0 && \
         if [ -z \"$_permagent_output\" ]; then _permagent_lines=0; \
         else _permagent_lines=$(printf '%s\\n' \"$_permagent_output\" | wc -l | tr -d ' '); fi; \
         test \"$_permagent_lines\" -eq {expected}"
    );
    Some(Check::probe(
        format!("acceptance criterion: `{command}` prints exactly {expected} lines"),
        ProbeKind::CommandExitsZero(probe_command),
    ))
}

fn symbol_defined_probe(text: &str) -> Option<Check> {
    let caps = SYMBOL_DEFINED_RE.captures(text)?;
    let (kind_word, symbol) = match (caps.get(1), caps.get(2), caps.get(3), caps.get(4)) {
        (Some(k), Some(s), _, _) => (k.as_str(), s.as_str()),
        (_, _, Some(k), Some(s)) => (k.as_str(), s.as_str()),
        _ => return None,
    };
    let kind = if kind_word.eq_ignore_ascii_case("class") {
        SymbolKind::Class
    } else {
        SymbolKind::Function
    };
    Some(Check::probe(
        format!(
            "acceptance criterion: {} `{symbol}` is defined",
            kind.label()
        ),
        ProbeKind::SymbolDefined {
            symbol: symbol.to_string(),
            kind,
            file: None,
        },
    ))
}

/// R35b (A32 root cause 2): "calling `f(args)` returns `value`" / "`f(args)`
/// == `value`" — the shape a model most often writes for a manifestless
/// single-file goal. Backtick-delimited on both sides so the call expression
/// and the expected value are unambiguous.
static CALL_RETURNS_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)`([A-Za-z_][\w.]*\([^()`]*\))`\s*(?:returns?|==)\s*`([^`]*)`").unwrap()
});

/// The same shape without backticks: "f(args) should return value", or
/// plainly "f(args) returns value" — the exact `"fizzbuzz(3) returns
/// 'Fizz'"` text A32 root cause 2 traced as the freeform criterion that fell
/// through to a vacuous smoke-only PASS.
static CALL_RETURNS_BARE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b([A-Za-z_][\w.]*\([^()\n]*\))\s+(?:should\s+return|returns?)\s+(.+)$")
        .unwrap()
});

/// A single, flat call expression — no nested calls or parens in the
/// argument list. [`call_returns_probe`] rejects anything else rather than
/// risk splicing something unexpected into the synthesized Python check.
static CALL_EXPR_SHAPE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z_][\w.]*\([^()]*\)$").unwrap());

/// "running `<cmd>` prints `<text>`" / "running `<cmd>` outputs `<text>`".
static RUN_STDOUT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)running\s+`([^`]{1,300})`\s+(?:prints?|outputs?)\s+`([^`]*)`").unwrap()
});

/// Normalize a captured value token into valid Python source: an
/// already-quoted string, `True`/`False`/`None`, a list/tuple literal, or a
/// number are used as-is; a bare word or phrase (the common unquoted-string
/// shape, e.g. "returns Fizz") is wrapped as a Python string literal via
/// Rust's `Debug` formatting — close enough to Python string-literal syntax
/// for the plain ASCII text these criteria are written in. Anything else
/// (unrecognized punctuation, characters that would make the shape
/// ambiguous) is rejected rather than guessed at.
fn python_literal_for_value(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with('\'') || trimmed.starts_with('"') {
        return Some(trimmed.to_string());
    }
    if trimmed == "True" || trimmed == "False" || trimmed == "None" {
        return Some(trimmed.to_string());
    }
    if (trimmed.starts_with('[') && trimmed.ends_with(']'))
        || (trimmed.starts_with('(') && trimmed.ends_with(')'))
    {
        return Some(trimmed.to_string());
    }
    let digits = trimmed.trim_start_matches(['-', '+']);
    if !digits.is_empty()
        && digits.chars().all(|c| c.is_ascii_digit() || c == '.')
        && digits.chars().any(|c| c.is_ascii_digit())
    {
        return Some(trimmed.to_string());
    }
    if trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == ' ')
    {
        return Some(format!("{trimmed:?}"));
    }
    None
}

/// Wrap `text` as one POSIX shell single-quoted argument, safe regardless of
/// its contents (quotes, `$`, backticks, newlines): the standard
/// close-quote/escaped-quote/reopen-quote technique. Used to embed
/// criterion-supplied text into a generated `ProbeKind::CommandExitsZero`
/// command without needing to reason about shell metacharacters in that text.
fn shell_single_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// The primary language(s) [`call_returns_probe`]/[`node_call_returns_probe`]
/// may safely synthesize a real execution probe for, detected from the same
/// marker files [`detect_checks`] already keys off. R54a (A51 analysis,
/// "call_returns_probe"): `call_returns_probe` used to compile a Python
/// `exec`/assert script for ANY repo whose criterion text merely looked
/// call-shaped, including a TypeScript-only fixture with no `.py` file
/// anywhere — a guaranteed `NameError`, for any model, forever. Checked in
/// the same precedence [`detect_checks`] uses (Cargo.toml, then a JS/TS
/// marker, then a Python marker or a bare top-level `.py` file — the exact
/// manifestless shape [`call_returns_probe`] was written for and that carries
/// no `pyproject.toml`/`setup.py` of its own).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProbeLanguage {
    Python,
    JavaScript,
    Rust,
    Other,
}

fn detect_probe_language(dir: &Path) -> ProbeLanguage {
    if dir.join("Cargo.toml").exists() {
        return ProbeLanguage::Rust;
    }
    if dir.join("package.json").exists() || dir.join("tsconfig.json").exists() {
        return ProbeLanguage::JavaScript;
    }
    if PYTHON_MARKERS
        .iter()
        .any(|marker| dir.join(marker).exists())
        || has_top_level_py_file(dir)
    {
        return ProbeLanguage::Python;
    }
    ProbeLanguage::Other
}

/// A bare top-level `.py` file with no `pyproject.toml`/`setup.py` of its
/// own — the manifestless single-file shape A32 root cause 2 motivated
/// [`call_returns_probe`] for in the first place, which none of
/// [`PYTHON_MARKERS`] would otherwise catch.
fn has_top_level_py_file(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries
        .flatten()
        .any(|entry| entry.path().extension().and_then(|e| e.to_str()) == Some("py"))
}

/// Parse "calling `f(args)` returns `value`" / "`f(args)` == `value`" (see
/// [`CALL_RETURNS_RE`]) or "f(args) returns value" / "f(args) should return
/// value" (see [`CALL_RETURNS_BARE_RE`]) into `(call_expression,
/// expected_value_text)`. Shared by every per-language call/return probe
/// below so the two closed text shapes are parsed exactly once.
fn call_returns_captures(text: &str) -> Option<(String, String)> {
    if let Some(caps) = CALL_RETURNS_RE.captures(text) {
        return Some((
            caps.get(1)?.as_str().trim().to_string(),
            caps.get(2)?.as_str().trim().to_string(),
        ));
    }
    let caps = CALL_RETURNS_BARE_RE.captures(text)?;
    Some((
        caps.get(1)?.as_str().trim().to_string(),
        caps.get(2)?
            .as_str()
            .trim()
            .trim_end_matches(['.', '!'])
            .trim()
            .to_string(),
    ))
}

/// R35b: "calling `f(args)` returns `value`" (see [`CALL_RETURNS_RE`]) or
/// "f(args) should return value" (see [`CALL_RETURNS_BARE_RE`]) becomes a
/// [`ProbeKind::CommandExitsZero`] that `exec`s every top-level `.py` file in
/// the verification directory (the same manifestless, non-recursive scope
/// [`manifestless_checks`]/[`find_symbol_definition`] already use) and
/// asserts the call's actual result equals the expected value — real
/// execution, not a syntax-only smoke check.
///
/// R54a: gated on [`detect_probe_language`] returning `Python` — `None`
/// immediately otherwise, so a JS/TS/Rust/undetected repo never gets a
/// Python script compiled against it (see [`node_call_returns_probe`] for
/// the JS/TS counterpart). `None` also when the call expression isn't a
/// single flat call ([`CALL_EXPR_SHAPE_RE`]) or the value doesn't normalize
/// into valid Python source ([`python_literal_for_value`]) — left honestly
/// unverified rather than approximated, same as every other probe shape.
fn call_returns_probe(dir: &Path, text: &str) -> Option<Check> {
    if detect_probe_language(dir) != ProbeLanguage::Python {
        return None;
    }
    let (expr, value_raw) = call_returns_captures(text)?;
    if !CALL_EXPR_SHAPE_RE.is_match(&expr) {
        return None;
    }
    let value_literal = python_literal_for_value(&value_raw)?;
    let script = format!(
        "import glob\nfor _f in sorted(glob.glob('*.py')):\n    exec(open(_f).read())\n\
         _actual = {expr}\n_expected = {value_literal}\nassert _actual == _expected, \
         f\"expected {{_expected!r}}, got {{_actual!r}}\"\n"
    );
    let command = format!("python3 -c {}", shell_single_quote(&script));
    Some(Check::probe(
        format!("acceptance criterion: `{expr}` returns `{value_raw}`"),
        ProbeKind::CommandExitsZero(command),
    ))
}

/// Normalize a captured value token into valid JS source — the same closed
/// shapes [`python_literal_for_value`] accepts, spelled with JS's own
/// literal keywords (`true`/`false`/`null` rather than
/// `True`/`False`/`None`); a bare word/phrase is still wrapped via Rust's
/// `Debug` formatting, which produces a double-quoted string valid in both
/// languages for the plain ASCII text these criteria are written in.
fn js_literal_for_value(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with('\'') || trimmed.starts_with('"') {
        return Some(trimmed.to_string());
    }
    if trimmed == "true" || trimmed == "false" || trimmed == "null" {
        return Some(trimmed.to_string());
    }
    if (trimmed.starts_with('[') && trimmed.ends_with(']'))
        || (trimmed.starts_with('{') && trimmed.ends_with('}'))
    {
        return Some(trimmed.to_string());
    }
    let digits = trimmed.trim_start_matches(['-', '+']);
    if !digits.is_empty()
        && digits.chars().all(|c| c.is_ascii_digit() || c == '.')
        && digits.chars().any(|c| c.is_ascii_digit())
    {
        return Some(trimmed.to_string());
    }
    if trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == ' ')
    {
        return Some(format!("{trimmed:?}"));
    }
    None
}

/// R54a: the JS/TS counterpart to [`call_returns_probe`], gated the same way
/// ([`detect_probe_language`] must return `JavaScript`) but additionally
/// requiring the call's function name to resolve to a REAL, locatable
/// top-level definition ([`find_symbol_definition`], the same lookup
/// [`symbol_defined_probe`] already trusts) in a plain `.js`/`.mjs`/`.cjs`
/// file specifically — a `.ts`/`.tsx` source cannot be `require()`d by a
/// bare `node -e` without a compiler, and guessing at one would risk
/// exactly the wrong-language guaranteed failure this lane exists to
/// prevent. `None` (criterion left honestly UNVERIFIED, its marker intact)
/// whenever any of that doesn't hold — never approximated, same closed-set
/// discipline as every other probe shape.
fn node_call_returns_probe(dir: &Path, text: &str) -> Option<Check> {
    if detect_probe_language(dir) != ProbeLanguage::JavaScript {
        return None;
    }
    let (expr, value_raw) = call_returns_captures(text)?;
    if !CALL_EXPR_SHAPE_RE.is_match(&expr) {
        return None;
    }
    let fn_name = expr.split('(').next()?.trim();
    if fn_name.is_empty()
        || !fn_name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
    {
        return None;
    }
    let location = find_symbol_definition(dir, fn_name, SymbolKind::Function)?;
    let file = location.split(':').next()?.to_string();
    if !matches!(
        Path::new(&file).extension().and_then(|e| e.to_str()),
        Some("js" | "mjs" | "cjs")
    ) {
        return None;
    }
    let value_literal = js_literal_for_value(&value_raw)?;
    let script = format!(
        "const _m = require('./{file}');\n\
         const {fn_name} = (typeof _m === 'function') ? _m : \
         ((_m && typeof _m.{fn_name} === 'function') ? _m.{fn_name} : undefined);\n\
         if (typeof {fn_name} !== 'function') {{ \
         throw new Error('{fn_name} is not an exported function of {file}'); }}\n\
         const _actual = {expr};\nconst _expected = {value_literal};\n\
         if (JSON.stringify(_actual) !== JSON.stringify(_expected)) {{ \
         throw new Error('expected ' + JSON.stringify(_expected) + ', got ' + \
         JSON.stringify(_actual)); }}\n"
    );
    let command = format!("node -e {}", shell_single_quote(&script));
    Some(Check::probe(
        format!("acceptance criterion: `{expr}` returns `{value_raw}`"),
        ProbeKind::CommandExitsZero(command),
    ))
}

/// R35b: "running `<cmd>` prints `<text>`" / "running `<cmd>` outputs
/// `<text>`" (see [`RUN_STDOUT_RE`]) becomes a [`ProbeKind::CommandExitsZero`]
/// that pipes the command's real output through `grep -qF` for the expected
/// text — reuses the existing `CommandExitsZero` → `Shell` delegation
/// ([`run_probe_check`]) exactly like [`command_exit_probe`] does, just with
/// a synthesized pipeline instead of the criterion's own command verbatim.
/// `cmd` is spliced in unescaped, same trust boundary as
/// [`command_exit_probe`]'s own backtick-delimited command text; `text` is
/// shell-quoted via [`shell_single_quote`] so it is matched literally
/// regardless of its contents.
fn run_stdout_probe(text: &str) -> Option<Check> {
    let caps = RUN_STDOUT_RE.captures(text)?;
    let cmd = caps.get(1)?.as_str().trim().to_string();
    let expected = caps.get(2)?.as_str();
    if cmd.is_empty() || expected.is_empty() {
        return None;
    }
    let command = format!("{cmd} | grep -qF -- {}", shell_single_quote(expected));
    Some(Check::probe(
        format!("acceptance criterion: `{cmd}` prints `{expected}`"),
        ProbeKind::CommandExitsZero(command),
    ))
}

/// R21b's structured probe-check grammar (`orchestrator::{
/// PROBE_FILE_EXISTS_PREFIX, PROBE_SYMBOL_DEFINED_PREFIX,
/// PROBE_COMMAND_PREFIX}` — the sole producer, `rewrite_ungrounded_named_
/// criteria`'s no-detected-check fallback), parsed here as plain TEXT
/// rather than by importing R21b's Rust types: the two lanes land on
/// separate branches and are not always merged together, so the wire
/// format (not a shared Rust type) is the contract.
///
/// ```text
/// probe:file_exists path=<path>
/// probe:symbol_defined path=<path> symbol=<name> kind=<function|method|class>
/// probe:command cmd="<command>"
/// ```
///
/// optionally followed by `" — "` (space, em dash, space) plus the original
/// criterion text, which is informational only and ignored here.
fn structured_probe(text: &str) -> Option<Check> {
    let marker = text.split(" — ").next().unwrap_or(text).trim();
    if let Some(rest) = marker.strip_prefix("probe:file_exists") {
        let path = probe_kv(rest, "path")?;
        return Some(Check::probe(
            format!("acceptance criterion: `{path}` exists"),
            ProbeKind::FileExists(path),
        ));
    }
    if let Some(rest) = marker.strip_prefix("probe:symbol_defined") {
        let path = probe_kv(rest, "path")?;
        let symbol = probe_kv(rest, "symbol")?;
        let kind_word = probe_kv(rest, "kind")?;
        let kind = if kind_word.eq_ignore_ascii_case("class") {
            SymbolKind::Class
        } else {
            SymbolKind::Function
        };
        return Some(Check::probe(
            format!(
                "acceptance criterion: {} `{symbol}` is defined in `{path}`",
                kind.label()
            ),
            ProbeKind::SymbolDefined {
                symbol,
                kind,
                file: Some(path),
            },
        ));
    }
    if let Some(rest) = marker.strip_prefix("probe:command") {
        let cmd = probe_quoted_kv(rest, "cmd")?;
        if cmd.trim().is_empty() {
            return None;
        }
        return Some(Check::probe(
            format!("acceptance criterion: `{cmd}` exits 0"),
            ProbeKind::CommandExitsZero(cmd),
        ));
    }
    None
}

/// Extract `key=<token>` (ends at the next whitespace, or the end of the
/// string) from a `probe:*` grammar tail. `None` when the key is absent or
/// its value is empty.
// Boundary-safe by construction: `start` is `str::find`'s match index plus the
// marker's own byte length (the marker's end boundary), and `end` comes from a
// `find` on the remainder or its `len()`. No index can split a UTF-8 character.
#[allow(clippy::string_slice)]
fn probe_kv(text: &str, key: &str) -> Option<String> {
    let marker = format!("{key}=");
    let start = text.find(&marker)? + marker.len();
    let rest = &text[start..];
    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    let value = &rest[..end];
    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}

/// Extract `key="<value>"` (double-quoted, may itself contain whitespace)
/// from a `probe:*` grammar tail.
// Boundary-safe by construction: `start` is `str::find`'s match index plus the
// marker's own byte length (the marker's end boundary), and `end` comes from a
// `find` on the remainder or its `len()`. No index can split a UTF-8 character.
#[allow(clippy::string_slice)]
fn probe_quoted_kv(text: &str, key: &str) -> Option<String> {
    let marker = format!("{key}=\"");
    let start = text.find(&marker)? + marker.len();
    let rest = &text[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

/// Compile ONE criterion into a probe check, trying each closed shape in
/// order — R21b's structured `probe:*` marker first (unambiguous when
/// present), then the free-text heuristics. `None` when the criterion
/// matches none of them — left honestly unverified, never approximated.
///
/// R54a: `dir` is the verification directory, threaded through so
/// [`call_returns_probe`]/[`node_call_returns_probe`] can gate themselves on
/// [`detect_probe_language`] — the other shapes here (`file_exists`,
/// `command_exit`, `symbol_defined`, `run_stdout`, the structured `probe:*`
/// grammar) are language-agnostic and ignore it.
fn probe_for_criterion(dir: &Path, criterion: &str) -> Option<Check> {
    let text = criterion
        .strip_prefix(UNVERIFIED_MARKER_PREFIX)
        .unwrap_or(criterion)
        .trim();
    structured_probe(text)
        .or_else(|| file_exists_probe(text))
        .or_else(|| command_exact_lines_probe(text))
        .or_else(|| command_exit_probe(text))
        .or_else(|| plain_command_probe(text))
        .or_else(|| symbol_defined_probe(text))
        .or_else(|| call_returns_probe(dir, text))
        .or_else(|| node_call_returns_probe(dir, text))
        .or_else(|| run_stdout_probe(text))
}

/// Synthesize probe checks for every criterion that mechanically supports
/// one; no check is fabricated for any other criterion. See the module
/// comment above for why this is a separate, local implementation from
/// `orchestrator::checks_from_acceptance` rather than a shared one.
///
/// Lane V1: also returns one [`CriterionRecord`] per criterion, in order, and
/// pairs each probe with its criterion's index, so the verification record can
/// say what happened to every criterion by name: a probe starts as
/// [`CriterionStatus::NotRun`] ("not reached") until it runs; a criterion with
/// no mechanical shape is [`CriterionStatus::NotCheckable`]; and one whose
/// probe would run exactly `explicit_command` is
/// [`CriterionStatus::CoveredByCommand`] (run once, not twice).
fn synthesize_probe_checks(
    dir: &Path,
    criteria: &[String],
    explicit_command: Option<&str>,
) -> (Vec<(Check, usize)>, Vec<CriterionRecord>) {
    let mut probes = Vec::new();
    let mut records = Vec::with_capacity(criteria.len());
    for (index, criterion) in criteria.iter().enumerate() {
        let (status, reason) = match probe_for_criterion(dir, criterion) {
            Some(probe) if explicit_command.is_some_and(|c| probe_runs_command(&probe, c)) => (
                CriterionStatus::CoveredByCommand,
                Some("it names the command that was run explicitly".to_string()),
            ),
            Some(probe) => {
                probes.push((probe, index));
                (
                    CriterionStatus::NotRun,
                    Some("not reached: an earlier check stopped the run".to_string()),
                )
            }
            None => (
                CriterionStatus::NotCheckable,
                Some("no mechanically checkable shape; judge it from the diff".to_string()),
            ),
        };
        records.push(CriterionRecord {
            criterion: criterion.clone(),
            status,
            reason,
        });
    }
    (probes, records)
}

/// Lane V1: whether `probe` would run exactly `command` (whitespace-
/// insensitive), so a criterion naming the explicit command is not run twice.
fn probe_runs_command(probe: &Check, command: &str) -> bool {
    let squash = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    match &probe.exec {
        Exec::Probe(ProbeKind::CommandExitsZero(probe_command)) => {
            squash(probe_command) == squash(command)
        }
        _ => false,
    }
}

#[cfg(not(windows))]
fn shell_command(command_line: &str) -> tokio::process::Command {
    let shell = if which::which("bash").is_ok() {
        "bash"
    } else {
        "sh"
    };
    let mut command = tokio::process::Command::new(shell);
    // Pipeline checks must preserve failure from every stage, rather than
    // returning only the final consumer's status.
    if shell == "bash" {
        command.arg("-o").arg("pipefail");
    }
    let script = if shell == "bash" {
        // Exporting SHELLOPTS carries pipefail into nested noninteractive
        // Bash commands such as `bash -c 'cargo test | tee log'`.
        format!("export SHELLOPTS; {command_line}")
    } else {
        command_line.to_string()
    };
    command.arg("-c").arg(script);
    command
}

#[cfg(windows)]
fn shell_command(command_line: &str) -> tokio::process::Command {
    let mut command = tokio::process::Command::new("cmd");
    command.arg("/C").arg(command_line);
    command
}

// --- rendering (pure) -------------------------------------------------------

/// Combine captured streams in a deterministic order (stdout then stderr) so
/// that an identical failure renders identically. Decoded lossily; empties are
/// skipped; wholly-empty output is labelled rather than blank.
fn combine_streams(stdout: &[u8], stderr: &[u8]) -> String {
    let out = String::from_utf8_lossy(stdout);
    let err = String::from_utf8_lossy(stderr);
    let out = out.trim();
    let err = err.trim();
    match (out.is_empty(), err.is_empty()) {
        (true, true) => "(no output)".to_string(),
        (false, true) => out.to_string(),
        (true, false) => err.to_string(),
        (false, false) => format!("{out}\n{err}"),
    }
}

/// Neutralize the volatile spans that differ between two identical failing
/// re-runs (tempdir paths, `host:port`, pids, addresses, UUIDs, timestamps, and
/// durations) so the same failure hashes identically and the loop guard's
/// same-failure cap can bind. Conservative by construction: each pattern only
/// collapses its own volatile token, so two genuinely-different failures still
/// hash differently and real fixing stays visible as progress.
fn normalize(output: &str) -> String {
    let s = UUID_RE.replace_all(output, "<uuid>");
    let s = TIMESTAMP_RE.replace_all(&s, "<ts>");
    let s = VAR_FOLDERS_RE.replace_all(&s, "/var/folders/<tmp>");
    let s = TMP_SUFFIX_RE.replace_all(&s, ".tmp<rand>");
    let s = IPV4_PORT_RE.replace_all(&s, "<host:port>");
    let s = LOCALHOST_PORT_RE.replace_all(&s, "localhost:<port>");
    let s = PID_RE.replace_all(&s, "pid=<pid>");
    let s = HEX_ADDR_RE.replace_all(&s, "0x<addr>");
    DURATION_RE.replace_all(&s, "<t>${1}").into_owned()
}

/// Bound failure output to `MAX_OUTPUT_LINES`, keeping the head and the tail
/// when it is exceeded so both the leading errors and the trailing summary
/// survive — never a blind tail.
fn clamp_output(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() <= MAX_OUTPUT_LINES {
        return text.trim_end().to_string();
    }
    let head = lines[..HEAD_LINES].join("\n");
    let tail = lines[lines.len() - TAIL_LINES..].join("\n");
    let omitted = lines.len() - HEAD_LINES - TAIL_LINES;
    format!("{head}\n... [{omitted} lines omitted] ...\n{tail}")
}

/// A clean success: no error dump, just which checks passed.
fn observation(
    mut result: CallToolResult,
    command: Option<&str>,
    verdict: Option<&str>,
    evidence: Option<&str>,
    vacuous_reason: Option<&str>,
) -> CallToolResult {
    result.structured_content = Some(json!({
        "kind": VERIFICATION_OBSERVATION_KIND,
        "command": command,
        "verdict": verdict,
        "evidence": evidence,
        "vacuous_reason": vacuous_reason,
    }));
    result
}

/// X-verify-2: a "the test command ran but exercised nothing" marker across a
/// small, curated set of common runners. Anchored with `\b` so a real "120
/// passed"/"20 passed" can never falsely match "0 passed". Intentionally
/// narrow — a false negative here (a genuine zero-test run using different
/// wording) only misses a vacuous pass, while a false positive would block a
/// real, useful one; the same conservative bias `after_turn::changed_lines`/
/// `changed_paths` document for their own leniency.
static ZERO_TESTS_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(\b0 passed\b|\bno tests ran\b|\bno test files\b|\bran 0 tests\b|\bcollected 0 items\b|\b0 examples, 0 failures\b)",
    )
    .unwrap()
});

/// Return the matched "zero tests" marker text, if the combined check output
/// contains one. See [`ZERO_TESTS_RE`].
fn zero_test_marker(output: &str) -> Option<String> {
    ZERO_TESTS_RE.find(output).map(|m| m.as_str().to_string())
}

/// Y10a: the counter-marker to [`ZERO_TESTS_RE`] — "at least one test actually
/// ran here". `cargo test` prints one `test result:` block PER TARGET, so a
/// crate whose real tests all pass still emits an empty doc-test block beside
/// them:
///
/// ```text
/// running 6 tests ... test result: ok. 6 passed; 0 failed; ...
///    Doc-tests bench_rs
/// running 0 tests ... test result: ok. 0 passed; 0 failed; ...
/// ```
///
/// [`ZERO_TESTS_RE`] scans the whole joined output, so it matched that trailing
/// `0 passed` and judged every multi-target `cargo test` vacuous. A non-zero
/// pass count (or a `running N tests` header with N > 0) anywhere in the SAME
/// output proves the run exercised something, which makes the zero marker a
/// sibling target rather than an empty run. Same conservative bias the
/// [`ZERO_TESTS_RE`] comment declares: missing a vacuous pass costs a great
/// deal less than blocking a real one.
static NONZERO_TESTS_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(\b[1-9]\d* passed\b|\brunning [1-9]\d* tests?\b)").unwrap());

/// Return the matched "at least one test ran" marker text, if the combined
/// check output contains one. See [`NONZERO_TESTS_RE`].
fn nonzero_test_marker(output: &str) -> Option<String> {
    NONZERO_TESTS_RE
        .find(output)
        .map(|m| m.as_str().to_string())
}

/// Lane R62b-2: a Python test definition — a `def test*(` function or method,
/// or a class deriving from a `TestCase`.
static PYTHON_TEST_DEFINITION_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?m)^[ \t]*(?:async[ \t]+)?def[ \t]+test\w*[ \t]*\(|^[ \t]*class[ \t]+\w+[ \t]*\([^)]*\bTestCase\b",
    )
    .unwrap()
});

/// Lane R62b-2: anything that makes running a Python file as a script actually
/// run its tests — a `__main__` guard (whatever it calls), `unittest.main`,
/// `pytest.main`, or an unindented, module-level call to a `test*` function.
/// Deliberately broad: a file that matches is never flagged.
static PYTHON_TEST_RUNNER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)__main__|\bunittest\.main\b|\bpytest\.main\b|^test\w*[ \t]*\(").unwrap()
});

/// Lane R62b-2: unittest's own count line (`Ran 3 tests in 0.001s`), which
/// [`NONZERO_TESTS_RE`] does not cover.
static RAN_TESTS_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\bran [1-9]\d* tests?\b").unwrap());

/// Lane R64a: a `class Foo(...TestCase...):` definition specifically —
/// [`PYTHON_TEST_DEFINITION_RE`] also matches a bare `def test_x():`
/// function, which `python3 -m unittest <module>` cannot discover on its own
/// (unittest only collects test METHODS on a `TestCase` subclass), so
/// auto-detection's `unittest` fallback needs this narrower match.
static PYTHON_TESTCASE_CLASS_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^[ \t]*class[ \t]+\w+[ \t]*\([^)]*\bTestCase\b").unwrap());

/// Lane R64a: true when `source` defines Python tests
/// ([`PYTHON_TEST_DEFINITION_RE`]) but has no runner invocation
/// ([`PYTHON_TEST_RUNNER_RE`]) — the shape that makes `python3 <file>` exit 0
/// without running a single test. Shared by [`uninvoked_python_tests_reason`]
/// (which flags this shape AFTER a check has already run one) and
/// [`python_test_file_check`] (which steers auto-detection AROUND it before
/// any check runs at all) so the two can never define "pytest-style" any
/// differently from each other.
fn is_pytest_style_without_runner(source: &str) -> bool {
    PYTHON_TEST_DEFINITION_RE.is_match(source) && !PYTHON_TEST_RUNNER_RE.is_match(source)
}

/// Lane R64a: `rel` (e.g. `test_calc.py`, `tests/test_calc.py`) as the dotted
/// module path `python3 -m unittest <module>` expects — the `.py` extension
/// dropped and path separators replaced with `.`, matching Python's own
/// import syntax for a package-relative module.
fn python_module_name(rel: &str) -> String {
    let without_ext = rel.strip_suffix(".py").unwrap_or(rel);
    without_ext.replace(['/', '\\'], ".")
}

/// Lane R64a: true when `python3 -m pytest --version` succeeds using the SAME
/// environment a check `verify` actually runs a Python file under
/// ([`super::shell::child_process_env`], the login-shell PATH lane R62b
/// introduced) — never the current process's own bare PATH, which A61 bug B
/// already showed can resolve a DIFFERENT `python3` than the worker's own
/// shell used. A brief, synchronous probe: `detect_checks` already shells out
/// to `git` synchronously on this same path (see `git_changes_under`), so one
/// more short-lived child process here is consistent with the rest of
/// detection, not a new async concern, and detection runs once per `verify`
/// call rather than in a hot loop.
pub(crate) fn pytest_importable(dir: &Path, login_path: Option<&str>) -> bool {
    std::process::Command::new("python3")
        .args(["-m", "pytest", "--version"])
        .current_dir(dir)
        .envs(super::shell::child_process_env(Some(dir), login_path))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// Lane R64a (defect in Lane R62b-2's fix; dschat r63 s6
/// `select-named-check-uses-verify-tool`): auto-detection used to select a
/// bare `python3 <file>.py` for a manifestless pytest-style test file — one
/// that only DEFINES `test*`/`TestCase` tests with no runner invocation (see
/// [`is_pytest_style_without_runner`]) — which R62b-2 then correctly flagged,
/// AFTER the check had already run, as a vacuous pass that exercised zero
/// tests. That flag alone did not fix anything: auto-detection kept
/// reselecting the same vacuous check on every subsequent `verify` call, so
/// the worker (who had independently worked out the correct fix) could never
/// get `verify` itself to confirm it, and the goal ran out its wall-clock
/// budget stuck on a held vacuous pass.
///
/// Steer around the shape at SELECTION time instead of only detecting it
/// after the fact: choose a real test runner up front. `pytest` wins when it
/// is importable for the interpreter `verify` would actually run under
/// ([`pytest_importable`]); `unittest` is the fallback, and only for a file
/// that defines a `unittest.TestCase` (a bare `def test_add():` with no
/// class is not discoverable by `python3 -m unittest` on its own). `Err` when
/// the file is pytest-style but neither runner is available — the caller
/// reports that honestly (NO CHECKS) rather than falling back to the vacuous
/// plain-script run.
fn python_test_file_check(
    dir: &Path,
    rel: &str,
    login_path: Option<&str>,
) -> Result<Check, String> {
    let source = std::fs::read_to_string(dir.join(rel)).unwrap_or_default();
    if !is_pytest_style_without_runner(&source) {
        // Already has a `__main__` guard, `unittest.main()`, `pytest.main()`,
        // or a module-level `test*()` call — `python3 <file>` runs the tests
        // for real, exactly as before this lane.
        return Ok(Check::direct_owned("python3", vec![rel.to_string()]));
    }
    if pytest_importable(dir, login_path) {
        return Ok(Check::direct_owned(
            "python3",
            vec!["-m".to_string(), "pytest".to_string(), rel.to_string()],
        ));
    }
    if PYTHON_TESTCASE_CLASS_RE.is_match(&source) {
        return Ok(Check::direct_owned(
            "python3",
            vec![
                "-m".to_string(),
                "unittest".to_string(),
                python_module_name(rel),
            ],
        ));
    }
    Err(format!(
        "`{rel}` defines tests but has no runner, and neither `pytest` nor a usable \
         `unittest.TestCase` runner is available for the `python3` on PATH"
    ))
}

/// Lane R62b-2: the `.py` file a check runs as a plain script
/// (`python3 test_calc.py`, direct or as a two-word shell command), if that is
/// all the check does. Anything more elaborate (flags, `-m`, pipes, `&&`) is
/// not a bare script run and returns `None`.
fn python_script_target(check: &Check) -> Option<&str> {
    let (program, script) = match &check.exec {
        Exec::Direct { program, args } => match args.as_slice() {
            [script] => (program.as_str(), script.as_str()),
            _ => return None,
        },
        Exec::Shell(command_line) => {
            let mut words = command_line.split_whitespace();
            match (words.next(), words.next(), words.next()) {
                (Some(program), Some(script), None) => (program, script),
                _ => return None,
            }
        }
        Exec::Markdown { .. } | Exec::Probe(_) => return None,
    };
    let is_python = Path::new(program)
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with("python"));
    (is_python && script.ends_with(".py") && !script.starts_with('-')).then_some(script)
}

/// Lane R62b-2 (A61 miss 2, latent): the "genuine" pass credited in 10 of 11
/// `select-named-check-uses-verify-tool` runs was `python3 test_calc.py` on a
/// pytest-style file. The file only DEFINES `test_add` and never calls it, so
/// running it as a script imports the module and exits 0 without running a
/// single test, and prints no zero-tests marker either. Flag a python script
/// check whose target file defines tests but has no runner invocation
/// ([`PYTHON_TEST_RUNNER_RE`]), when its own output shows no test count. A
/// file that runs its tests from a `__main__` guard is never flagged, and an
/// unreadable file is left alone.
fn uninvoked_python_tests_reason(check: &Check, output: &str, dir: &Path) -> Option<String> {
    let script = python_script_target(check)?;
    if nonzero_test_marker(output).is_some() || RAN_TESTS_RE.is_match(output) {
        return None;
    }
    let source = std::fs::read_to_string(dir.join(script)).ok()?;
    if !is_pytest_style_without_runner(&source) {
        return None;
    }
    // Lane R64a: name `verify`'s own `command` parameter and give the exact
    // value to pass — the R63 s6 `select-named-check-uses-verify-tool`
    // worker worked out the fix itself (`python3 -m pytest test_calc.py`)
    // but had no way to make `verify` run it, and kept calling `verify`
    // plain while auto-detection kept re-selecting this vacuous script run.
    Some(format!(
        "`{label}` ran `{script}` as a plain script, but that file only defines tests (no \
         `if __name__ == \"__main__\"` runner, `unittest.main()` or `pytest.main()`), so it \
         exited 0 without running any test — call `verify` again with the `command` parameter \
         set to `python3 -m pytest {script}`",
        label = check.label,
    ))
}

/// Lane R65b: how one top-level segment of a shell command line joins to the
/// segment before it — the operators [`split_shell_segments`] splits on.
/// `Seq` covers both `;` and a newline: both hand the shell's exit status to
/// whatever runs next, exactly the same way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShellConnector {
    And,
    Or,
    Seq,
}

/// Lane R65b: one top-level command segment of a shell command line, as
/// [`split_shell_segments`] finds it. `connector_before` is the operator
/// joining this segment to the previous one (`None` for the first segment).
#[derive(Debug, Clone, PartialEq)]
struct ShellSegment {
    connector_before: Option<ShellConnector>,
    text: String,
}

/// Lane R65b: split `command` into the top-level segments a POSIX shell
/// would sequence — on `;`, a newline, `&&`, or `||` — WITHOUT treating any
/// such character found inside a single- or double-quoted string as a
/// separator (so `echo "a || b"` is one segment, not three). Deliberately
/// not a full shell grammar (no subshells, no `$(...)`, no backslash
/// escaping outside quotes): it exists only to let the exit-status-masking
/// checks below see how a check's command is SEQUENCED.
fn split_shell_segments(command: &str) -> Vec<ShellSegment> {
    fn push_segment(
        segments: &mut Vec<ShellSegment>,
        current: &mut String,
        connector: Option<ShellConnector>,
    ) {
        segments.push(ShellSegment {
            connector_before: connector,
            text: current.trim().to_string(),
        });
        current.clear();
    }

    let mut segments = Vec::new();
    let mut current = String::new();
    let mut pending_connector: Option<ShellConnector> = None;
    let mut quote: Option<char> = None;
    let mut chars = command.chars().peekable();

    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            current.push(c);
            if q == '"' && c == '\\' {
                // An escaped character inside a double-quoted string (e.g.
                // `\"`) never ends the string early.
                if let Some(next) = chars.next() {
                    current.push(next);
                }
                continue;
            }
            if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '\'' | '"' => {
                quote = Some(c);
                current.push(c);
            }
            '\n' | ';' => {
                push_segment(&mut segments, &mut current, pending_connector.take());
                pending_connector = Some(ShellConnector::Seq);
            }
            '&' if chars.peek() == Some(&'&') => {
                chars.next();
                push_segment(&mut segments, &mut current, pending_connector.take());
                pending_connector = Some(ShellConnector::And);
            }
            '|' if chars.peek() == Some(&'|') => {
                chars.next();
                push_segment(&mut segments, &mut current, pending_connector.take());
                pending_connector = Some(ShellConnector::Or);
            }
            _ => current.push(c),
        }
    }
    push_segment(&mut segments, &mut current, pending_connector.take());
    segments.retain(|segment| !segment.text.is_empty());
    segments
}

/// Lane R65b: split one [`ShellSegment`]'s text into words the way a POSIX
/// shell would — just enough to read a command's program name and its first
/// argument for [`shell_word_always_succeeds`], not a full shell grammar.
/// Quotes are consumed as delimiters (their contents survive, unquoted).
fn shell_words(segment: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut in_word = false;
    let mut quote: Option<char> = None;
    let mut chars = segment.chars();

    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            if q == '"' && c == '\\' {
                if let Some(next) = chars.next() {
                    current.push(next);
                }
                continue;
            }
            if c == q {
                quote = None;
            } else {
                current.push(c);
            }
            continue;
        }
        match c {
            '\'' | '"' => {
                quote = Some(c);
                in_word = true;
            }
            c if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut current));
                    in_word = false;
                }
            }
            _ => {
                current.push(c);
                in_word = true;
            }
        }
    }
    if in_word {
        words.push(current);
    }
    words
}

/// Lane R65b: true when a shell segment's OWN exit status can never be
/// anything but success, regardless of what it does — the shape used to mask
/// a real check's failure (`|| true`, `|| :`, `|| exit 0`, `|| echo …`, a
/// trailing `; true`/`; echo …`/`; printf …`, or the `node -e '…'` one-liner
/// the r65 s1 fixture used as a fake "no runner" stand-in). Deliberately
/// narrow: `exit` only counts with a literal `0` argument (bare `exit`
/// forwards `$?`, and `exit 1` is a legitimate FAILING fallback), and no
/// other program name is treated as unconditionally successful.
fn shell_word_always_succeeds(words: &[String]) -> bool {
    match words.first().map(String::as_str) {
        Some("true") | Some(":") | Some("echo") | Some("printf") => true,
        Some("exit") => words.get(1).map(String::as_str) == Some("0"),
        Some("node") => words.get(1).map(String::as_str) == Some("-e"),
        _ => false,
    }
}

/// Lane R65b: render `segments` with every index in `masked` (and its
/// connector) removed — the "mask stripped" command [`exit_masking_reason`]
/// suggests running directly instead of the swallowed check.
fn render_segments_without(
    segments: &[ShellSegment],
    masked: &std::collections::BTreeSet<usize>,
) -> String {
    let mut out = String::new();
    for (index, segment) in segments.iter().enumerate() {
        if masked.contains(&index) {
            continue;
        }
        if !out.is_empty() {
            out.push_str(match segment.connector_before {
                Some(ShellConnector::And) => " && ",
                Some(ShellConnector::Or) => " || ",
                Some(ShellConnector::Seq) => "; ",
                None => " ",
            });
        }
        out.push_str(&segment.text);
    }
    out
}

/// Lane R65b: the final vacuous-reason text for an exit-status-masking
/// command — always names the offending `fragment`, and when a concrete
/// mask-stripped command is available (R64a's own style: a vacuous reason
/// that names the exact fix rather than describing it), suggests calling
/// `verify` again with it as the `command` parameter instead of the generic
/// "run the test command directly".
fn masking_reason_text(fragment: &str, suggested_command: Option<&str>) -> String {
    let tail = match suggested_command.map(str::trim) {
        Some(command) if !command.is_empty() => {
            format!("call `verify` again with the `command` parameter set to `{command}`")
        }
        _ => "run the test command directly".to_string(),
    };
    format!(
        "the check command masks its own exit status (`{fragment}`), so a PASS proves nothing; \
         {tail}"
    )
}

/// Whether the selected non-Windows shell can report a failed pipeline stage.
/// shell_command chooses Bash when available and enables this option.
#[cfg(not(windows))]
fn check_shell_supports_pipefail() -> bool {
    which::which("bash").is_ok()
}

/// Windows cmd does not provide Bash-compatible pipefail semantics.
#[cfg(windows)]
fn check_shell_supports_pipefail() -> bool {
    false
}

/// Detect a pipeline whose non-final status could be discarded. Quoted pipes
/// and the `||` fallback operator are not pipeline operators.
fn pipeline_exit_masking_reason(command: &str, pipefail_supported: bool) -> Option<String> {
    pipeline_exit_masking_reason_at_depth(command, pipefail_supported, 0)
}

fn pipeline_exit_masking_reason_at_depth(
    command: &str,
    pipefail_supported: bool,
    depth: usize,
) -> Option<String> {
    let (command, _) = extract_heredocs(command);
    let segments = split_shell_segments(&command);
    let mut pipefail_disabled = false;
    for segment in &segments {
        let words = shell_words(&segment.text);
        let has_pipeline = split_pipeline(&segment.text).len() > 1;
        if has_pipeline && (pipefail_disabled || set_option_is_present(&words, "+o", "pipefail")) {
            return Some(
                "the check disables pipefail around a pipeline, so a PASS may hide a failed test stage; run the test command directly"
                    .to_string(),
            );
        }
        if has_pipeline && !pipefail_supported {
            return Some(
                "the available check shell cannot preserve failures from every pipeline stage, so a PASS proves nothing; run the test command directly"
                    .to_string(),
            );
        }
        if set_option_is_present(&words, "+o", "pipefail") {
            pipefail_disabled = true;
        }
        if set_option_is_present(&words, "-o", "pipefail") {
            pipefail_disabled = false;
        }
    }

    // A nested shell does not always inherit the wrapper's pipeline policy.
    // Exported SHELLOPTS covers nested Bash; POSIX shells such as dash do not
    // support it and therefore fail closed when their script contains a pipe.
    if depth >= 4 {
        for segment in &segments {
            for pipeline_part in split_pipeline(&segment.text) {
                let words = shell_words(&pipeline_part);
                if has_opaque_env_shell_pipeline(&words) {
                    return Some(
                        "env -S shell command is opaque to pipeline-status analysis; run the test command directly"
                            .to_string(),
                    );
                }
                let Some(shell_index) = nested_shell_index(&words) else {
                    continue;
                };
                let shell_words = &words[shell_index..];
                let Some(script_index) = shell_script_index(shell_words) else {
                    continue;
                };
                if shell_words
                    .get(script_index)
                    .is_some_and(|script| script.contains('|'))
                {
                    return Some(
                        "nested shell depth exceeds pipeline-status analysis limit; run the test command directly"
                            .to_string(),
                    );
                }
            }
        }
    } else {
        let mut inherited_pipefail_disabled = false;
        for segment in &segments {
            for pipeline_part in split_pipeline(&segment.text) {
                let words = shell_words(&pipeline_part);
                if has_opaque_env_shell_pipeline(&words) {
                    return Some(
                        "env -S shell command is opaque to pipeline-status analysis; run the test command directly"
                            .to_string(),
                    );
                }
                let Some(shell_index) = nested_shell_index(&words) else {
                    continue;
                };
                let shell_words = &words[shell_index..];
                let Some(shell_name) = shell_words
                    .first()
                    .and_then(|word| Path::new(word).file_name())
                    .and_then(|name| name.to_str())
                else {
                    continue;
                };
                let Some(script_index) = shell_script_index(shell_words) else {
                    continue;
                };
                let Some(script) = shell_words.get(script_index) else {
                    continue;
                };
                let inherited =
                    shell_name == "bash" && pipefail_supported && !inherited_pipefail_disabled;
                let nested_support = shell_name == "bash"
                    && nested_bash_pipefail_support(shell_words, script_index, inherited);
                if let Some(reason) =
                    pipeline_exit_masking_reason_at_depth(script, nested_support, depth + 1)
                {
                    return Some(format!("nested {shell_name}: {reason}"));
                }
            }
            let words = shell_words(&segment.text);
            if set_option_is_present(&words, "+o", "pipefail") {
                inherited_pipefail_disabled = true;
            }
            if set_option_is_present(&words, "-o", "pipefail") {
                inherited_pipefail_disabled = false;
            }
        }
    }
    None
}

fn has_opaque_env_shell_pipeline(words: &[String]) -> bool {
    words.windows(2).any(|pair| {
        Path::new(&pair[0])
            .file_name()
            .and_then(|name| name.to_str())
            == Some("env")
            && pair[1] == "-S"
    }) && words.iter().any(|word| word.contains('|'))
}

fn nested_shell_index(words: &[String]) -> Option<usize> {
    let mut index = 0;
    for _ in 0..4 {
        let program = words
            .get(index)
            .and_then(|word| Path::new(word).file_name())
            .and_then(|name| name.to_str())?;
        match program {
            "command" | "exec" | "nohup" => index += 1,
            "env" => {
                index += 1;
                while let Some(argument) = words.get(index) {
                    if argument == "--" {
                        index += 1;
                        break;
                    }
                    if argument == "-i" || argument == "--ignore-environment" || argument == "-0" {
                        index += 1;
                    } else if argument == "-u"
                        || argument == "--unset"
                        || argument == "-C"
                        || argument == "--chdir"
                    {
                        index += 2;
                    } else if argument.starts_with("--unset=") || argument.starts_with("--chdir=") {
                        index += 1;
                    } else if argument.starts_with('-') {
                        // Unsupported `env` option forms (including -S command strings)
                        // are opaque to this bounded shell scanner.
                        return None;
                    } else if argument.contains('=') {
                        index += 1;
                    } else {
                        break;
                    }
                }
            }
            "timeout" => {
                index += 1;
                while let Some(argument) = words.get(index) {
                    if argument == "--" {
                        index += 1;
                        break;
                    }
                    if argument == "-k"
                        || argument == "--kill-after"
                        || argument == "-s"
                        || argument == "--signal"
                    {
                        index += 2;
                    } else if argument.starts_with("--kill-after=")
                        || argument.starts_with("--signal=")
                        || argument == "--foreground"
                        || argument == "--preserve-status"
                        || argument == "--verbose"
                    {
                        index += 1;
                    } else if argument.starts_with('-') {
                        return None;
                    } else {
                        // timeout's first positional argument is the duration.
                        index += 1;
                        break;
                    }
                }
            }
            "nice" => {
                index += 1;
                while let Some(argument) = words.get(index) {
                    if argument == "--" {
                        index += 1;
                        break;
                    }
                    if argument == "-n" || argument == "--adjustment" {
                        index += 2;
                    } else if argument.starts_with("--adjustment=")
                        || argument.strip_prefix('-').is_some_and(|rest| {
                            !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit())
                        })
                    {
                        index += 1;
                    } else {
                        break;
                    }
                }
            }
            _ => {
                return matches!(program, "bash" | "sh" | "dash" | "zsh" | "ksh").then_some(index);
            }
        }
    }
    None
}

fn shell_script_index(words: &[String]) -> Option<usize> {
    words
        .iter()
        .position(|word| {
            word == "-c"
                || word
                    .strip_prefix('-')
                    .is_some_and(|rest| rest.len() > 1 && rest.contains('c'))
        })
        .map(|index| index + 1)
}

fn nested_bash_pipefail_support(words: &[String], script_index: usize, inherited: bool) -> bool {
    let mut enabled = inherited;
    for option in words[..script_index].windows(2) {
        if option[0] == "+o" && option[1] == "pipefail" {
            enabled = false;
        } else if option[0] == "-o" && option[1] == "pipefail" {
            enabled = true;
        }
    }
    enabled
}

fn set_option_is_present(words: &[String], option: &str, name: &str) -> bool {
    words.first().map(|word| word.trim_start_matches('(')) == Some("set")
        && words
            .windows(2)
            .any(|pair| pair[0] == option && pair[1] == name)
}

/// Lane R65b: `set +e` turns off the shell's default fail-fast behavior for
/// everything after it; without some later `$?`-checking propagation (an
/// `exit $?`, an `... $? ... || exit 1`, or similar), the script's own exit
/// status ends up being whatever its LAST command happened to return — the
/// same trap as [`exit_masking_reason`]'s trailing-command case, just spelled
/// with `set` instead of `;`. Deliberately loose about what counts as
/// "propagation": anything mentioning `$?` after the `set +e` is taken as
/// evidence the script means to check it, since a false negative here (an
/// undetected genuine propagation) is the safe direction — see this module's
/// standing bias toward missing a vacuous pass over blocking a real one.
fn set_minus_e_masking_reason(segments: &[ShellSegment]) -> Option<String> {
    let set_index = segments.iter().position(|segment| {
        let words = shell_words(&segment.text);
        words.first().map(String::as_str) == Some("set") && words.iter().any(|word| word == "+e")
    })?;
    let propagated = segments[set_index + 1..]
        .iter()
        .any(|segment| segment.text.contains("$?"));
    if propagated {
        return None;
    }
    Some(masking_reason_text("set +e", None))
}

/// A later command need not be *infallible* to hide a failed check. For
/// example, `pytest; git status` can succeed solely because Git succeeded.
/// Reuse the existing check classifier to distinguish test/program execution
/// from setup, and inspect every sequential boundary, not just the final one.
/// This is bounded command analysis, not a general shell proof: callers with
/// more elaborate status aggregation should submit the checks separately.
fn sequential_check_masking_reason(segments: &[ShellSegment]) -> Option<String> {
    let mut chain_start = 0;
    for (index, next) in segments.iter().enumerate().skip(1) {
        if next.connector_before != Some(ShellConnector::Seq) {
            continue;
        }
        let chain = &segments[chain_start..index];
        chain_start = index;
        if !chain
            .iter()
            .any(|segment| classify_command(&segment.text, None).class == CheckClass::Genuine)
        {
            continue;
        }
        // These forms propagate failure without consulting a subsequent
        // diagnostic's status. `|| false` does not: the shell continues.
        let previous = &segments[index - 1];
        let words = shell_words(&previous.text);
        let exits_on_failure = previous.connector_before == Some(ShellConnector::Or)
            && words.len() == 2
            && words[0] == "exit"
            && words[1].parse::<u8>().is_ok_and(|status| status != 0);
        let next_words = shell_words(&next.text);
        let forwards_status = index == segments.len() - 1 && next_words == ["exit", "$?"];
        if !exits_on_failure && !forwards_status {
            return Some(format!(
                "{}; use `&&` between required checks or submit each check separately",
                masking_reason_text(&format!("; {}", next.text), None)
            ));
        }
    }
    None
}

/// Lane R65b (M49 r65 s1, fixture `harness-refactor-shipping-quote-signature`):
/// a check command whose own exit status structurally CANNOT reflect whether
/// the real test/build step it wraps passed or failed. Evidence: the
/// worker's "passing" verify command was of the form `<real test command> ||
/// true; node -e 'console.log("no runner")'` — that exits 0 no matter what
/// the real command did, because a `||` fallback that always succeeds
/// swallows its failure AND the trailing `; node -e …` makes the shell's
/// final exit status come from a command that never ran anything at all. The
/// existing vacuous-pass checks never caught this: they inspect the check's
/// OUTPUT for test-count markers, but a masked exit status can accompany
/// output that looks perfectly innocent (or empty). This one instead reads
/// the command's TEXT with a small shell-aware tokenizer
/// ([`split_shell_segments`]) that respects quoting.
///
/// Flags: (1) a pipeline when the selected shell lacks pipefail or the
/// command disables it; (2) a `||` fallback whose right-hand side always
/// succeeds ([`shell_word_always_succeeds`]) — `|| true`, `|| :`, `|| exit
/// 0`, `|| echo …`; (3) a trailing unconditional command after a `;`/newline
/// that always succeeds, since a shell's own exit status is always the LAST
/// command's; (4) a recognized check followed by an unguarded sequential
/// command; (5) [`set_minus_e_masking_reason`]. Deliberately does NOT flag
/// an ordinary chain (`cmd1 && cmd2`, `cd dir && pytest`), a pipeline whose
/// selected shell preserves every stage's status, or a `||` fallback that
/// itself FAILS (`|| exit 1`, `|| false`).
fn exit_masking_reason(command: &str) -> Option<String> {
    // A heredoc body is a program's stdin, not more shell lines: its last
    // line (`print("ok")`) is never the shell's exit status.
    let (command, _) = extract_heredocs(command);
    if let Some(reason) = pipeline_exit_masking_reason(&command, check_shell_supports_pipefail()) {
        return Some(reason);
    }
    let segments = split_shell_segments(&command);
    if segments.len() < 2 {
        return set_minus_e_masking_reason(&segments);
    }

    let mut masked = std::collections::BTreeSet::new();
    for (index, segment) in segments.iter().enumerate() {
        if segment.connector_before == Some(ShellConnector::Or)
            && shell_word_always_succeeds(&shell_words(&segment.text))
        {
            masked.insert(index);
        }
    }
    let last_index = segments.len() - 1;
    let last = &segments[last_index];
    if last.connector_before == Some(ShellConnector::Seq)
        && shell_word_always_succeeds(&shell_words(&last.text))
    {
        masked.insert(last_index);
    }

    if masked.is_empty() {
        return sequential_check_masking_reason(&segments)
            .or_else(|| set_minus_e_masking_reason(&segments));
    }

    let fragment: String = masked
        .iter()
        .map(|&index| {
            let segment = &segments[index];
            match segment.connector_before {
                Some(ShellConnector::And) => format!("&& {}", segment.text),
                Some(ShellConnector::Or) => format!("|| {}", segment.text),
                Some(ShellConnector::Seq) => format!("; {}", segment.text),
                None => segment.text.clone(),
            }
        })
        .collect();
    let suggestion = render_segments_without(&segments, &masked);
    Some(masking_reason_text(&fragment, Some(&suggestion)))
}

/// Lane R65b: [`exit_masking_reason`] applied to every check whose `exec` is
/// [`Exec::Shell`] — today, exactly the explicit-`command` path
/// ([`VerifyTool::verify_with_cwd`]). A [`Check::direct`] check never goes
/// through a shell at all, so `||`/`;`/`&&` in its arguments are inert
/// literal text, not operators, and can never mask anything; a
/// [`Check::probe`] auto-detected acceptance-criterion check only builds an
/// `Exec::Shell` check TEMPORARILY, inside [`run_probe_check`]'s own
/// delegation to run it, so its `Exec::Probe(ProbeKind::CommandExitsZero)`
/// form here is out of scope for this lane.
fn exit_status_masking_reason(checks: &[Check]) -> Option<String> {
    checks.iter().find_map(|check| match &check.exec {
        Exec::Shell(command) => exit_masking_reason(command),
        _ => None,
    })
}

/// X-verify-2: why a set of PASSED checks does not count as real coverage, if
/// any reason applies. Checked in order: (1) Lane R65b: a check's own command
/// TEXT masks its exit status ([`exit_status_masking_reason`]) — checked
/// before output-shape inspection because a masked exit code can accompany
/// output that looks perfectly ordinary; (2) every check that ran was a smoke
/// check ([`Check::is_smoke`], or Lane V1's [`check_classification`] of the
/// command actually run) — the changed behaviour was never executed; (3) the combined output of the checks that actually ran contains a
/// recognized "zero tests" marker ([`ZERO_TESTS_RE`]) AND no counter-marker
/// ([`NONZERO_TESTS_RE`]) proving some other target in the same output did run
/// tests — a real test command that nonetheless collected/ran nothing; (4)
/// Lane R62b-2: a check ran a Python test file as a plain script that never
/// invokes its tests ([`uninvoked_python_tests_reason`]). `dir` is the
/// directory the checks ran in. `None` when none applies: a genuine pass.
fn vacuous_pass_reason_for_checks(
    checks: &[Check],
    outputs: &[String],
    dir: &Path,
) -> Option<String> {
    if let Some(reason) = exit_status_masking_reason(checks) {
        return Some(reason);
    }
    // Lane V1: judged by what each check can detect ([`check_classification`]),
    // for explicit and auto-detected checks alike — not only the ones
    // detection itself marked [`Check::smoke_only`].
    if !checks.is_empty() {
        let classified: Vec<CommandClassification> = checks
            .iter()
            .map(|check| check_classification(check, dir))
            .collect();
        if classified.iter().all(|c| c.class == CheckClass::Smoke) {
            let what: Vec<&str> = classified.iter().map(|c| c.detail.as_str()).collect();
            return Some(format!(
                "only smoke checks ran, which cannot fail when the behaviour is wrong: {}; {}",
                what.join("; "),
                SMOKE_ONLY_INSTRUCTION
            ));
        }
    }
    let combined = outputs.join("\n");
    // Y10a: a non-zero pass count anywhere in the same output means tests DID
    // run, so any "0 passed" beside it belongs to a sibling target (cargo's
    // doc-tests) and this pass is not vacuous. See [`NONZERO_TESTS_RE`].
    if nonzero_test_marker(&combined).is_some() {
        return None;
    }
    if let Some(marker) = zero_test_marker(&combined) {
        return Some(format!(
            "the check's own output reports zero tests ran (\"{marker}\")"
        ));
    }
    checks
        .iter()
        .zip(outputs)
        .find_map(|(check, output)| uninvoked_python_tests_reason(check, output, dir))
}

/// A pass over `checks` with no acceptance criteria in play; the record lists
/// the checks and their classes.
#[cfg(test)]
fn pass_result(checks: &[Check], outputs: &[String], dir: &Path) -> CallToolResult {
    let record = verification_record_for(checks, &vec![None; checks.len()], &[], dir);
    pass_result_with_record(checks, outputs, dir, record)
}

/// Lane V1: [`pass_result`] carrying the [`VerificationRecord`] — which checks
/// ran and what each can detect, and what happened to every acceptance
/// criterion. Criteria that could not run are named in the visible message.
fn pass_result_with_record(
    checks: &[Check],
    outputs: &[String],
    dir: &Path,
    record: VerificationRecord,
) -> CallToolResult {
    let labels: Vec<&str> = checks.iter().map(|check| check.label.as_str()).collect();
    // Lane R62b-3: no receipt here. Returning a vacuous PASS is not crediting
    // it; the evidence readers record the judgement
    // (`record_vacuous_pass_judgement`).
    // 2026-09-29 (P2): a pass whose every non-smoke check was redefined by
    // the diff does not count as verification.
    let vacuous_reason = vacuous_pass_reason_for_checks(checks, outputs, dir)
        .or_else(|| record.definition_changed_reason());
    // Lane R64a: a vacuous reason used to live only in `structured_content`
    // (read by the orchestrator machinery deciding whether to CREDIT this
    // pass) — the worker calling `verify` never saw it in the tool's own
    // visible text, so it had no way to learn from `verify` itself that its
    // pass did not count, or what to run instead. Fold it into the message.
    // 2026-09-29 (b3 forensics, sphinx-10323): failures that also occur on
    // the baseline do not fail the check; they are named, and are not the
    // worker's to fix.
    let pre_existing: Vec<(&CheckRecord, &PreExistingFailures)> = record
        .checks
        .iter()
        .filter_map(|c| c.pre_existing_failures.as_ref().map(|found| (c, found)))
        .collect();
    let head = if pre_existing.is_empty() {
        "PASS - all checks passed".to_string()
    } else {
        let total: usize = pre_existing.iter().map(|(_, found)| found.count).sum();
        format!("PASS with {total} pre-existing failure(s) - every check ran and nothing new fails")
    };
    let mut message = match &vacuous_reason {
        Some(reason) => format!(
            "{head}: {}. This is not real test evidence: {reason}.",
            labels.join(", ")
        ),
        None => format!("{head}: {}.", labels.join(", ")),
    };
    for (check, found) in &pre_existing {
        message.push_str(&format!(
            " Pre-existing in `{}`: {}. These fail without your change too ({}), so they are \
             not yours to fix.",
            check.label,
            found.describe(),
            if found.source.as_deref() == Some(PRE_EXISTING_SOURCE_RECORD) {
                "they are in the baseline recorded before your first edit"
            } else {
                "the check was re-run on the baseline"
            }
        ));
    }
    message.push_str(&record.criteria_note());
    if vacuous_reason.is_none() {
        message.push_str(&record.reach_note());
    }
    let mut result = observation(
        CallToolResult::success(vec![Content::text(message.clone()).with_priority(0.0)]),
        Some(&labels.join(", ")),
        Some("pass"),
        Some(&message),
        vacuous_reason.as_deref(),
    );
    if let (Some(serde_json::Value::Object(map)), Ok(value)) = (
        result.structured_content.as_mut(),
        serde_json::to_value(&record),
    ) {
        map.insert("record".to_string(), value);
    }
    if let (Some(serde_json::Value::Object(map)), Some(hash)) = (
        result.structured_content.as_mut(),
        crate::after_turn::tree_content_hash(dir),
    ) {
        map.insert("tree_hash_at_pass".to_string(), json!(hash));
    }
    result
}

/// Lane V1: the record for the checks that ran (`criteria_of[i]` is the index
/// into `criteria` that check `i` probes, if any) and every criterion.
fn verification_record_for(
    checks: &[Check],
    criteria_of: &[Option<usize>],
    criteria: &[CriterionRecord],
    dir: &Path,
) -> VerificationRecord {
    VerificationRecord {
        checks: checks
            .iter()
            .enumerate()
            .map(|(i, check)| {
                let classified = check_classification(check, dir);
                CheckRecord {
                    label: check.label.clone(),
                    class: classified.class,
                    detail: classified.detail,
                    criterion: criteria_of
                        .get(i)
                        .copied()
                        .flatten()
                        .and_then(|index| criteria.get(index))
                        .map(|c| c.criterion.clone()),
                    ..CheckRecord::default()
                }
            })
            .collect(),
        criteria: criteria.to_vec(),
        reproduced: None,
    }
}

/// Lane V1: the instruction that follows every "did not exercise the change"
/// reason, for the worker and for a send-back.
pub const SMOKE_ONLY_INSTRUCTION: &str =
    crate::cost_router::review_gate::EXERCISE_THE_CHANGE_INSTRUCTION;

// ── Lane V1: the verification record ────────────────────────────────────────

/// One check that ran, as the verification record states it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckRecord {
    pub label: String,
    pub class: CheckClass,
    /// What the check does, naming the command (see [`CommandClassification`]).
    pub detail: String,
    /// The acceptance criterion this check probes, when it came from one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub criterion: Option<String>,
    /// 2026-09-29 (b1 forensics, pylint-4970): whether the check reaches the
    /// changed code ([`ReachesChange`]). `unknown` (the default, and every
    /// record written before this field) is treated exactly as before.
    #[serde(default)]
    pub reaches_change: ReachesChange,
    /// Why [`Self::reaches_change`] is what it is (the test files it read,
    /// the names it looked for).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reach_detail: Option<String>,
    /// Whether the check tells the change apart from the baseline
    /// ([`Discriminates`]).
    #[serde(default)]
    pub discriminates: Discriminates,
    /// How [`Self::discriminates`] was established, when it was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discrimination_detail: Option<String>,
    /// 2026-09-29 (b1 forensics, sphinx-10323): set when the diff changes the
    /// definition of what this check runs — old → new. Such a check does not
    /// count as verification.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub definition_changed: Option<String>,
    /// 2026-09-29 (b1 forensics, sympy-14711): how a bare test command was
    /// scoped before it ran, when it was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// 2026-09-29 (b3 forensics, sphinx-10323): set when the check failed only
    /// on tests that fail on the baseline too (the changed files restored),
    /// which verify reports as a pass with pre-existing failures.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_existing_failures: Option<PreExistingFailures>,
}

/// Whether a genuine check reaches the changed code: the test files it names
/// (or the runner would collect) import the changed module or name a
/// changed symbol, or the script it runs does.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReachesChange {
    Yes,
    No,
    /// Not decidable here (no change set, a language or runner this cannot
    /// read, a script that may drive the change through a subprocess).
    /// Treated exactly as before this field existed.
    #[default]
    Unknown,
}

impl ReachesChange {
    pub fn as_str(self) -> &'static str {
        match self {
            ReachesChange::Yes => "yes",
            ReachesChange::No => "no",
            ReachesChange::Unknown => "unknown",
        }
    }
}

/// Whether a check tells the change apart from the baseline: it fails
/// without the change and passes with it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Discriminates {
    /// It failed on the baseline (a run with the changed files restored, or
    /// an earlier failing run of the same command before the worker's last
    /// edit) and passes now.
    Yes,
    /// `non_discriminating`: it passes with and without the change.
    No,
    /// AB3 (b5 pylint forensics): it fails on the baseline, but only because
    /// its own source patches, mocks, spies on or monkeypatches symbols of a
    /// file the diff changed. That proves the worker's mechanism ran, not that
    /// behaviour changed; it is never discriminating evidence. The matched
    /// pattern is in the check's `discrimination_detail`.
    MechanismCoupled,
    /// AG2 (b7 forensics, five wrong landings): it fails on the baseline and
    /// passes now, but neither its command nor its source references any
    /// entry point the issue names, so it asserts the worker's own reading of
    /// the issue. Never discriminating evidence. The note (entry points and
    /// the issue's expected behaviour) is in the check's
    /// `discrimination_detail`.
    OffTarget,
    #[default]
    NotTested,
}

impl Discriminates {
    pub fn as_str(self) -> &'static str {
        match self {
            Discriminates::Yes => "yes",
            Discriminates::No => "no (non_discriminating: passes with and without the change)",
            Discriminates::MechanismCoupled => {
                "mechanism-coupled (its source patches internals of the changed file: not evidence)"
            }
            Discriminates::OffTarget => {
                "off-target (it never calls what the issue names: not evidence)"
            }
            Discriminates::NotTested => "not tested",
        }
    }
}

/// What happened to one acceptance criterion during a verify call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CriterionStatus {
    /// A probe compiled from the criterion ran and passed.
    Passed,
    /// The criterion names exactly the command the caller ran explicitly;
    /// that run covers it.
    CoveredByCommand,
    /// A probe exists but could not run (tool missing, a missing dependency,
    /// a timeout, no tests collected) or was never reached.
    NotRun,
    /// No mechanically checkable shape; a reviewer must judge it from the diff.
    NotCheckable,
    /// 2026-09-29 (S2): dropped from the criteria because its command cannot
    /// run where the change lives (another ecosystem than the one changed, or
    /// that ecosystem's environment bootstrap failed). Not "not run": it is
    /// neither unmet nor a reason to lower an approval; the reason is on the
    /// record.
    Dropped,
}

impl CriterionStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            CriterionStatus::Passed => "passed",
            CriterionStatus::CoveredByCommand => "covered by the explicit command",
            CriterionStatus::NotRun => "NOT RUN",
            CriterionStatus::NotCheckable => "not checkable",
            CriterionStatus::Dropped => "DROPPED (cannot run where the change lives; not unmet)",
        }
    }
}

/// One acceptance criterion and what happened to it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CriterionRecord {
    pub criterion: String,
    pub status: CriterionStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Lane V1: which checks a verify call ran, what each can detect, and what
/// happened to each acceptance criterion — carried in the verification
/// observation so the reviewer, the landing gate and the receipts can state
/// exactly what was verified.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationRecord {
    #[serde(default)]
    pub checks: Vec<CheckRecord>,
    #[serde(default)]
    pub criteria: Vec<CriterionRecord>,
    /// 2026-09-29 (S1e): what the worker said, through `verify`'s
    /// `reproduced` parameter, about reproducing the reported behaviour before
    /// changing the code: `Some(false)` = it tried and the bug did not show
    /// up. `None` = not stated (every record written before this field).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reproduced: Option<bool>,
}

/// 2026-09-29 (S1e): what a verification says when the worker reported that
/// it could not reproduce the reported behaviour (`verify`'s `reproduced:
/// false`). The worker's statement, not a host finding.
pub const NOT_REPRODUCED_NOTE: &str = "The worker states it could NOT reproduce the reported \
     behaviour before changing the code (its own statement, not a host finding): a passing check \
     may not concern the reported bug at all.";

/// Longest criterion text quoted in a one-line summary.
const CRITERION_QUOTE_MAX_CHARS: usize = 160;

fn quote_criterion(text: &str) -> String {
    let text = text.trim();
    if text.chars().count() <= CRITERION_QUOTE_MAX_CHARS {
        return text.to_string();
    }
    let cut: String = text.chars().take(CRITERION_QUOTE_MAX_CHARS).collect();
    format!("{cut}…")
}

impl CheckRecord {
    /// Whether this check can stand as evidence that the change was
    /// exercised: not smoke, its definition untouched by the diff, and not
    /// known to miss the changed code (`unknown` counts, as before).
    ///
    /// 2026-09-29 (S1a): nor is a check the host has shown does NOT
    /// discriminate — it passes with the change reverted too, so it says
    /// nothing about the change. Not-tested (the comparison could not run)
    /// counts, as before; only [`Discriminates::No`] does not.
    pub fn counts_as_exercising(&self) -> bool {
        self.counts_as_exercising_ignoring_discrimination()
            && self.discriminates != Discriminates::No
    }

    /// [`Self::counts_as_exercising`] without the discrimination test: what
    /// the check would be worth had the host not compared it to the baseline.
    /// A check that is only non-discriminating is the S1c rule's business
    /// (send back once), not a reason to lower an approval outright.
    pub fn counts_as_exercising_ignoring_discrimination(&self) -> bool {
        self.class != CheckClass::Smoke
            && self.definition_changed.is_none()
            && self.reaches_change != ReachesChange::No
    }
}

impl VerificationRecord {
    /// Every check that ran was a smoke check.
    pub fn smoke_only(&self) -> bool {
        !self.checks.is_empty() && self.checks.iter().all(|c| c.class == CheckClass::Smoke)
    }

    /// Criteria that have a mechanical check which did not run.
    pub fn criteria_not_run(&self) -> Vec<&CriterionRecord> {
        self.criteria
            .iter()
            .filter(|c| c.status == CriterionStatus::NotRun)
            .collect()
    }

    /// One line naming what ran: "`cmd` (smoke), `cmd2` (genuine)".
    pub fn ran_summary(&self) -> String {
        if self.checks.is_empty() {
            return "no check ran".to_string();
        }
        self.checks
            .iter()
            .map(|c| format!("`{}` ({})", c.label, c.class.as_str()))
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Why this record cannot vouch that the change was exercised: nothing
    /// ran, only smoke checks ran, or checkable acceptance criteria did not
    /// run. `None` when a genuine or unclassified check ran and every
    /// checkable criterion ran.
    pub fn not_exercised_reason(&self) -> Option<String> {
        self.not_exercised_reason_by(CheckRecord::counts_as_exercising)
    }

    /// [`Self::not_exercised_reason`] with a check that only fails the
    /// discrimination comparison still counting
    /// ([`CheckRecord::counts_as_exercising_ignoring_discrimination`]). The
    /// verdict binding uses this one: a non-discriminating check is handled
    /// by the S1c rule, which is bounded and never strands the goal.
    pub fn not_exercised_reason_setting_discrimination_aside(&self) -> Option<String> {
        self.not_exercised_reason_by(CheckRecord::counts_as_exercising_ignoring_discrimination)
    }

    fn not_exercised_reason_by(&self, counts: fn(&CheckRecord) -> bool) -> Option<String> {
        if self.checks.is_empty() {
            return Some("no check ran".to_string());
        }
        if self.smoke_only() {
            let what: Vec<&str> = self.checks.iter().map(|c| c.detail.as_str()).collect();
            return Some(format!("only smoke checks ran ({})", what.join("; ")));
        }
        let not_run = self.criteria_not_run();
        if !not_run.is_empty() {
            let named: Vec<String> = not_run
                .iter()
                .map(|c| {
                    format!(
                        "\"{}\" ({})",
                        quote_criterion(&c.criterion),
                        c.reason.as_deref().unwrap_or("not run")
                    )
                })
                .collect();
            return Some(format!(
                "acceptance criteria with a mechanical check did not run: {}; what ran: {}",
                named.join("; "),
                self.ran_summary()
            ));
        }
        // 2026-09-29 (b1 forensics, pylint-4970 / sphinx-10323): a check
        // counts only when it can reach the changed code and the diff did
        // not rewrite what it runs. When no non-smoke check is left, the
        // change was not exercised.
        if !self.checks.iter().any(counts) {
            let why: Vec<String> = self
                .checks
                .iter()
                .filter(|c| c.class != CheckClass::Smoke)
                .filter_map(|c| {
                    if let Some(changed) = &c.definition_changed {
                        Some(format!(
                            "`{}` does not count because the diff changes what it runs ({changed}); \
                             verify with the project's unmodified check or a separate \
                             reproduction script",
                            c.label
                        ))
                    } else if c.reaches_change == ReachesChange::No {
                        Some(format!(
                            "`{}` does not reach the changed code ({})",
                            c.label,
                            c.reach_detail.as_deref().unwrap_or("no test it runs references it")
                        ))
                    } else if c.discriminates == Discriminates::No {
                        Some(format!(
                            "`{}` does not discriminate: it {} with the change reverted too{}",
                            c.label,
                            if c.pre_existing_failures.is_some() {
                                "fails the same tests"
                            } else {
                                "passes"
                            },
                            c.discrimination_detail
                                .as_deref()
                                .map(|d| format!(" ({d})"))
                                .unwrap_or_default()
                        ))
                    } else {
                        None
                    }
                })
                .collect();
            if !why.is_empty() {
                return Some(format!(
                    "the checks that ran do not exercise the change: {}; what ran: {}",
                    why.join("; "),
                    self.ran_summary()
                ));
            }
        }
        None
    }

    /// 2026-09-29 (P2): why this pass does not count as verification because
    /// every non-smoke check that ran has had its definition changed by the
    /// diff (a rewritten `scripts.test`, a Makefile target, test config, or
    /// edited assertions in a named test file). `None` otherwise.
    pub fn definition_changed_reason(&self) -> Option<String> {
        let non_smoke: Vec<&CheckRecord> = self
            .checks
            .iter()
            .filter(|c| c.class != CheckClass::Smoke)
            .collect();
        if non_smoke.is_empty() || non_smoke.iter().any(|c| c.definition_changed.is_none()) {
            return None;
        }
        let changed: Vec<String> = non_smoke
            .iter()
            .filter_map(|c| {
                c.definition_changed
                    .as_ref()
                    .map(|what| format!("`{}`: {what}", c.label))
            })
            .collect();
        Some(format!(
            "definition_changed: the diff changes the definition of the check used as evidence \
             ({}); it does not count as verification — verify with the project's unmodified \
             check or a separate reproduction script",
            changed.join("; ")
        ))
    }

    /// 2026-09-29 (P1): the sentences appended to a PASS message when its
    /// checks do not reach the change, or pass without it too. Empty when
    /// there is nothing to say.
    fn reach_note(&self) -> String {
        let mut note = String::new();
        let non_smoke = self.checks.iter().any(|c| c.class != CheckClass::Smoke);
        if non_smoke && !self.checks.iter().any(CheckRecord::counts_as_exercising) {
            if let Some(why) = self.not_exercised_reason() {
                note.push_str(&format!(
                    " This pass does not show the change works — {why}. To show it: {}.",
                    SMOKE_ONLY_INSTRUCTION
                ));
            }
        }
        let non_discriminating: Vec<String> = self
            .checks
            .iter()
            .filter(|c| c.discriminates == Discriminates::No && c.pre_existing_failures.is_none())
            .map(|c| format!("`{}`", c.label))
            .collect();
        if !non_discriminating.is_empty() {
            note.push_str(&format!(
                " {} also passed with the change reverted (non_discriminating), so it does not \
                 show the change works on its own.",
                non_discriminating.join(", ")
            ));
        }
        let same_failures: Vec<String> = self
            .checks
            .iter()
            .filter(|c| c.discriminates == Discriminates::No && c.pre_existing_failures.is_some())
            .map(|c| format!("`{}`", c.label))
            .collect();
        if !same_failures.is_empty() {
            note.push_str(&format!(
                " {} fails the same tests with the change reverted (non_discriminating), so it \
                 does not show the change works on its own.",
                same_failures.join(", ")
            ));
        }
        if self.reproduced == Some(false) {
            note.push_str(&format!(" {NOT_REPRODUCED_NOTE}"));
        }
        note
    }

    /// 2026-09-29 (S1a/S1b): how this record stands on telling the change
    /// from the baseline, over the checks that would otherwise count
    /// ([`CheckRecord::counts_as_exercising_ignoring_discrimination`]):
    /// [`Discriminates::Yes`] when any such check failed on the baseline and
    /// passes now; [`Discriminates::No`] when none did and at least one
    /// passes on the baseline too; [`Discriminates::NotTested`] otherwise
    /// (the host could not run the comparison). The three states stay apart.
    pub fn discrimination(&self) -> Discriminates {
        let mut state = Discriminates::NotTested;
        for check in self
            .checks
            .iter()
            .filter(|c| c.counts_as_exercising_ignoring_discrimination())
        {
            match check.discriminates {
                Discriminates::Yes => return Discriminates::Yes,
                Discriminates::No => state = Discriminates::No,
                Discriminates::MechanismCoupled | Discriminates::OffTarget => {
                    if state == Discriminates::NotTested {
                        state = check.discriminates;
                    }
                }
                Discriminates::NotTested => {}
            }
        }
        state
    }

    /// AG2: the note of the first check that failed on the baseline but never
    /// calls what the issue names (entry points and the issue's expected
    /// behaviour), for the landing note.
    pub fn off_target_note(&self) -> Option<String> {
        self.checks
            .iter()
            .filter(|c| c.counts_as_exercising_ignoring_discrimination())
            .find(|c| c.discriminates == Discriminates::OffTarget)
            .and_then(|c| c.discrimination_detail.clone())
    }

    /// The host's own comparison result for the checks that do not
    /// discriminate: what each label was compared with, one sentence, for the
    /// S1c send-back brief.
    pub fn non_discriminating_comparison(&self) -> String {
        let parts: Vec<String> = self
            .checks
            .iter()
            .filter(|c| {
                c.counts_as_exercising_ignoring_discrimination()
                    && c.discriminates == Discriminates::No
            })
            .map(|c| match c.discrimination_detail.as_deref() {
                Some(detail) => format!("`{}`: {detail}", c.label),
                None => format!("`{}`: passed with and without the change", c.label),
            })
            .collect();
        parts.join("; ")
    }

    /// The sentence appended to a PASS message naming criteria that did not
    /// run (empty when every criterion ran or none were given).
    fn criteria_note(&self) -> String {
        let mut note = String::new();
        let not_run = self.criteria_not_run();
        if !not_run.is_empty() {
            let named: Vec<String> = not_run
                .iter()
                .map(|c| {
                    format!(
                        "\"{}\" ({})",
                        quote_criterion(&c.criterion),
                        c.reason.as_deref().unwrap_or("not run")
                    )
                })
                .collect();
            note.push_str(&format!(
                " Acceptance criteria NOT RUN: {}. This pass does not cover them.",
                named.join("; ")
            ));
        }
        let unchecked: Vec<String> = self
            .criteria
            .iter()
            .filter(|c| c.status == CriterionStatus::NotCheckable)
            .map(|c| format!("\"{}\"", quote_criterion(&c.criterion)))
            .collect();
        if !unchecked.is_empty() {
            note.push_str(&format!(
                " Acceptance criteria with no mechanical check (not run): {}.",
                unchecked.join("; ")
            ));
        }
        note
    }

    /// The record as the reviewer reads it (a data section body).
    pub fn render(&self) -> String {
        let mut out = String::from("checks that ran:\n");
        if self.checks.is_empty() {
            out.push_str("- (none)\n");
        }
        for check in &self.checks {
            out.push_str(&format!("- [{}] {}", check.class.as_str(), check.detail));
            if let Some(criterion) = &check.criterion {
                out.push_str(&format!(
                    " (probes criterion \"{}\")",
                    quote_criterion(criterion)
                ));
            }
            if let Some(scope) = &check.scope {
                out.push_str(&format!("; scope: {scope}"));
            }
            if check.class != CheckClass::Smoke {
                out.push_str(&format!(
                    "; reaches the change: {}",
                    check.reaches_change.as_str()
                ));
                if let Some(detail) = &check.reach_detail {
                    out.push_str(&format!(" ({detail})"));
                }
                out.push_str(&format!(
                    "; discriminates: {}",
                    check.discriminates.as_str()
                ));
                if let Some(detail) = &check.discrimination_detail {
                    out.push_str(&format!(" ({detail})"));
                }
                if check.discriminates == Discriminates::MechanismCoupled {
                    out.push_str(&format!(
                        "; {}",
                        crate::cost_router::review_gate::MECHANISM_COUPLED_NOTE
                    ));
                }
            }
            if let Some(found) = &check.pre_existing_failures {
                out.push_str(&format!(
                    "; pre_existing_failures: {} fail without the change too — {} (source: {})",
                    found.count,
                    found.describe(),
                    found.source.as_deref().unwrap_or("none")
                ));
            }
            if let Some(changed) = &check.definition_changed {
                out.push_str(&format!(
                    "; DEFINITION CHANGED by this diff, does not count: {changed}"
                ));
            }
            out.push('\n');
        }
        if !self.criteria.is_empty() {
            out.push_str("acceptance criteria:\n");
            for criterion in &self.criteria {
                out.push_str(&format!(
                    "- [{}] {}",
                    criterion.status.as_str(),
                    quote_criterion(&criterion.criterion)
                ));
                if let Some(reason) = &criterion.reason {
                    if criterion.status != CriterionStatus::Passed {
                        out.push_str(&format!(" — {reason}"));
                    }
                }
                out.push('\n');
            }
        }
        match self.reproduced {
            Some(false) => {
                out.push_str("worker's statement about reproducing the reported behaviour: ");
                out.push_str(NOT_REPRODUCED_NOTE);
                out.push('\n');
            }
            Some(true) => out.push_str(
                "worker's statement about reproducing the reported behaviour: it reproduced it \
                 before changing the code (its own statement)\n",
            ),
            None => {}
        }
        out.trim_end().to_string()
    }
}

// ── Lane V1 (b0 forensics, Failure B): what a verification check can detect ──
//
// pylint-4970 landed on `python3 -m py_compile pylint/checkers/similar.py`.
// The worker passed it as an explicit `command`, and only AUTO-detected
// smoke checks were ever marked [`Check::smoke_only`], so the byte-compile
// counted as a genuine PASS (`vacuous_reason: null`) and a change on the
// wrong code path landed. A check that cannot fail when the behaviour is
// wrong is not evidence that the behaviour is right. Every check that runs —
// explicit, auto-detected, or a criterion probe's command — is classified
// from the tables below, applied to the command text actually run: through
// `sh -c`/`bash -c`, through launchers such as `env`, `timeout`, `uv run`,
// `npx`, and part by part through a `&&`/`;`/`|` chain (a chain is genuine
// if any part is). A command the tables do not know stays
// [`CheckClass::Unclassified`] and is treated exactly as before.

/// What one verification check can detect about the change under test.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckClass {
    /// Executes code — a test runner, a script, a program run, a criterion
    /// probe — so it can fail when the behaviour is wrong.
    Genuine,
    /// Only compiles, parses, imports, lints, type-checks, installs, or
    /// prints help/version text. It cannot fail on wrong behaviour.
    Smoke,
    /// Not in the tables. Treated exactly as before this classification
    /// existed (a pass counts), and recorded so a reader can see it.
    #[default]
    Unclassified,
}

impl CheckClass {
    pub fn as_str(self) -> &'static str {
        match self {
            CheckClass::Genuine => "genuine",
            CheckClass::Smoke => "smoke",
            CheckClass::Unclassified => "unclassified",
        }
    }
}

/// A command's [`CheckClass`] and why, naming the command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandClassification {
    pub class: CheckClass,
    pub detail: String,
}

impl CommandClassification {
    fn new(class: CheckClass, shown: &str, what: &str) -> Self {
        Self {
            class,
            detail: format!("`{shown}` {what}"),
        }
    }
}

/// How a [`CommandRule`] matches the arguments after the program.
#[derive(Debug, Clone, Copy)]
enum ArgPattern {
    /// Any arguments at all.
    Any,
    /// The first argument (a subcommand) is one of these.
    First(&'static [&'static str]),
    /// The first argument is one of the first list and a later one is one of
    /// the second (`cargo test --no-run`).
    FirstWith(&'static [&'static str], &'static [&'static str]),
    /// Some argument is one of these.
    Has(&'static [&'static str]),
    /// `-c <code>` whose code only imports modules
    /// ([`python_code_is_import_only`]).
    ImportOnlyCode,
    /// `-e`/`-p <code>` whose JavaScript only loads modules
    /// ([`js_code_is_import_only`]).
    JsImportOnlyCode,
}

impl ArgPattern {
    fn matches(self, args: &[String]) -> bool {
        let is_in = |list: &[&str], arg: &String| list.contains(&arg.as_str());
        match self {
            ArgPattern::Any => true,
            ArgPattern::First(firsts) => args.first().is_some_and(|a| is_in(firsts, a)),
            ArgPattern::FirstWith(firsts, flags) => {
                args.first().is_some_and(|a| is_in(firsts, a))
                    && args.iter().skip(1).any(|a| is_in(flags, a))
            }
            ArgPattern::Has(flags) => args.iter().any(|a| is_in(flags, a)),
            ArgPattern::ImportOnlyCode => {
                args.first().map(String::as_str) == Some("-c")
                    && args
                        .get(1)
                        .is_some_and(|code| python_code_is_import_only(code))
            }
            ArgPattern::JsImportOnlyCode => {
                args.first()
                    .is_some_and(|flag| matches!(flag.as_str(), "-e" | "--eval" | "-p" | "--print"))
                    && args.get(1).is_some_and(|code| js_code_is_import_only(code))
            }
        }
    }
}

/// One row of the classification table: a program (after launchers are
/// stripped, and after `python -m <module>` is read as `<module>`), an
/// argument pattern, the class, and what the command does.
#[derive(Debug, Clone, Copy)]
struct CommandRule {
    programs: &'static [&'static str],
    args: ArgPattern,
    class: CheckClass,
    what: &'static str,
    /// For a linter or type-checker: when the repository IS the tool's own
    /// source (a `<tool>/` or `src/<tool>/` package directory — pylint's
    /// repo running `pylint`), running it executes the changed code, so the
    /// smoke verdict does not hold and the command stays unclassified.
    self_hosted_exception: bool,
}

const fn rule(
    programs: &'static [&'static str],
    args: ArgPattern,
    class: CheckClass,
    what: &'static str,
) -> CommandRule {
    CommandRule {
        programs,
        args,
        class,
        what,
        self_hosted_exception: false,
    }
}

const fn tool_rule(
    programs: &'static [&'static str],
    args: ArgPattern,
    what: &'static str,
) -> CommandRule {
    CommandRule {
        programs,
        args,
        class: CheckClass::Smoke,
        what,
        self_hosted_exception: true,
    }
}

/// Python. Every interpreter (`python`, `python3`, `python3.11`, `pypy3`) is
/// read as `python`, and `python -m <module> …` as `<module> …`.
const PYTHON_RULES: &[CommandRule] = &[
    // `pytest --collect-only` / `--co` lists tests without running one.
    rule(
        &["pytest", "py.test"],
        ArgPattern::Has(&["--collect-only", "--co"]),
        CheckClass::Smoke,
        "only collects the tests; does not run them",
    ),
    // A test runner runs tests.
    rule(
        &[
            "pytest",
            "py.test",
            "unittest",
            "nose2",
            "nosetests",
            "tox",
            "nox",
            "trial",
            "green",
        ],
        ArgPattern::Any,
        CheckClass::Genuine,
        "runs the tests",
    ),
    // `python -m py_compile <file>` byte-compiles; nothing runs.
    rule(
        &["py_compile"],
        ArgPattern::Any,
        CheckClass::Smoke,
        "byte-compiles the file; does not run it",
    ),
    // `python -m compileall <dir>` byte-compiles a tree.
    rule(
        &["compileall"],
        ArgPattern::Any,
        CheckClass::Smoke,
        "byte-compiles the files; does not run them",
    ),
    // `python -c "import pkg"`: the module loads, nothing is exercised.
    rule(
        &["python"],
        ArgPattern::ImportOnlyCode,
        CheckClass::Smoke,
        "only imports the module; does not exercise the change",
    ),
    // Type checkers on their own.
    tool_rule(
        &["mypy", "dmypy", "pyright", "pytype", "pyre"],
        ArgPattern::Any,
        "type-checks the code; does not run it",
    ),
    // Linters and formatters.
    tool_rule(
        &[
            "flake8",
            "pyflakes",
            "pycodestyle",
            "pydocstyle",
            "pylint",
            "ruff",
            "black",
            "isort",
            "bandit",
            "autopep8",
            "yapf",
        ],
        ArgPattern::Any,
        "lints or formats the code; does not run it",
    ),
    // Package installers.
    rule(
        &["pip", "pip3"],
        ArgPattern::Any,
        CheckClass::Smoke,
        "installs or inspects packages; does not run the change",
    ),
    rule(
        &["uv", "poetry", "pdm", "pipenv"],
        ArgPattern::First(&[
            "pip", "sync", "add", "lock", "venv", "install", "build", "check",
        ]),
        CheckClass::Smoke,
        "installs or builds packages; does not run the change",
    ),
];

/// JavaScript and TypeScript (`npm`/`yarn`/`pnpm`/`bun` are handled by
/// [`classify_package_manager`], which reads the script's own body).
const NODE_RULES: &[CommandRule] = &[
    // `node --check file.js` parses the file only.
    rule(
        &["node"],
        ArgPattern::Has(&["--check", "-c"]),
        CheckClass::Smoke,
        "syntax-checks the file; does not run it",
    ),
    // `node -e "require('./lib')"` only loads the module.
    rule(
        &["node"],
        ArgPattern::JsImportOnlyCode,
        CheckClass::Smoke,
        "only loads the module; does not exercise the change",
    ),
    // `node file.js`, `node --test`, `node -e '…'` execute code.
    rule(
        &["node"],
        ArgPattern::Any,
        CheckClass::Genuine,
        "runs JavaScript",
    ),
    // `deno test` / `deno run` execute; `deno check|lint|fmt` do not.
    rule(
        &["deno"],
        ArgPattern::First(&["test", "run", "task"]),
        CheckClass::Genuine,
        "runs the tests or the program",
    ),
    rule(
        &["deno"],
        ArgPattern::First(&["check", "lint", "fmt"]),
        CheckClass::Smoke,
        "type-checks, lints or formats; does not run the code",
    ),
    // The TypeScript compiler on its own.
    tool_rule(
        &["tsc", "vue-tsc"],
        ArgPattern::Any,
        "type-checks or compiles TypeScript; does not run it",
    ),
    // Linters and formatters.
    tool_rule(
        &[
            "eslint",
            "prettier",
            "biome",
            "oxlint",
            "stylelint",
            "tslint",
            "standard",
            "xo",
        ],
        ArgPattern::Any,
        "lints or formats the code; does not run it",
    ),
    // Bundlers and build steps.
    rule(
        &[
            "webpack", "rollup", "esbuild", "parcel", "babel", "swc", "tsup",
        ],
        ArgPattern::Any,
        CheckClass::Smoke,
        "builds or bundles the code; does not run it",
    ),
    rule(
        &["vite", "next", "nuxt", "astro"],
        ArgPattern::First(&["build"]),
        CheckClass::Smoke,
        "builds the app; does not run it",
    ),
    // Test runners.
    rule(
        &[
            "jest", "vitest", "mocha", "ava", "tap", "karma", "jasmine", "uvu", "c8", "nyc",
        ],
        ArgPattern::Any,
        CheckClass::Genuine,
        "runs the tests",
    ),
    rule(
        &["playwright", "cypress"],
        ArgPattern::First(&["test", "run"]),
        CheckClass::Genuine,
        "runs the tests",
    ),
];

/// Rust.
const RUST_RULES: &[CommandRule] = &[
    // `cargo test --no-run` compiles the tests without running them.
    rule(
        &["cargo"],
        ArgPattern::FirstWith(&["test", "t", "nextest", "bench"], &["--no-run"]),
        CheckClass::Smoke,
        "builds the tests without running them",
    ),
    // `cargo test|nextest|run|bench|miri` execute code.
    rule(
        &["cargo"],
        ArgPattern::First(&["test", "t", "nextest", "run", "r", "bench", "miri"]),
        CheckClass::Genuine,
        "runs the tests or the program",
    ),
    // `cargo check|build|clippy|fmt|doc` never run it.
    rule(
        &["cargo"],
        ArgPattern::First(&["check", "c", "build", "b", "clippy", "fmt", "doc"]),
        CheckClass::Smoke,
        "compiles, lints or formats; does not run the code",
    ),
    rule(
        &["rustc", "rustfmt", "clippy-driver"],
        ArgPattern::Any,
        CheckClass::Smoke,
        "compiles or formats; does not run the code",
    ),
];

/// Go.
const GO_RULES: &[CommandRule] = &[
    // `go test` / `go run` execute code.
    rule(
        &["go"],
        ArgPattern::First(&["test", "run"]),
        CheckClass::Genuine,
        "runs the tests or the program",
    ),
    // `go build|vet|fmt|…` never run it.
    rule(
        &["go"],
        ArgPattern::First(&["build", "vet", "fmt", "install", "generate", "mod"]),
        CheckClass::Smoke,
        "compiles or vets; does not run the code",
    ),
    tool_rule(
        &["gofmt", "goimports", "golangci-lint", "staticcheck"],
        ArgPattern::Any,
        "lints or formats; does not run the code",
    ),
];

/// Shell scripts (`sh -c '<script>'` is unwrapped before this table is read).
const SHELL_RULES: &[CommandRule] = &[
    // `bash -n script.sh` parses without running.
    rule(
        &["bash", "sh", "zsh", "dash", "ksh"],
        ArgPattern::Has(&["-n"]),
        CheckClass::Smoke,
        "parses the shell script; does not run it",
    ),
    // `bash script.sh` runs it.
    rule(
        &["bash", "sh", "zsh", "dash", "ksh"],
        ArgPattern::Any,
        CheckClass::Genuine,
        "runs the shell script",
    ),
    rule(
        &["shellcheck"],
        ArgPattern::Any,
        CheckClass::Smoke,
        "lints the shell script; does not run it",
    ),
];

/// Other languages' syntax checks, compilers and test runners.
const OTHER_LANGUAGE_RULES: &[CommandRule] = &[
    // `ruby -c`, `perl -c`, `php -l`: syntax checks only.
    rule(
        &["ruby", "perl"],
        ArgPattern::Has(&["-c"]),
        CheckClass::Smoke,
        "syntax-checks the file; does not run it",
    ),
    rule(
        &["php"],
        ArgPattern::Has(&["-l"]),
        CheckClass::Smoke,
        "syntax-checks the file; does not run it",
    ),
    rule(
        &["ruby", "perl", "php"],
        ArgPattern::Any,
        CheckClass::Genuine,
        "runs the script",
    ),
    rule(
        &["rspec", "phpunit", "pest", "ctest"],
        ArgPattern::Any,
        CheckClass::Genuine,
        "runs the tests",
    ),
    rule(
        &["rake"],
        ArgPattern::First(&["test", "spec"]),
        CheckClass::Genuine,
        "runs the tests",
    ),
    tool_rule(
        &["rubocop"],
        ArgPattern::Any,
        "lints the code; does not run it",
    ),
    // JVM compilers on their own.
    rule(
        &["javac", "kotlinc", "scalac"],
        ArgPattern::Any,
        CheckClass::Smoke,
        "compiles; does not run the code",
    ),
    // Maven/Gradle: a test phase runs tests; compile-only goals do not.
    rule(
        &["mvn", "gradle"],
        ArgPattern::Has(&["test", "verify", "check", "integration-test"]),
        CheckClass::Genuine,
        "runs the tests",
    ),
    rule(
        &["mvn", "gradle"],
        ArgPattern::Has(&[
            "compile",
            "test-compile",
            "compileJava",
            "compileKotlin",
            "assemble",
        ]),
        CheckClass::Smoke,
        "compiles; does not run the tests",
    ),
    // .NET, Swift, Elixir, Zig.
    rule(
        &["dotnet", "swift", "mix", "zig"],
        ArgPattern::First(&["test"]),
        CheckClass::Genuine,
        "runs the tests",
    ),
    rule(
        &["dotnet", "swift", "mix", "zig"],
        ArgPattern::First(&["build", "format", "compile"]),
        CheckClass::Smoke,
        "compiles or formats; does not run the code",
    ),
];

/// Task runners, by target name.
const TASK_RUNNER_RULES: &[CommandRule] = &[
    // `make test`, `just check`, …
    rule(
        &["make", "just", "task"],
        ArgPattern::First(&[
            "test",
            "tests",
            "check",
            "test-all",
            "unittest",
            "unit",
            "pytest",
            "spec",
            "e2e",
            "integration",
        ]),
        CheckClass::Genuine,
        "runs the test target",
    ),
    // `make build`, `make lint`, …
    rule(
        &["make", "just", "task"],
        ArgPattern::First(&[
            "build",
            "all",
            "lint",
            "fmt",
            "format",
            "typecheck",
            "compile",
            "install",
        ]),
        CheckClass::Smoke,
        "builds, lints or installs; does not run the tests",
    ),
];

/// Every table, in lookup order (the first matching row wins).
const COMMAND_RULE_TABLES: &[&[CommandRule]] = &[
    PYTHON_RULES,
    NODE_RULES,
    RUST_RULES,
    GO_RULES,
    SHELL_RULES,
    OTHER_LANGUAGE_RULES,
    TASK_RUNNER_RULES,
];

/// The arguments that, alone, only print help or version text.
const HELP_OR_VERSION_ARGS: &[&str] = &[
    "--help",
    "-h",
    "-help",
    "--version",
    "-V",
    "help",
    "version",
];

/// Shell builtins and plumbing that never verify anything themselves; a
/// segment made of one of these is ignored when a chain is classified.
const NEUTRAL_PROGRAMS: &[&str] = &[
    "cd", "pushd", "popd", "export", "set", "unset", "source", ".", "echo", "printf", "true",
    "false", ":", "exit", "return", "test", "[", "[[", "mkdir", "rm", "cp", "mv", "touch", "ls",
    "cat", "pwd", "which", "type", "command", "sleep", "wait", "tee", "head", "tail", "grep", "wc",
    "sort", "git", "!",
];

/// The package managers whose `run <script>` [`classify_package_manager`]
/// resolves from `package.json`.
const NODE_PACKAGE_MANAGERS: &[&str] = &["npm", "yarn", "pnpm", "bun"];

/// A launcher that runs the command after it unchanged: `timeout 60 pytest`
/// is classified as `pytest`.
struct CommandWrapper {
    program: &'static str,
    /// The launcher's own subcommand (`uv run`), when it has one.
    subcommand: Option<&'static str>,
    /// Its options that take a separate value (`conda run -n env …`).
    value_options: &'static [&'static str],
}

const fn wrapper(
    program: &'static str,
    subcommand: Option<&'static str>,
    value_options: &'static [&'static str],
) -> CommandWrapper {
    CommandWrapper {
        program,
        subcommand,
        value_options,
    }
}

/// Launchers stripped before classification.
const COMMAND_WRAPPERS: &[CommandWrapper] = &[
    wrapper("env", None, &["-u", "--unset", "-C", "--chdir"]),
    wrapper("time", None, &[]),
    wrapper("nice", None, &["-n"]),
    wrapper("nohup", None, &[]),
    wrapper("timeout", None, &["-s", "--signal", "-k", "--kill-after"]),
    wrapper("stdbuf", None, &[]),
    wrapper("xvfb-run", None, &["-n", "-s", "-f", "-e", "-p"]),
    wrapper("exec", None, &[]),
    wrapper("corepack", None, &[]),
    wrapper("dotenv", None, &["-e", "-f", "-c"]),
    wrapper(
        "uv",
        Some("run"),
        &[
            "--with",
            "--python",
            "-p",
            "--package",
            "--extra",
            "--group",
            "--env-file",
            "--directory",
            "--project",
        ],
    ),
    wrapper("poetry", Some("run"), &[]),
    wrapper("pipenv", Some("run"), &[]),
    wrapper("pdm", Some("run"), &[]),
    wrapper("rye", Some("run"), &[]),
    wrapper("hatch", Some("run"), &[]),
    wrapper("conda", Some("run"), &["-n", "--name", "-p", "--prefix"]),
    wrapper("mamba", Some("run"), &["-n", "--name", "-p", "--prefix"]),
    wrapper(
        "micromamba",
        Some("run"),
        &["-n", "--name", "-p", "--prefix"],
    ),
    wrapper("npx", None, &["-p", "--package"]),
    wrapper("pnpx", None, &[]),
    wrapper("bunx", None, &[]),
    wrapper("npm", Some("exec"), &["-p", "--package"]),
    wrapper("pnpm", Some("exec"), &[]),
    wrapper("pnpm", Some("dlx"), &[]),
    wrapper("yarn", Some("exec"), &[]),
    wrapper("yarn", Some("dlx"), &[]),
    wrapper("bun", Some("x"), &[]),
    wrapper("bundle", Some("exec"), &[]),
];

/// Shells whose `-c '<script>'` is classified as the script itself.
const SHELLS: &[&str] = &["sh", "bash", "zsh", "dash", "ksh"];

/// How deep `sh -c`, `npm run <script>` and `coverage run` are followed.
const MAX_CLASSIFY_DEPTH: usize = 4;

/// Characters of a command quoted in a classification's detail.
const CLASSIFIED_COMMAND_MAX_CHARS: usize = 160;

fn shown_command(text: &str) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() <= CLASSIFIED_COMMAND_MAX_CHARS {
        return text;
    }
    let cut: String = text.chars().take(CLASSIFIED_COMMAND_MAX_CHARS).collect();
    format!("{cut}…")
}

/// The program name a rule matches: the path's last component, lower-cased,
/// with `.exe` and the Maven/Gradle wrapper spellings folded in.
fn program_base(word: &str) -> String {
    let base = word
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(word)
        .to_lowercase();
    let base = base.strip_suffix(".exe").unwrap_or(&base).to_string();
    match base.as_str() {
        "mvnw" => "mvn".to_string(),
        "gradlew" => "gradle".to_string(),
        _ => base,
    }
}

fn is_python_interpreter(base: &str) -> bool {
    (base.starts_with("python") && !base.contains('-')) || base.starts_with("pypy")
}

/// Lane V1: whether `word` names a program the classification knows — a
/// guard so a plain-text criterion is only read as a command when it starts
/// with a real program ([`plain_command_probe`]).
fn is_known_program(word: &str) -> bool {
    if word.contains('/') || word.contains('\\') {
        return false;
    }
    let base = program_base(word);
    is_python_interpreter(&base)
        || NODE_PACKAGE_MANAGERS.contains(&base.as_str())
        || COMMAND_RULE_TABLES.iter().any(|table| {
            table
                .iter()
                .any(|rule| rule.programs.contains(&base.as_str()))
        })
}

/// Whether `dir` is the source tree of the tool `program` (see
/// [`CommandRule::self_hosted_exception`]).
fn runs_from_own_source_tree(dir: &Path, program: &str) -> bool {
    !program.is_empty() && (dir.join(program).is_dir() || dir.join("src").join(program).is_dir())
}

/// Python code given to `-c` that only imports modules (and at most prints a
/// literal or a module attribute, or `pass`es): proves the import works,
/// exercises nothing.
fn python_code_is_import_only(code: &str) -> bool {
    let mut any = false;
    for statement in code.split([';', '\n']).map(str::trim) {
        if statement.is_empty() {
            continue;
        }
        any = true;
        let import = statement.starts_with("import ")
            || (statement.starts_with("from ") && statement.contains(" import "));
        let harmless_print = statement
            .strip_prefix("print(")
            .and_then(|rest| rest.strip_suffix(')'))
            .is_some_and(|inner| !inner.contains('('));
        if !(import || harmless_print || statement == "pass") {
            return false;
        }
    }
    any
}

/// A leading `NAME=value` shell assignment.
fn is_shell_assignment(word: &str) -> bool {
    match word.split_once('=') {
        Some((name, _)) => {
            !name.is_empty()
                && name
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        }
        None => false,
    }
}

/// `words` with one launcher ([`COMMAND_WRAPPERS`]) and its options removed,
/// or `None` when `words` does not start with one (or nothing follows it).
fn strip_wrapper(words: &[String]) -> Option<Vec<String>> {
    let base = program_base(words.first()?);
    let wrapper = COMMAND_WRAPPERS.iter().find(|w| {
        w.program == base
            && w.subcommand
                .is_none_or(|sub| words.get(1).map(String::as_str) == Some(sub))
    })?;
    let mut i = 1 + usize::from(wrapper.subcommand.is_some());
    while i < words.len() {
        let word = words[i].as_str();
        if word == "--" {
            i += 1;
            break;
        }
        if is_shell_assignment(word) && wrapper.program == "env" {
            i += 1;
            continue;
        }
        if !word.starts_with('-') || word == "-" {
            break;
        }
        i += if wrapper.value_options.contains(&word) {
            2
        } else {
            1
        };
    }
    if wrapper.program == "timeout" {
        // The duration.
        i += 1;
    }
    (i < words.len()).then(|| words[i..].to_vec())
}

/// Python's own options before `-m`/`-c`/the script (`python -W error -m pytest`).
fn skip_python_options(args: &[String]) -> &[String] {
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "-X" || arg == "-W" {
            i += 2;
        } else if (arg.starts_with('-')
            && arg != "-m"
            && arg != "-c"
            && arg != "-"
            && !arg.starts_with("--")
            && arg.len() <= 3)
            || ((arg.starts_with("-X") || arg.starts_with("-W")) && arg.len() > 2)
        {
            i += 1;
        } else {
            break;
        }
    }
    &args[i.min(args.len())..]
}

/// The script a shell runs with `-c` (`bash -lc '<script>'`), if any.
fn shell_c_script(args: &[String]) -> Option<String> {
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "-o" || arg == "+o" {
            i += 2;
            continue;
        }
        if !(arg.starts_with('-') || arg.starts_with('+')) {
            return None;
        }
        if !arg.starts_with("--")
            && arg.len() > 1
            && arg
                .get(1..)
                .is_some_and(|rest| rest.chars().all(|c| c.is_ascii_alphabetic()))
            && arg.contains('c')
        {
            return args.get(i + 1).cloned();
        }
        i += 1;
    }
    None
}

/// `coverage run`'s own options that take a value.
const COVERAGE_VALUE_OPTIONS: &[&str] = &[
    "--source",
    "--omit",
    "--include",
    "--rcfile",
    "--context",
    "--data-file",
];

/// A redirection word (`>out.log`, `2>&1`, `<in`); the second value says the
/// target is the NEXT word (`> out.log`).
static REDIRECTION_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:\d+|&)?(?:>>|>|<)(.*)$").unwrap());

fn strip_redirections(words: Vec<String>) -> Vec<String> {
    let mut out = Vec::with_capacity(words.len());
    let mut skip_next = false;
    for word in words {
        if skip_next {
            skip_next = false;
            continue;
        }
        if let Some(caps) = REDIRECTION_RE.captures(&word) {
            skip_next = caps.get(1).is_none_or(|m| m.as_str().is_empty());
            continue;
        }
        out.push(word);
    }
    out
}

/// Split one shell segment on unquoted single `|` (a pipeline); `||` never
/// reaches here ([`split_shell_segments`] already split on it).
fn split_pipeline(segment: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut chars = segment.chars();
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            current.push(c);
            if q == '"' && c == '\\' {
                if let Some(next) = chars.next() {
                    current.push(next);
                }
                continue;
            }
            if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '\'' | '"' => {
                quote = Some(c);
                current.push(c);
            }
            '|' => parts.push(std::mem::take(&mut current)),
            _ => current.push(c),
        }
    }
    parts.push(current);
    parts
        .into_iter()
        .map(|p| p.trim().trim_start_matches('&').trim().to_string())
        .filter(|p| !p.is_empty())
        .collect()
}

/// Lane V1: classify a command line by what it can detect. See the section
/// comment above; the tables are [`COMMAND_RULE_TABLES`].
pub(crate) fn classify_command(command: &str, dir: Option<&Path>) -> CommandClassification {
    classify_command_at_depth(command, dir, 0)
}

fn classify_command_at_depth(
    command: &str,
    dir: Option<&Path>,
    depth: usize,
) -> CommandClassification {
    // 2026-09-29 (b1 forensics, psf-1142 / pytest-7432): a heredoc's body is
    // the stdin of the command that names it, not more shell lines — `python -
    // <<'PY' … PY` runs that body as a Python script.
    let (stripped, bodies) = extract_heredocs(command);
    let mut parts = Vec::new();
    for segment in split_shell_segments(&stripped) {
        for piece in split_pipeline(&segment.text) {
            let text = piece
                .trim()
                .trim_start_matches(['(', '{'])
                .trim_end_matches([')', '}'])
                .trim();
            if text.is_empty() {
                continue;
            }
            let (words, stdin_script) =
                take_heredoc_placeholder(strip_redirections(shell_words(text)), &bodies);
            let shown = restore_heredoc_placeholders(text);
            if let Some(classified) =
                classify_words(&words, &shown, dir, depth, stdin_script.as_deref())
            {
                parts.push(classified);
            }
        }
    }
    combine_classifications(parts, command)
}

/// The word a heredoc operator (`<<'PY'`) is replaced with while its body is
/// held aside by [`extract_heredocs`]; `__permagent_heredoc_<n>__`.
const HEREDOC_PLACEHOLDER_PREFIX: &str = "__permagent_heredoc_";

/// A heredoc operator: `<<WORD`, `<<-WORD`, `<<'WORD'`, `<<"WORD"`, `<<\WORD`.
static HEREDOC_OPERATOR_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"<<(-?)[ \t]*(?:'([A-Za-z_][A-Za-z0-9_]*)'|"([A-Za-z_][A-Za-z0-9_]*)"|\\?([A-Za-z_][A-Za-z0-9_]*))"#,
    )
    .unwrap()
});

/// Whether byte offset `at` of `line` sits inside a single- or double-quoted
/// string (a `<<` inside `python -c "x << y"` is not a heredoc).
fn inside_quotes(line: &str, at: usize) -> bool {
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (i, c) in line.char_indices() {
        if i >= at {
            break;
        }
        if escaped {
            escaped = false;
            continue;
        }
        match quote {
            Some(q) if c == q => quote = None,
            Some('"') if c == '\\' => escaped = true,
            Some(_) => {}
            None if c == '\'' || c == '"' => quote = Some(c),
            None if c == '\\' => escaped = true,
            None => {}
        }
    }
    quote.is_some()
}

/// Split heredoc bodies out of a command line: every heredoc operator is
/// replaced with a placeholder word ([`HEREDOC_PLACEHOLDER_PREFIX`]) and the
/// lines up to its terminator are removed and returned, in order. A command
/// without `<<` comes back unchanged with no bodies. A body whose terminator
/// never comes runs to the end of the command, as the shell reads it.
fn extract_heredocs(command: &str) -> (String, Vec<String>) {
    if !command.contains("<<") {
        return (command.to_string(), Vec::new());
    }
    let mut out: Vec<String> = Vec::new();
    let mut bodies: Vec<String> = Vec::new();
    let mut lines = command.split('\n');
    while let Some(line) = lines.next() {
        let mut pending: Vec<(bool, String)> = Vec::new();
        let mut rewritten = String::new();
        let mut last = 0;
        for caps in HEREDOC_OPERATOR_RE.captures_iter(line) {
            let Some(whole) = caps.get(0) else { continue };
            // `<<<` is a here-string, not a heredoc.
            if whole.start() > 0 && line.as_bytes()[whole.start() - 1] == b'<' {
                continue;
            }
            if inside_quotes(line, whole.start()) {
                continue;
            }
            let Some(delimiter) = caps.get(2).or_else(|| caps.get(3)).or_else(|| caps.get(4))
            else {
                continue;
            };
            rewritten.push_str(line.get(last..whole.start()).unwrap_or(""));
            rewritten.push_str(&format!(
                " {HEREDOC_PLACEHOLDER_PREFIX}{}__ ",
                bodies.len() + pending.len()
            ));
            last = whole.end();
            pending.push((&caps[1] == "-", delimiter.as_str().to_string()));
        }
        rewritten.push_str(line.get(last..).unwrap_or(""));
        out.push(rewritten);
        for (strip_tabs, delimiter) in pending {
            let mut body: Vec<&str> = Vec::new();
            for body_line in lines.by_ref() {
                let candidate = if strip_tabs {
                    body_line.trim_start_matches('\t')
                } else {
                    body_line
                };
                if candidate.trim_end() == delimiter {
                    break;
                }
                body.push(body_line);
            }
            bodies.push(body.join("\n"));
        }
    }
    (out.join("\n"), bodies)
}

/// `words` without its heredoc placeholder, and the body that placeholder
/// stands for (the command's stdin script), if it had one.
fn take_heredoc_placeholder(
    words: Vec<String>,
    bodies: &[String],
) -> (Vec<String>, Option<String>) {
    let mut script = None;
    let kept = words
        .into_iter()
        .filter(|word| {
            match word
                .strip_prefix(HEREDOC_PLACEHOLDER_PREFIX)
                .and_then(|rest| rest.strip_suffix("__"))
                .and_then(|n| n.parse::<usize>().ok())
            {
                Some(index) => {
                    if script.is_none() {
                        script = bodies.get(index).cloned();
                    }
                    false
                }
                None => true,
            }
        })
        .collect();
    (kept, script)
}

/// `text` with heredoc placeholders shown as `<<…` again, for a detail line.
fn restore_heredoc_placeholders(text: &str) -> String {
    static PLACEHOLDER_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\s*__permagent_heredoc_\d+__\s*").unwrap());
    PLACEHOLDER_RE.replace_all(text, " <<… ").trim().to_string()
}

/// JavaScript given to `node -e`/`-p` that only loads modules (and at most
/// logs a literal or a property): proves the module loads, exercises nothing.
fn js_code_is_import_only(code: &str) -> bool {
    static REQUIRE_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"^(?:(?:const|let|var)\s+[\w{}\s,$]+=\s*)?(?:require|import)\s*\(\s*['"][^'"]+['"]\s*\)$"#,
        )
        .unwrap()
    });
    static IMPORT_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"^import\s+(?:[\w{}\s,*$]+\s+from\s+)?['"][^'"]+['"]$"#).unwrap()
    });
    let mut any = false;
    for statement in code.split([';', '\n']).map(str::trim) {
        if statement.is_empty() {
            continue;
        }
        any = true;
        let log = statement
            .strip_prefix("console.log(")
            .and_then(|rest| rest.strip_suffix(')'))
            .is_some_and(|inner| !inner.contains('('));
        if !(REQUIRE_RE.is_match(statement) || IMPORT_RE.is_match(statement) || log) {
            return false;
        }
    }
    any
}

/// A chain is genuine if any part is; otherwise unclassified if any part is;
/// otherwise smoke if any part is (every smoke part named).
fn combine_classifications(
    parts: Vec<CommandClassification>,
    whole: &str,
) -> CommandClassification {
    if let Some(genuine) = parts.iter().find(|p| p.class == CheckClass::Genuine) {
        return genuine.clone();
    }
    if let Some(unknown) = parts.iter().find(|p| p.class == CheckClass::Unclassified) {
        return unknown.clone();
    }
    let smoke: Vec<&str> = parts.iter().map(|p| p.detail.as_str()).collect();
    if !smoke.is_empty() {
        return CommandClassification {
            class: CheckClass::Smoke,
            detail: smoke.join("; "),
        };
    }
    CommandClassification::new(
        CheckClass::Unclassified,
        &shown_command(whole),
        "runs no command the classification table knows",
    )
}

/// Classify one simple command (a pipeline element, redirections removed).
/// `None` for shell plumbing that neither verifies nor fails to
/// ([`NEUTRAL_PROGRAMS`], a bare assignment).
fn classify_words(
    words: &[String],
    text: &str,
    dir: Option<&Path>,
    depth: usize,
    stdin_script: Option<&str>,
) -> Option<CommandClassification> {
    let shown = shown_command(text);
    let mut words: Vec<String> = words.to_vec();
    for _ in 0..8 {
        while words.first().is_some_and(|w| is_shell_assignment(w)) {
            words.remove(0);
        }
        match strip_wrapper(&words) {
            Some(rest) => words = rest,
            None => break,
        }
    }
    let first = words.first()?.clone();
    if !first.contains('/') && NEUTRAL_PROGRAMS.contains(&first.as_str()) {
        return None;
    }
    let mut program = program_base(&first);
    let mut args: Vec<String> = words[1..].to_vec();
    // 2026-09-29 (b1 forensics): a heredoc (or other inline stdin script)
    // given to an interpreter that reads its program from stdin.
    let stdin_script = stdin_script.filter(|script| !script.trim().is_empty());

    if SHELLS.contains(&program.as_str()) {
        if let Some(script) = shell_c_script(&args) {
            if depth >= MAX_CLASSIFY_DEPTH {
                return Some(CommandClassification::new(
                    CheckClass::Unclassified,
                    &shown,
                    "nests shells too deeply to classify",
                ));
            }
            return Some(classify_command_at_depth(&script, dir, depth + 1));
        }
        // `bash <<'SH' … SH` / `bash -s <<…`: the body is the script.
        if let Some(script) = stdin_script {
            let reads_stdin = args
                .iter()
                .all(|a| a == "-" || (a.starts_with('-') && !a.starts_with("--") && a != "-n"));
            if reads_stdin {
                if depth >= MAX_CLASSIFY_DEPTH {
                    return Some(CommandClassification::new(
                        CheckClass::Unclassified,
                        &shown,
                        "nests shells too deeply to classify",
                    ));
                }
                return Some(classify_command_at_depth(script, dir, depth + 1));
            }
        }
    }

    let mut via_python_m = false;
    if is_python_interpreter(&program) {
        let rest = skip_python_options(&args).to_vec();
        if rest.len() >= 2 && rest[0] == "-m" {
            program = rest[1].to_lowercase();
            args = rest[2..].to_vec();
            via_python_m = true;
        } else {
            program = "python".to_string();
            args = rest;
            // `python - <<'PY' … PY` (or `python <<PY`): the body is inline
            // Python code, read exactly like `python -c '<body>'`.
            if let Some(script) = stdin_script {
                if args.is_empty() || args[0] == "-" {
                    let tail: Vec<String> = args.iter().skip(1).cloned().collect();
                    args = std::iter::once("-c".to_string())
                        .chain(std::iter::once(script.to_string()))
                        .chain(tail)
                        .collect();
                }
            }
        }
    }
    // `node - <<'JS' … JS` / `node <<JS`: inline JavaScript, as `node -e`.
    if program == "node" {
        if let Some(script) = stdin_script {
            if args.is_empty() || args[0] == "-" {
                args = vec!["-e".to_string(), script.to_string()];
            }
        }
    }

    // `coverage run [-m] <target>` runs `<target>` under coverage.
    if program == "coverage" && args.first().map(String::as_str) == Some("run") {
        if depth >= MAX_CLASSIFY_DEPTH {
            return Some(CommandClassification::new(
                CheckClass::Unclassified,
                &shown,
                "nests launchers too deeply to classify",
            ));
        }
        let mut i = 1;
        while i < args.len() && args[i].starts_with('-') && args[i] != "-m" {
            i += if COVERAGE_VALUE_OPTIONS.contains(&args[i].as_str()) {
                2
            } else {
                1
            };
        }
        let mut rewritten = vec!["python".to_string()];
        rewritten.extend(args.iter().skip(i).cloned());
        return classify_words(&rewritten, text, dir, depth + 1, stdin_script);
    }

    if !args.is_empty()
        && args.len() <= 2
        && args
            .iter()
            .all(|a| HELP_OR_VERSION_ARGS.contains(&a.as_str()))
    {
        return Some(CommandClassification::new(
            CheckClass::Smoke,
            &shown,
            "prints help or version text; does not exercise the change",
        ));
    }

    if NODE_PACKAGE_MANAGERS.contains(&program.as_str()) {
        return Some(classify_package_manager(
            &program, &args, &shown, dir, depth,
        ));
    }

    for table in COMMAND_RULE_TABLES {
        for rule in *table {
            if !rule.programs.contains(&program.as_str()) || !rule.args.matches(&args) {
                continue;
            }
            if rule.self_hosted_exception
                && dir.is_some_and(|d| runs_from_own_source_tree(d, &program))
            {
                return Some(CommandClassification::new(
                    CheckClass::Unclassified,
                    &shown,
                    &format!(
                        "runs `{program}` from its own source tree, which executes the changed \
                         code"
                    ),
                ));
            }
            return Some(CommandClassification::new(rule.class, &shown, rule.what));
        }
    }

    if via_python_m {
        return Some(CommandClassification::new(
            CheckClass::Genuine,
            &shown,
            &format!("runs the Python module `{program}`"),
        ));
    }
    if program == "python" {
        return Some(match args.first().map(String::as_str) {
            // An import-only `-c` matched the table above.
            Some("-c") => {
                CommandClassification::new(CheckClass::Genuine, &shown, "runs inline Python code")
            }
            Some(script) if !script.starts_with('-') => CommandClassification::new(
                CheckClass::Genuine,
                &shown,
                &format!("runs the Python script `{script}`"),
            ),
            _ => CommandClassification::new(
                CheckClass::Unclassified,
                &shown,
                "starts Python without a script",
            ),
        });
    }
    if first.contains('/') {
        return Some(CommandClassification::new(
            CheckClass::Genuine,
            &shown,
            &format!("executes the script `{first}`"),
        ));
    }
    Some(CommandClassification::new(
        CheckClass::Unclassified,
        &shown,
        &format!("runs `{program}`, which the classification table does not know"),
    ))
}

/// `npm`/`yarn`/`pnpm`/`bun`: installs are smoke; `test` and `run <script>`
/// are classified by the script's own body from `package.json` when `dir`
/// has one, else by the script's name.
fn classify_package_manager(
    manager: &str,
    args: &[String],
    shown: &str,
    dir: Option<&Path>,
    depth: usize,
) -> CommandClassification {
    const VALUE_OPTIONS: &[&str] = &[
        "--prefix",
        "-C",
        "--cwd",
        "--dir",
        "--filter",
        "-F",
        "--workspace",
        "-w",
    ];
    let mut i = 0;
    while i < args.len() && args[i].starts_with('-') {
        i += if VALUE_OPTIONS.contains(&args[i].as_str()) {
            2
        } else {
            1
        };
    }
    let Some((sub, tail)) = args[i.min(args.len())..].split_first() else {
        return CommandClassification::new(
            CheckClass::Unclassified,
            shown,
            &format!("runs `{manager}` with no command"),
        );
    };
    match sub.as_str() {
        "install" | "i" | "ci" | "add" | "update" | "up" | "upgrade" | "audit" | "outdated"
        | "remove" | "rm" | "uninstall" | "link" | "prune" | "dedupe" => {
            CommandClassification::new(
                CheckClass::Smoke,
                shown,
                "installs or audits dependencies; does not run the change",
            )
        }
        "test" | "t" | "tst" if manager == "bun" && sub == "test" => {
            CommandClassification::new(CheckClass::Genuine, shown, "runs bun's test runner")
        }
        "test" | "t" | "tst" => package_script_classification("test", shown, dir, depth)
            .unwrap_or_else(|| {
                CommandClassification::new(
                    CheckClass::Genuine,
                    shown,
                    "runs the package's test script",
                )
            }),
        "run" | "run-script" => match tail.first() {
            Some(script) => classify_script_by_name(script, shown, dir, depth),
            None => CommandClassification::new(
                CheckClass::Unclassified,
                shown,
                "lists the package scripts",
            ),
        },
        other if manager != "npm" => {
            let is_file = [".js", ".mjs", ".cjs", ".ts", ".tsx"]
                .iter()
                .any(|ext| other.ends_with(ext));
            if manager == "bun" && is_file {
                CommandClassification::new(
                    CheckClass::Genuine,
                    shown,
                    &format!("runs the script `{other}`"),
                )
            } else {
                classify_script_by_name(other, shown, dir, depth)
            }
        }
        other => CommandClassification::new(
            CheckClass::Unclassified,
            shown,
            &format!("runs `npm {other}`, which the classification table does not know"),
        ),
    }
}

/// A `package.json` script classified by its own body, if `dir` has it.
fn package_script_classification(
    script: &str,
    shown: &str,
    dir: Option<&Path>,
    depth: usize,
) -> Option<CommandClassification> {
    let body = read_package_scripts(dir?).get(script)?.clone();
    if body.trim().is_empty() || depth >= MAX_CLASSIFY_DEPTH {
        return None;
    }
    let inner = classify_command_at_depth(&body, dir, depth + 1);
    Some(CommandClassification {
        class: inner.class,
        detail: format!(
            "`{shown}` runs the `{script}` script (`{}`): {}",
            shown_command(&body),
            inner.detail
        ),
    })
}

/// A package script classified by its body, else by its name: a name that
/// says test is genuine, one that says build/lint/type-check is smoke.
fn classify_script_by_name(
    script: &str,
    shown: &str,
    dir: Option<&Path>,
    depth: usize,
) -> CommandClassification {
    if let Some(classified) = package_script_classification(script, shown, dir, depth) {
        return classified;
    }
    let lower = script.to_lowercase();
    if ["test", "spec", "e2e", "jest", "vitest", "mocha"]
        .iter()
        .any(|k| lower.contains(k))
    {
        return CommandClassification::new(
            CheckClass::Genuine,
            shown,
            &format!("runs the `{script}` script, a test script by name"),
        );
    }
    let smoke_names = [
        "build",
        "lint",
        "typecheck",
        "type-check",
        "types",
        "tsc",
        "format",
        "fmt",
        "prettier",
        "eslint",
        "compile",
        "check-types",
    ];
    let head = lower.split(':').next().unwrap_or(&lower);
    if smoke_names.contains(&head) {
        return CommandClassification::new(
            CheckClass::Smoke,
            shown,
            &format!(
                "runs the `{script}` script, a build/lint/type-check script by name; does not \
                 run the change"
            ),
        );
    }
    CommandClassification::new(
        CheckClass::Unclassified,
        shown,
        &format!("runs the `{script}` script, which the classification table does not know"),
    )
}

/// Lane V1: the class of one check as it actually runs: a shell command or a
/// criterion probe's command is classified from its text; a direct check
/// from its program and arguments; a file/symbol probe checks the criterion
/// directly (R21c: genuine); markdown hygiene is unclassified (treated as
/// before). A check detection itself marked [`Check::smoke_only`] is smoke.
fn check_classification(check: &Check, dir: &Path) -> CommandClassification {
    let classified = match &check.exec {
        Exec::Direct { program, args } => {
            let words: Vec<String> = std::iter::once(program.clone())
                .chain(args.iter().cloned())
                .collect();
            classify_words(&words, &check.label, Some(dir), 0, None)
                .unwrap_or_else(|| combine_classifications(Vec::new(), &check.label))
        }
        Exec::Shell(command) | Exec::Probe(ProbeKind::CommandExitsZero(command)) => {
            classify_command(command, Some(dir))
        }
        Exec::Probe(_) => CommandClassification::new(
            CheckClass::Genuine,
            &check.label,
            "checks the criterion directly",
        ),
        Exec::Markdown { .. } => CommandClassification::new(
            CheckClass::Unclassified,
            &check.label,
            "checks documentation hygiene",
        ),
    };
    if check.is_smoke && classified.class != CheckClass::Smoke {
        return CommandClassification::new(
            CheckClass::Smoke,
            &check.label,
            "is a syntax-only smoke check; does not run the code",
        );
    }
    classified
}

/// A structured failure: the failing command, its exit code, the (normalized,
/// bounded) errors, and the self-governed bound. `CallToolResult::error` sets
/// `is_error`, which is what the loop guard reads to classify a same-failure
/// loop.
fn fail_result(check: &Check, exit_code: Option<i32>, output: &str) -> CallToolResult {
    fail_result_against_baseline(check, exit_code, output, None)
}

/// [`fail_result`] with what re-running the check on the baseline showed
/// ([`FailureBaseline`]): the message separates the failures that are new with
/// the change from those already failing before it, and when both exist the
/// fix instruction refers only to the new ones.
fn fail_result_against_baseline(
    check: &Check,
    exit_code: Option<i32>,
    output: &str,
    baseline: Option<&FailureBaseline>,
) -> CallToolResult {
    let code = match exit_code {
        Some(code) => code.to_string(),
        None => "killed".to_string(),
    };
    let body = clamp_output(&normalize(output));
    let note = baseline
        .and_then(FailureBaseline::comparison_note)
        .map(|note| format!("{note}\n\n"))
        .unwrap_or_default();
    let fix = if matches!(baseline, Some(FailureBaseline::Mixed { .. })) {
        "Fix the failures that are new with your change (only those), then run verify again."
    } else {
        "Fix what these errors point to, then run verify again."
    };
    let message = format!(
        "FAIL - `{label}` failed (exit {code}).\n\n{body}\n\n{note}\
         {fix} If the same failure \
         persists after two or three focused attempts, stop and hand it to the user \
         with these errors rather than repeating - identical retries make no progress \
         and are blocked by the runaway-loop guard.",
        label = check.label,
    );
    observation(
        CallToolResult::error(vec![Content::text(message).with_priority(0.0)]),
        Some(&check.label),
        Some("fail"),
        Some(&body),
        None,
    )
}

/// A check failed because the interpreter/runtime it ran under could not
/// IMPORT a dependency (see [`missing_import_dependency`]) — reported as its
/// own ENVIRONMENT class, distinct from [`fail_result`]'s generic "FAIL", so
/// the model does not spend its bounded fix-and-reverify attempts editing
/// application code for a gap that editing code cannot close. Still
/// `CallToolResult::error` (so `is_error` is set and the existing runaway-loop
/// guard still bounds a genuinely stuck run) — only the message and the
/// `verdict` tag change.
fn environment_dependency_result(
    check: &Check,
    exit_code: Option<i32>,
    output: &str,
    missing: &str,
) -> CallToolResult {
    let code = match exit_code {
        Some(code) => code.to_string(),
        None => "killed".to_string(),
    };
    let body = clamp_output(&normalize(output));
    let message = format!(
        "ENVIRONMENT - `{label}` failed (exit {code}), but not because of a defect in the \
         code under test: the interpreter/runtime it ran under could not import `{missing}`.\n\n\
         {body}\n\n\
         This is a missing dependency for THIS interpreter/runtime, not a bug to fix by \
         editing application code — a machine can have more than one interpreter (e.g. \
         several `python3`s) where only some have `{missing}` installed. To resolve it: \
         install `{missing}` for the interpreter this check actually used (e.g. \
         `python3 -m pip install {missing}`, `npm install {missing}`, or the project's own \
         package manager), point the project at its existing virtualenv/lockfile if it has \
         one, or pass `verify` an explicit `command` that runs the check with an interpreter \
         that already has `{missing}`. Do not add or change application code to work around \
         a missing test dependency. Then run verify again.",
        label = check.label,
    );
    observation(
        CallToolResult::error(vec![Content::text(message).with_priority(0.0)]),
        Some(&check.label),
        Some("environment"),
        Some(&body),
        None,
    )
}

/// 2026-09-29 (M5): for a shell check whose program is missing, the
/// equivalent command that exists here ([`ground_command`]), as one sentence.
fn rewrite_hint(check: &Check, resolves: &dyn Fn(&str) -> bool) -> Option<String> {
    let command = match &check.exec {
        Exec::Shell(command) | Exec::Probe(ProbeKind::CommandExitsZero(command)) => command,
        Exec::Direct { .. } => &check.label,
        _ => return None,
    };
    match ground_command(command, resolves) {
        GroundedCommand::Rewritten { command, note } => Some(format!(
            " An equivalent that exists here: `{command}` ({note})."
        )),
        _ => None,
    }
}

/// 2026-09-29 (M1): a check that could not run because of the environment —
/// its command could not start, its interpreter is missing, its runner could
/// not load (see [`environment_block_reason`]). The same `environment` verdict
/// as [`environment_dependency_result`]; still `is_error` for the loop guard.
/// The evidence's first line is the reason, so a transcript reader can state
/// it without re-deriving it from the output.
fn environment_blocked_result(
    check: &Check,
    exit_code: Option<i32>,
    output: &str,
    reason: &str,
    hint: Option<&str>,
) -> CallToolResult {
    let code = match exit_code {
        Some(code) => format!(" (exit {code})"),
        None => String::new(),
    };
    let body = if output.trim().is_empty() {
        String::new()
    } else {
        clamp_output(&normalize(output))
    };
    let message = format!(
        "ENVIRONMENT - `{label}` could not run here{code}: {reason}. This says nothing about \
         the code under test and is not something to fix by editing application code.{hint}\n\n\
         {body}\n\n\
         Do not re-run this command unchanged: it will fail the same way until the environment \
         changes. Use the environment the host prepared (the ENVIRONMENT section of your brief), \
         run an equivalent command that exists here, or — when nothing can run — say so plainly \
         in your report; the change will then be reviewed as unverified.",
        label = check.label,
        hint = hint.unwrap_or(""),
    );
    let evidence = if body.is_empty() {
        reason.to_string()
    } else {
        format!("{reason}\n{body}")
    };
    observation(
        CallToolResult::error(vec![Content::text(message).with_priority(0.0)]),
        Some(&check.label),
        Some("environment"),
        Some(&evidence),
        None,
    )
}

fn error_result(message: &str) -> CallToolResult {
    observation(
        CallToolResult::error(vec![Content::text(message.to_string()).with_priority(0.0)]),
        None,
        Some("error"),
        Some(message),
        None,
    )
}

/// R21c: the verdict [`no_checks_result`] reports — deliberately NEITHER
/// `"pass"` NOR `"fail"`. Zero checks ran, so there is nothing to grade;
/// claiming `"pass"` (as this used to) was itself the defect (M23 dschat: a
/// fizzbuzz-shaped goal with no detectable test suite got a `PASS` from
/// verify and a `vacuous_passes` count against it — verify CLAIMED a pass
/// with nothing run, when the honest answer was that nothing COULD run).
/// `is_authoritative_pass` reads only `verdict == "pass"`, so this verdict is
/// never mistaken for one — no consumer needs to special-case it.
pub const NO_CHECKS_VERDICT: &str = "no_checks";

/// A "no checks configured" outcome: the project type was recognized but has
/// nothing runnable to verify yet (a fresh scaffold, a placeholder-only test,
/// or pytest collecting nothing) — and no acceptance-criteria probe could
/// stand in for a real check (see [`synthesize_probe_checks`]). This is NOT a
/// failure, so neither the loop guard nor the model treats it as a phantom
/// failure to chase — but as of R21c it is also, honestly, NOT a pass:
/// [`NO_CHECKS_VERDICT`] reports plainly that zero checks ran, rather than
/// dressing that up as a `"pass"` a consumer might trust. Because
/// `is_authoritative_pass` requires `verdict == "pass"`, this result now
/// automatically reads as "no verify evidence" to every consumer that
/// predicate feeds (`after_turn::scan_verify_positions`,
/// `orchestrator::scan_verify_evidence`) — the done-claim path treats
/// it exactly like an unverified edit, which still routes to Review for the
/// cross-family reviewer to inspect, rather than auto-landing on an
/// unearned green.
fn no_checks_result(reason: &str) -> CallToolResult {
    let message = format!(
        "NO CHECKS - {reason} Nothing to verify yet. Add tests or a build/test script and run \
         verify again, or pass an explicit `command` to run a specific check."
    );
    observation(
        CallToolResult::success(vec![Content::text(message.clone()).with_priority(0.0)]),
        None,
        Some(NO_CHECKS_VERDICT),
        Some(&message),
        None,
    )
}

// ── 2026-09-29 (M3): evidence gathered through the shell counts ─────────────
//
// b0 sphinx: attempts 2 and 3 ran `python3 -m pytest tests/test_directive_code.py`
// through `shell` and got "21 passed, 20 errors" — every error a missing theme
// package, every pass including the new regression test. That was real
// evidence the fix works, and it counted for nothing: not as proof, not as
// progress, not shown to anyone. A recognised test runner run through the
// shell is now recorded as evidence of kind `shell_observed`. It is weaker
// than a `verify` run — the harness did not choose the command, and the
// output may be truncated — and it is labelled that way everywhere; it never
// stands in for a verify pass at a gate.

/// The `kind` of a [`ShellObservedEvidence`].
pub const SHELL_OBSERVED_KIND: &str = "shell_observed";

/// How every labelled mention of shell-observed evidence begins.
pub const SHELL_OBSERVED_LABEL: &str =
    "shell-observed (weaker than a verify run: the worker chose the command and ran it through \
     the shell)";

/// Test counts parsed from a runner's summary line.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestCounts {
    pub passed: u64,
    pub failed: u64,
    pub errors: u64,
    pub skipped: u64,
}

impl TestCounts {
    pub fn render(&self) -> String {
        let mut parts = vec![format!("{} passed", self.passed)];
        if self.failed > 0 {
            parts.push(format!("{} failed", self.failed));
        }
        if self.errors > 0 {
            parts.push(format!("{} errors", self.errors));
        }
        if self.skipped > 0 {
            parts.push(format!("{} skipped", self.skipped));
        }
        parts.join(", ")
    }
}

/// Whether a run's failures/errors say something about the code or about
/// the environment it ran in, as far as the output makes that decidable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureAttribution {
    /// Nothing failed.
    None,
    /// Every failure/error names an environment cause (a package that is
    /// not part of the repository, a missing plugin/theme/fixture) and
    /// nothing in the output points at the code.
    Environment,
    /// At least one failure is a real test failure (an assertion, an
    /// exception the change could raise, a repository module that no longer
    /// imports).
    Code,
    /// Something failed and the output does not say which. Never guessed.
    Undecided,
    /// The run happened with the change deliberately taken out (a stash, a
    /// checkout of the base revision, a backup copied over the file), to
    /// prove the baseline fails. Its failure is the expected one and says
    /// nothing against the worker's code. 2026-09-30 (AP2).
    BaselineProof,
}

impl FailureAttribution {
    pub fn as_str(self) -> &'static str {
        match self {
            FailureAttribution::None => "nothing failed",
            FailureAttribution::Environment => "every failure is environmental",
            FailureAttribution::Code => "at least one failure points at the code",
            FailureAttribution::Undecided => "failures not attributable from the output",
            FailureAttribution::BaselineProof => "a run with the change taken out (baseline proof)",
        }
    }
}

/// One recognised test run observed through the `shell` tool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShellObservedEvidence {
    /// Always [`SHELL_OBSERVED_KIND`].
    pub kind: String,
    pub command: String,
    pub exit_code: Option<i32>,
    /// Parsed from the runner's summary line, when it has a known shape.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub counts: Option<TestCounts>,
    pub attribution: FailureAttribution,
    /// The environment causes the output names (missing packages, plugins,
    /// themes, fixtures), deduplicated.
    #[serde(default)]
    pub environment_causes: Vec<String>,
    /// A bounded observed traceback, not a verdict: tests may deliberately
    /// print/catch exceptions and a pipeline may mask an actual failure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub traceback_excerpt: Option<String>,
}

impl ShellObservedEvidence {
    /// One labelled line for the reviewer, the brief and the card.
    pub fn render(&self) -> String {
        let status = match self.exit_code {
            Some(code) => format!("exit {code}"),
            None => "killed".to_string(),
        };
        let mut line = format!("[{SHELL_OBSERVED_LABEL}] `{}` → {status}", self.command);
        if let Some(counts) = &self.counts {
            line.push_str(&format!(": {}", counts.render()));
        }
        match self.attribution {
            FailureAttribution::None => {}
            FailureAttribution::Environment => line.push_str(&format!(
                "; every failure/error is environmental ({})",
                self.environment_causes.join(", ")
            )),
            FailureAttribution::Code => line.push_str("; at least one failure points at the code"),
            FailureAttribution::Undecided => {
                line.push_str("; the output does not say whether the failures are the code's")
            }
            FailureAttribution::BaselineProof => line.push_str(
                "; ran with the change taken out to prove the baseline (not a failure of the code)",
            ),
        }
        if let Some(excerpt) = &self.traceback_excerpt {
            line.push_str(&format!(
                "; output also contains a Python traceback (possibly expected/caught); \
                 exit status alone is not proof the probe succeeded: {excerpt}"
            ));
        }
        line
    }

    /// Stable key for "is this the same evidence as last time": the command
    /// and the result. A caller counting progress should count a key once.
    pub fn progress_key(&self) -> String {
        format!(
            "{}\n{:?}\n{:?}\n{:?}",
            self.command
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" "),
            self.exit_code,
            self.counts,
            self.attribution
        )
    }
}

/// 2026-09-29 (M3): does this shell-observed run count as verification
/// progress for a worker's turn budget? True when the runner reported at
/// least one passing test and none of its failures points at the code (none
/// failed, or every failure is environmental). A run whose failures are code
/// failures or undecidable, or with no parsed counts, is not progress.
/// Pair it with [`ShellObservedEvidence::progress_key`] so the same result
/// re-observed is not counted twice.
pub fn shell_observed_counts_as_progress(evidence: &ShellObservedEvidence) -> bool {
    let Some(counts) = &evidence.counts else {
        return false;
    };
    counts.passed > 0
        && matches!(
            evidence.attribution,
            FailureAttribution::None | FailureAttribution::Environment
        )
}

/// 2026-09-29 (M3): the one call for the turn budget (worker N): given a
/// `shell` call's command, exit status and output, and the worktree it ran
/// in, whether it was a recognised test run that counts as progress
/// ([`observe_shell_run`] + [`shell_observed_counts_as_progress`]).
pub fn shell_run_counts_as_verification_progress(
    command: &str,
    exit_code: Option<i32>,
    output: &str,
    dir: Option<&Path>,
) -> bool {
    observe_shell_run(command, exit_code, output, dir)
        .as_ref()
        .is_some_and(shell_observed_counts_as_progress)
}

/// pytest: the final `N passed, M errors in 1.2s` line.
static PYTEST_SUMMARY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?m)^=*\s*((?:\d+ (?:passed|failed|errors?|skipped|xfailed|xpassed|deselected|warnings?|rerun)(?:, )?)+) in [\d.]+s\b",
    )
    .unwrap()
});
static COUNT_TOKEN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(\d+) (passed|passing|failed|failing|errors?|skipped|pending|todo|ignored)")
        .unwrap()
});
/// unittest: `Ran N tests in` … `OK` / `FAILED (failures=1, errors=2, skipped=3)`.
static UNITTEST_RAN_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^Ran (\d+) tests? in ").unwrap());
static UNITTEST_RESULT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^(?:OK|FAILED)(?: \(([^)]*)\))?\s*$").unwrap());
/// jest / vitest: the `Tests:` line.
static JS_TESTS_LINE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^\s*Tests:?\s+(.*\d+ (?:passed|failed|total).*)$").unwrap());
/// cargo test: `test result: ok. 5 passed; 0 failed; 1 ignored`.
static CARGO_RESULT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"test result: \w+\. (\d+) passed; (\d+) failed; (\d+) ignored").unwrap()
});
/// mocha: `N passing` / `N failing` / `N pending`.
static MOCHA_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^\s*(\d+) (passing|failing|pending)\b").unwrap());

fn add_count(counts: &mut TestCounts, n: u64, word: &str) {
    match word {
        "passed" | "passing" => counts.passed += n,
        "failed" | "failing" => counts.failed += n,
        "error" | "errors" => counts.errors += n,
        "skipped" | "pending" | "todo" | "ignored" => counts.skipped += n,
        _ => {}
    }
}

/// 2026-09-29 (M3): test counts from the common runners' summary lines
/// (pytest, unittest, jest/vitest, cargo test, mocha), or `None` when the
/// output has no recognisable summary. The LAST pytest/jest summary wins.
pub fn parse_test_counts(output: &str) -> Option<TestCounts> {
    let token_counts = |text: &str| {
        let mut counts = TestCounts::default();
        for caps in COUNT_TOKEN_RE.captures_iter(text) {
            if let Ok(n) = caps[1].parse::<u64>() {
                add_count(&mut counts, n, &caps[2]);
            }
        }
        counts
    };
    if let Some(caps) = PYTEST_SUMMARY_RE.captures_iter(output).last() {
        return Some(token_counts(&caps[1]));
    }
    if let Some(ran) = UNITTEST_RAN_RE.captures_iter(output).last() {
        let total: u64 = ran[1].parse().unwrap_or(0);
        let mut counts = TestCounts::default();
        if let Some(result) = UNITTEST_RESULT_RE.captures_iter(output).last() {
            for part in result.get(1).map_or("", |m| m.as_str()).split(',') {
                if let Some((key, value)) = part.trim().split_once('=') {
                    let n: u64 = value.trim().parse().unwrap_or(0);
                    match key.trim() {
                        "failures" => counts.failed += n,
                        "errors" => counts.errors += n,
                        "skipped" | "expected failures" => counts.skipped += n,
                        _ => {}
                    }
                }
            }
        }
        counts.passed = total.saturating_sub(counts.failed + counts.errors + counts.skipped);
        return Some(counts);
    }
    if let Some(caps) = JS_TESTS_LINE_RE.captures_iter(output).last() {
        return Some(token_counts(&caps[1]));
    }
    let mut cargo = TestCounts::default();
    let mut saw_cargo = false;
    for caps in CARGO_RESULT_RE.captures_iter(output) {
        saw_cargo = true;
        cargo.passed += caps[1].parse::<u64>().unwrap_or(0);
        cargo.failed += caps[2].parse::<u64>().unwrap_or(0);
        cargo.skipped += caps[3].parse::<u64>().unwrap_or(0);
    }
    if saw_cargo {
        return Some(cargo);
    }
    let mut mocha = TestCounts::default();
    let mut saw_mocha = false;
    for caps in MOCHA_RE.captures_iter(output) {
        saw_mocha = true;
        if let Ok(n) = caps[1].parse::<u64>() {
            add_count(&mut mocha, n, &caps[2]);
        }
    }
    saw_mocha.then_some(mocha)
}

/// Environment causes a failing test run names: a missing plugin, theme,
/// extension or fixture (the package-level ones come from
/// [`missing_import_names`]).
static ENV_CAUSE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"Could not import extension ([\w.\-]+)|no theme named '([^']+)'|fixture '([\w]+)' not found|(?:plugin|Plugin) '?([\w.\-]+)'? (?:not found|could not be loaded)",
    )
    .unwrap()
});

/// Output lines that point at the code: an assertion, or an exception type
/// the change itself could raise, on pytest's `E ` lines or in a short
/// summary's `FAILED … - <Exc>` line.
static CODE_FAILURE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?m)^E\s+(?:[\w.]+\.)?(?:AssertionError|assert\b|TypeError|ValueError|AttributeError|NameError|KeyError|IndexError|SyntaxError|IndentationError|ZeroDivisionError|RecursionError|UnboundLocalError)|(?m)^FAILED \S+ - (?:AssertionError|assert\b|TypeError|ValueError|AttributeError|NameError|KeyError|IndexError|SyntaxError)|(?m)^\s*(?:AssertionError|thread '.*' panicked at|● .* › )|(?m)^\s*Expected[: ].*\n\s*Received[: ]",
    )
    .unwrap()
});

/// 2026-09-29 (M3): attribute a run's failures to the environment or the
/// code, where the output makes that decidable. `dir` is the repository the
/// run tested: a missing module that is part of it points at the code.
pub fn attribute_failures(
    counts: Option<&TestCounts>,
    exit_code: Option<i32>,
    output: &str,
    dir: Option<&Path>,
) -> (FailureAttribution, Vec<String>) {
    let failing = match counts {
        Some(c) => c.failed + c.errors > 0,
        None => exit_code != Some(0),
    };
    let mut causes: Vec<String> = Vec::new();
    let mut in_repo_missing = false;
    for name in missing_import_names(output) {
        match dir {
            Some(dir) if module_is_in_repo(&name, dir) => in_repo_missing = true,
            _ => {
                let cause = format!("missing package `{name}`");
                if !causes.contains(&cause) {
                    causes.push(cause);
                }
            }
        }
    }
    for caps in ENV_CAUSE_RE.captures_iter(output) {
        let cause = if let Some(m) = caps.get(1) {
            format!("extension `{}` not importable", m.as_str())
        } else if let Some(m) = caps.get(2) {
            format!("theme `{}` not installed", m.as_str())
        } else if let Some(m) = caps.get(3) {
            format!("fixture `{}` not provided (a missing plugin)", m.as_str())
        } else if let Some(m) = caps.get(4) {
            format!("plugin `{}` not loaded", m.as_str())
        } else {
            continue;
        };
        if !causes.contains(&cause) {
            causes.push(cause);
        }
    }
    if let Some(program) = missing_program(output) {
        let cause = format!("program `{program}` not found");
        if !causes.contains(&cause) {
            causes.push(cause);
        }
    }
    if !failing {
        return (FailureAttribution::None, causes);
    }
    if in_repo_missing || CODE_FAILURE_RE.is_match(output) {
        return (FailureAttribution::Code, causes);
    }
    if !causes.is_empty() {
        return (FailureAttribution::Environment, causes);
    }
    (FailureAttribution::Undecided, causes)
}

/// Recognize an actual traceback-shaped output block, not a mention in a
/// source line or a test name. Keep only a short header/terminal excerpt;
/// frame paths/source lines need not be repeated in the reviewer prompt.
/// This is evidence only: a caught or deliberately printed exception is
/// indistinguishable from a crash here, so no exit status is rewritten.
fn observed_python_traceback(output: &str) -> Option<String> {
    static FRAME: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"^  File ".+", line [0-9]+(?:, in .+)?$"#).unwrap());
    static TERMINAL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"^(?:[A-Za-z_][A-Za-z_0-9]*\.)*(?:[A-Za-z_][A-Za-z_0-9]*(?:Error|Exception)|Exception|SystemExit|KeyboardInterrupt|StopIteration)(?::.*)?$",
        )
        .unwrap()
    });
    let mut in_traceback = false;
    let mut saw_frame = false;
    for line in output.lines() {
        let line = line.trim_end();
        if line == "Traceback (most recent call last):" {
            in_traceback = true;
            saw_frame = false;
        } else if in_traceback && FRAME.is_match(line) {
            saw_frame = true;
        } else if in_traceback && saw_frame && TERMINAL.is_match(line) {
            const EXCERPT_MAX_CHARS: usize = 236;
            const PREFIX: &str = "Traceback (most recent call last): … ";
            let terminal_budget = EXCERPT_MAX_CHARS.saturating_sub(PREFIX.chars().count());
            let terminal: String = line
                .chars()
                .filter(|c| !c.is_control())
                .take(terminal_budget)
                .collect();
            return Some(format!("{PREFIX}{terminal}"));
        } else if in_traceback && !line.is_empty() && !line.starts_with(' ') {
            // A different unindented output block ends the candidate trace.
            in_traceback = false;
            saw_frame = false;
        }
    }
    None
}

/// 2026-09-29 (M3): a `shell` call that ran a recognised test runner (its
/// command classifies as genuine, [`classify_command`]) recorded as
/// shell-observed evidence; `None` for any other command.
pub fn observe_shell_run(
    command: &str,
    exit_code: Option<i32>,
    output: &str,
    dir: Option<&Path>,
) -> Option<ShellObservedEvidence> {
    let command = command.trim();
    if command.is_empty() || classify_command(command, dir).class != CheckClass::Genuine {
        return None;
    }
    let counts = parse_test_counts(output);
    let (attribution, environment_causes) =
        attribute_failures(counts.as_ref(), exit_code, output, dir);
    Some(ShellObservedEvidence {
        kind: SHELL_OBSERVED_KIND.to_string(),
        command: shown_command(command),
        exit_code,
        counts,
        attribution,
        environment_causes,
        traceback_excerpt: observed_python_traceback(output),
    })
}

// ── 2026-09-29 (M1/M4): what verification an attempt tried ─────────────────

/// Where one verification attempt came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttemptSource {
    /// The `verify` tool (authoritative).
    Verify,
    /// A recognised test runner through `shell` (weaker; see
    /// [`SHELL_OBSERVED_LABEL`]).
    ShellObserved,
}

/// One verification attempt read from a worker's transcript.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationAttempt {
    pub source: AttemptSource,
    pub command: String,
    /// `pass`, `fail`, `environment`, `no_checks`, `error` for a verify
    /// call; `exit N` for a shell-observed run.
    pub outcome: String,
    /// Set when the attempt was blocked by the environment, with why.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment_reason: Option<String>,
    /// True when it is evidence against the code (a genuine verify FAIL, or
    /// a shell run whose failures point at the code).
    #[serde(default)]
    pub code_failure: bool,
    /// True for a genuine (non-vacuous) verify pass.
    #[serde(default)]
    pub genuine_pass: bool,
    /// The program the shell said it could not find or start, if any
    /// (`python` in b0 sphinx) — so the next brief can stop promising a
    /// command that uses it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub missing_program: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell: Option<ShellObservedEvidence>,
    /// 2026-09-29 (P1): `yes` when this attempt passed and the same command
    /// failed on the code earlier in the transcript, before a later edit —
    /// a reproduction that fails before the fix and passes after it, the
    /// strongest evidence there is. `None` otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discriminates: Option<Discriminates>,
}

impl VerificationAttempt {
    /// One line for the brief and the review input.
    pub fn render(&self) -> String {
        let mut line = match (&self.source, &self.shell) {
            (AttemptSource::ShellObserved, Some(shell)) => shell.render(),
            _ => {
                let mut line = format!("[verify] `{}` → {}", self.command, self.outcome);
                if let Some(reason) = &self.environment_reason {
                    line.push_str(&format!(" (blocked by the environment: {reason})"));
                }
                line
            }
        };
        if self.discriminates == Some(Discriminates::Yes) {
            line.push_str(
                "; discriminates: yes (the same command failed earlier, before the last edit)",
            );
        }
        line
    }
}

/// `(exit N)` as a verify message prints it.
static VERIFY_TEXT_EXIT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\(exit (\d+)\)").unwrap());

fn tool_base_name(name: &str) -> &str {
    name.rsplit("__").next().unwrap_or(name)
}

/// 2026-09-29 (M1/M4): every verification attempt in a worker transcript
/// given as `(role, content_json)` rows: each `verify` call with its verdict
/// (a pre-2026-09-29 `fail` that was really a missing program is re-read as
/// environment), and each `shell` call that ran a recognised test runner
/// ([`observe_shell_run`]). `dir` is the repository the attempt worked in.
pub fn verification_attempts(
    rows: &[(String, serde_json::Value)],
    dir: Option<&Path>,
) -> Vec<VerificationAttempt> {
    let mut requests: HashMap<String, (String, serde_json::Value)> = HashMap::new();
    let mut attempts: Vec<VerificationAttempt> = Vec::new();
    // 2026-09-29 (P1): successful edits seen before each attempt, so a pass
    // after an earlier failure of the same command (with an edit between)
    // can be marked as discriminating.
    let mut edits = 0usize;
    let mut edits_before: Vec<usize> = Vec::new();
    // 2026-09-30 (AP2): every `shell` command in order, and for each
    // shell-observed attempt its `(attempt index, shell command index)`.
    let mut shell_log: Vec<String> = Vec::new();
    let mut shell_attempts: Vec<(usize, usize)> = Vec::new();
    for (_, content) in rows {
        let Some(items) = content.as_array() else {
            continue;
        };
        for item in items {
            match item.get("type").and_then(|t| t.as_str()) {
                Some("toolRequest") => {
                    let Some(id) = item.get("id").and_then(|v| v.as_str()) else {
                        continue;
                    };
                    let Some(call) = item.pointer("/toolCall/value") else {
                        continue;
                    };
                    let name = call.get("name").and_then(|n| n.as_str()).unwrap_or("");
                    let args = call.get("arguments").cloned().unwrap_or_default();
                    requests.insert(id.to_string(), (tool_base_name(name).to_string(), args));
                }
                Some("toolResponse") => {
                    let Some(id) = item.get("id").and_then(|v| v.as_str()) else {
                        continue;
                    };
                    let Some((tool, args)) = requests.get(id) else {
                        continue;
                    };
                    let Some(value) = item.pointer("/toolResult/value") else {
                        continue;
                    };
                    while edits_before.len() < attempts.len() {
                        edits_before.push(edits);
                    }
                    if is_mutating_tool(tool) {
                        if value.get("isError").and_then(|v| v.as_bool()) != Some(true) {
                            edits += 1;
                        }
                        continue;
                    }
                    let text: String = value
                        .get("content")
                        .and_then(|c| c.as_array())
                        .map(|parts| {
                            parts
                                .iter()
                                .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
                                .collect::<Vec<_>>()
                                .join("\n")
                        })
                        .unwrap_or_default();
                    let structured = value.get("structuredContent");
                    match tool.as_str() {
                        "verify" => {
                            if let Some(attempt) = verify_attempt(args, structured, &text, dir) {
                                attempts.push(attempt);
                            }
                        }
                        "shell" => {
                            let command = args.get("command").and_then(|c| c.as_str());
                            let Some(command) = command else { continue };
                            shell_log.push(command.to_string());
                            let exit_code = structured
                                .and_then(|s| s.get("exit_code"))
                                .and_then(|c| c.as_i64())
                                .map(|c| c as i32);
                            let output = match structured {
                                Some(s) => format!(
                                    "{}\n{}",
                                    s.get("stdout").and_then(|v| v.as_str()).unwrap_or(""),
                                    s.get("stderr").and_then(|v| v.as_str()).unwrap_or("")
                                ),
                                None => text.clone(),
                            };
                            if let Some(shell) = observe_shell_run(command, exit_code, &output, dir)
                            {
                                let environment_reason = match shell.attribution {
                                    FailureAttribution::Environment => {
                                        Some(shell.environment_causes.join(", "))
                                    }
                                    _ => environment_block_reason(exit_code, &output, None, dir)
                                        .filter(|_| shell.counts.is_none()),
                                };
                                shell_attempts.push((attempts.len(), shell_log.len() - 1));
                                attempts.push(VerificationAttempt {
                                    source: AttemptSource::ShellObserved,
                                    command: shell.command.clone(),
                                    outcome: exit_code
                                        .map_or("killed".to_string(), |c| format!("exit {c}")),
                                    environment_reason,
                                    code_failure: shell.attribution == FailureAttribution::Code,
                                    genuine_pass: false,
                                    missing_program: missing_program(&output),
                                    shell: Some(shell),
                                    discriminates: None,
                                });
                            }
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    }
    while edits_before.len() < attempts.len() {
        edits_before.push(edits);
    }
    mark_baseline_proofs(&mut attempts, &shell_log, &shell_attempts);
    mark_discriminating_attempts(&mut attempts, &edits_before);
    attempts
}

/// 2026-09-30 (AP2): how many `shell` calls away (before, and after) a run a
/// baseline-restoring (and a restoring) command still frames it.
const BASELINE_PROOF_WINDOW: usize = 3;

/// The simple commands of a shell line, split at `&&`, `||`, `;`, `|` and
/// newlines, each as its words.
fn command_segments(command: &str) -> Vec<Vec<&str>> {
    command
        .split(['\n', ';', '|', '&'])
        .map(|segment| segment.split_whitespace().collect::<Vec<_>>())
        .filter(|words| !words.is_empty())
        .collect()
}

fn looks_like_backup(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    ["bak", "orig", "backup", "baseline", "/tmp/"]
        .iter()
        .any(|marker| lower.contains(marker))
}

/// A command that puts the pre-change content back in place of the worker's:
/// `git stash`, `git checkout <rev> -- <path>` (a rev other than `HEAD`),
/// `git restore --source=<rev>`, `git show <rev>:<path> > <file>`, or `cp` of
/// a backup over a file.
fn restores_baseline(command: &str) -> bool {
    command_segments(command).iter().any(|words| {
        match (words.first().copied(), words.get(1).copied()) {
            (Some("git"), Some("stash")) => !matches!(
                words.get(2).copied(),
                Some("pop" | "apply" | "list" | "drop" | "show" | "clear" | "branch")
            ),
            (Some("git"), Some("checkout")) => {
                let dashes = words.iter().position(|w| *w == "--");
                matches!(dashes, Some(at) if at >= 3 && words[2] != "HEAD")
            }
            (Some("git"), Some("restore")) => words
                .iter()
                .any(|w| w.strip_prefix("--source=").is_some_and(|rev| rev != "HEAD")),
            (Some("git"), Some("show")) => {
                words.iter().any(|w| w.contains(':') && !w.starts_with('-'))
                    && words.iter().any(|w| w.starts_with('>'))
            }
            (Some("cp"), _) => {
                let args: Vec<&&str> = words[1..].iter().filter(|w| !w.starts_with('-')).collect();
                args.len() >= 2 && looks_like_backup(args[0])
            }
            _ => false,
        }
    })
}

/// A command that brings the worker's change back: `git stash pop|apply`,
/// `git checkout HEAD -- <path>`, `git checkout -- <path>`, `git restore
/// <path>`, `git reset --hard`, or a `cp` of a backup over a file.
fn restores_change(command: &str) -> bool {
    command_segments(command).iter().any(|words| {
        match (words.first().copied(), words.get(1).copied()) {
            (Some("git"), Some("stash")) => matches!(words.get(2).copied(), Some("pop" | "apply")),
            (Some("git"), Some("checkout")) => {
                matches!(words.get(2).copied(), Some("--" | "HEAD")) && words.contains(&"--")
            }
            (Some("git"), Some("restore")) => true,
            (Some("git"), Some("reset")) => words.contains(&"--hard"),
            (Some("cp"), _) => {
                let args: Vec<&&str> = words[1..].iter().filter(|w| !w.starts_with('-')).collect();
                args.len() >= 2 && looks_like_backup(args[0])
            }
            _ => false,
        }
    })
}

/// AP2: a shell-observed run that failed on the code while the change was
/// deliberately out of the tree — a baseline-restoring command in the same
/// shell call or within [`BASELINE_PROOF_WINDOW`] calls before it, and a
/// restoring command in the same call or within the window after it — proves
/// the baseline fails; it is `baseline_proof`, not a failure of the code. A
/// failing run on the working tree stays `code`.
fn mark_baseline_proofs(
    attempts: &mut [VerificationAttempt],
    shell_log: &[String],
    shell_attempts: &[(usize, usize)],
) {
    for &(attempt_at, log_at) in shell_attempts {
        let Some(attempt) = attempts.get_mut(attempt_at) else {
            continue;
        };
        let Some(shell) = attempt.shell.as_mut() else {
            continue;
        };
        if shell.attribution != FailureAttribution::Code {
            continue;
        }
        let before = shell_log[log_at.saturating_sub(BASELINE_PROOF_WINDOW)..=log_at]
            .iter()
            .any(|c| restores_baseline(c));
        let after = shell_log[log_at..(log_at + BASELINE_PROOF_WINDOW + 1).min(shell_log.len())]
            .iter()
            .any(|c| restores_change(c));
        if before && after {
            shell.attribution = FailureAttribution::BaselineProof;
            attempt.code_failure = false;
        }
    }
}

/// Whether an attempt passed (a genuine verify pass, or a shell run that
/// exited 0) — the half of "fails before, passes after" that comes second.
fn attempt_passed(attempt: &VerificationAttempt) -> bool {
    match attempt.source {
        AttemptSource::Verify => attempt.genuine_pass,
        AttemptSource::ShellObserved => attempt.outcome == "exit 0",
    }
}

/// Whether an attempt failed on the code (not the environment).
fn attempt_failed_on_code(attempt: &VerificationAttempt) -> bool {
    if attempt.environment_reason.is_some() {
        return false;
    }
    match attempt.source {
        AttemptSource::Verify => attempt.code_failure,
        AttemptSource::ShellObserved => {
            attempt.outcome != "exit 0"
                && attempt.shell.as_ref().is_some_and(|s| {
                    !matches!(
                        s.attribution,
                        FailureAttribution::Environment | FailureAttribution::BaselineProof
                    )
                })
        }
    }
}

/// P1: an attempt that passed after the same command failed on the code
/// earlier, with an edit between, discriminates.
fn mark_discriminating_attempts(attempts: &mut [VerificationAttempt], edits_before: &[usize]) {
    let discriminating: Vec<bool> = attempts
        .iter()
        .enumerate()
        .map(|(later, attempt)| {
            if !attempt_passed(attempt) {
                return false;
            }
            let command = normalized_command(&attempt.command);
            let edits_at_pass = edits_before.get(later).copied().unwrap_or_default();
            attempts
                .iter()
                .take(later)
                .enumerate()
                .any(|(earlier, previous)| {
                    attempt_failed_on_code(previous)
                        && normalized_command(&previous.command) == command
                        && edits_before.get(earlier).copied().unwrap_or_default() < edits_at_pass
                })
        })
        .collect();
    for (attempt, yes) in attempts.iter_mut().zip(discriminating) {
        if yes {
            attempt.discriminates = Some(Discriminates::Yes);
        }
    }
}

fn verify_attempt(
    args: &serde_json::Value,
    structured: Option<&serde_json::Value>,
    text: &str,
    dir: Option<&Path>,
) -> Option<VerificationAttempt> {
    let observation: VerificationObservation = serde_json::from_value(structured?.clone()).ok()?;
    if observation.kind != VERIFICATION_OBSERVATION_KIND {
        return None;
    }
    let command = observation
        .command
        .clone()
        .or_else(|| {
            args.get("command")
                .and_then(|c| c.as_str())
                .map(str::to_string)
        })
        .unwrap_or_else(|| "verify (auto-detected checks)".to_string());
    let verdict = observation.verdict.clone().unwrap_or_default();
    let evidence = observation.evidence.clone().unwrap_or_default();
    let exit_code = VERIFY_TEXT_EXIT_RE
        .captures(text)
        .and_then(|caps| caps[1].parse::<i32>().ok());
    let environment_reason = match verdict.as_str() {
        // An import gap names its package; `environment_blocked_result`
        // leads its evidence with the reason.
        "environment" => Some(
            missing_external_dependency(&evidence, dir)
                .map(|d| {
                    format!(
                        "the interpreter/runtime cannot import `{d}`, which is not part of this \
                         repository"
                    )
                })
                .or_else(|| {
                    evidence
                        .lines()
                        .next()
                        .map(str::trim)
                        .filter(|line| !line.is_empty())
                        .map(str::to_string)
                })
                .unwrap_or_else(|| "the environment could not run it".to_string()),
        ),
        // A pre-2026-09-29 FAIL for a program that was never found.
        "fail" => environment_block_reason(exit_code, &evidence, None, dir),
        // A pre-2026-09-29 "not found on PATH" error.
        "error" if evidence.contains("was not found on PATH") => {
            Some(evidence.split(". ").next().unwrap_or(&evidence).to_string())
        }
        _ => None,
    };
    let is_pass = verdict == "pass";
    let genuine_pass = is_pass && observation.vacuous_reason.is_none();
    let missing = environment_reason
        .as_ref()
        .and_then(|_| missing_program_named(&evidence));
    Some(VerificationAttempt {
        source: AttemptSource::Verify,
        command: shown_command(&command),
        outcome: if environment_reason.is_some() {
            "environment".to_string()
        } else {
            verdict.clone()
        },
        code_failure: verdict == "fail" && environment_reason.is_none(),
        environment_reason,
        genuine_pass,
        missing_program: missing,
        shell: None,
        discriminates: None,
    })
}

/// The program an environment-blocked result names as missing: the shell's
/// own report ([`missing_program`]), or verify's "`X` was not found on PATH"
/// / "`X` could not be found or started" lead.
fn missing_program_named(evidence: &str) -> Option<String> {
    static LEAD_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?m)^`([^`\s]+)` (?:was not found on PATH|could not be found or started)")
            .unwrap()
    });
    missing_program(evidence).or_else(|| LEAD_RE.captures(evidence).map(|caps| caps[1].to_string()))
}

/// 2026-09-29 (M1): the reasons an attempt's verification was blocked by
/// the environment, when that is the whole story: at least one attempt was
/// environment-blocked, none was a genuine verify pass, and none is evidence
/// against the code (a genuine FAIL, or a shell run whose failures point at
/// the code). `None` otherwise — including when nothing was attempted.
pub fn environment_blocked_reasons(attempts: &[VerificationAttempt]) -> Option<Vec<String>> {
    if attempts.iter().any(|a| a.genuine_pass || a.code_failure) {
        return None;
    }
    let mut reasons: Vec<String> = Vec::new();
    for attempt in attempts {
        if let Some(reason) = &attempt.environment_reason {
            let line = format!("`{}`: {reason}", attempt.command);
            if !reasons.contains(&line) {
                reasons.push(line);
            }
        }
    }
    (!reasons.is_empty()).then_some(reasons)
}

// ── 2026-09-29 (b1 forensics): does a check reach the change? ───────────────
//
// pylint-4970 landed a wrong fix on `python3 -m pytest tests/test_check_parallel.py`,
// a real test run of a file that never imports `pylint.checkers.similar` — it
// was "genuine" only because the command is a test runner. sphinx-10323's
// worker rewrote `package.json`'s `scripts.test` to run its own regression
// test, and `npm run test` was then recorded `[genuine] [passed]`. sympy-14711
// spent 600 s of a 1800 s wall on a bare `pytest` of the whole library.
//
// Here, after a check is classified genuine:
// - P1: whether it REACHES the change, statically (the test files it names,
//   or the runner would collect, import a changed module or name a changed
//   symbol), and — when it is fast and the tree allows — whether it
//   DISCRIMINATES (it fails with the changed files restored to the baseline,
//   or an earlier run of the same command failed before the worker's last
//   edit);
// - P2: whether the diff changed what it runs (a package script, a Makefile
//   or justfile target, pytest/tox configuration, a shell script it runs, or
//   existing assertions in a test file it names);
// - P3: a bare test command is scoped to the tests that reference the change.

/// Most test files read to judge one check's reach.
const REACH_MAX_FILES: usize = 5_000;
/// Largest file read when looking for a reference.
const REACH_MAX_FILE_BYTES: u64 = 1024 * 1024;
/// Most referencing test files a bare command is scoped to; beyond it the
/// command runs unscoped under the time box.
const SCOPE_MAX_TEST_FILES: usize = 25;
/// A passing check at most this long is re-run with the changed files
/// restored to the baseline to see whether it discriminates.
const DISCRIMINATION_MAX_CHECK_SECS: u64 = 30;
/// Most changed files swapped to the baseline for that run.
const DISCRIMINATION_MAX_FILES: usize = 50;
/// Largest changed file swapped for that run.
const DISCRIMINATION_MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
/// Most checks per verify call given a baseline run.
const DISCRIMINATION_MAX_RUNS: usize = 2;
/// Set to `0`/`false`/`off` to never run a check against the baseline.
pub const DISCRIMINATION_ENV: &str = "PERMAGENT_VERIFY_DISCRIMINATION";
/// Where [`BaselineSwap`] keeps the working-tree copies it must restore,
/// under the worktree's private git dir.
const BASELINE_SWAP_DIR: &str = "permagent-baseline-swap";

/// Verdict a check cut off by its time box reports — neither a pass nor a
/// failure: the check did not finish, so nothing is known about the code.
pub const TIMED_OUT_VERDICT: &str = "timed_out";

/// The language whose references a test file can be searched for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RefLang {
    Python,
    Js,
}

/// How a changed source file is referred to from a test.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ModuleName {
    lang: RefLang,
    /// `pylint.checkers.similar` for Python; `None` for JavaScript.
    dotted: Option<String>,
    /// `similar`, `enums`, `vector` — the module's own name.
    stem: String,
}

/// What this branch changed, as reach analysis needs it.
#[derive(Debug, Clone, Default)]
struct ChangeSet {
    /// Canonical repository root.
    root: PathBuf,
    /// The baseline commit: the branch's fork point, else `HEAD`.
    base: String,
    /// Changed paths, relative to `root` (docs and generated artefacts
    /// excluded).
    files: Vec<String>,
    /// The subset that is not a test file.
    source_files: Vec<String>,
    /// Changed source files that existed at `base` (modified or deleted).
    source_files_at_base: Vec<String>,
    modules: Vec<ModuleName>,
    symbols: Vec<String>,
    /// Every changed source file is Python or JavaScript/TypeScript code
    /// (not `conftest.py`): only then can a check be judged NOT to reach it.
    all_readable: bool,
}

/// Names too generic to count as a reference to the change.
const REACH_SYMBOL_STOPWORDS: &[&str] = &[
    "self", "cls", "this", "init", "main", "run", "close", "get", "set", "new", "update", "setup",
    "teardown", "test", "data", "name", "value", "result", "args", "kwargs", "config", "options",
    "len", "str", "default", "call", "self", "none", "true", "false", "return", "function",
    "const", "class", "def", "async", "await", "export", "import", "from", "let", "var", "type",
    "object", "string", "number", "list", "dict", "error", "item", "items", "key", "keys", "path",
    "file", "index", "node", "text", "line", "lines", "output", "input",
];

/// A definition line: Python `def`/`class`, JS `function`/`class`/arrow
/// `const`, Rust `fn`, Go `func`.
static DEFINITION_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^\s*(?:async\s+)?(?:def|class)\s+([A-Za-z_]\w*)|^\s*(?:export\s+)?(?:default\s+)?(?:async\s+)?function\s*\*?\s*([A-Za-z_$][\w$]*)|^\s*(?:export\s+)?(?:default\s+)?class\s+([A-Za-z_$][\w$]*)|^\s*(?:export\s+)?(?:const|let|var)\s+([A-Za-z_$][\w$]*)\s*=\s*(?:async\s*)?(?:function\b|\([^)]*\)\s*=>|[A-Za-z_$][\w$]*\s*=>)|^\s*(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?fn\s+([A-Za-z_]\w*)|^func\s+(?:\([^)]*\)\s*)?([A-Za-z_]\w*)",
    )
    .unwrap()
});

fn definition_name(line: &str) -> Option<String> {
    let caps = DEFINITION_RE.captures(line)?;
    (1..=6)
        .find_map(|i| caps.get(i))
        .map(|m| m.as_str().to_string())
}

fn is_meaningful_symbol(name: &str) -> bool {
    name.chars().count() >= 3
        && !(name.starts_with("__") && name.ends_with("__"))
        && !REACH_SYMBOL_STOPWORDS.contains(&name.to_ascii_lowercase().as_str())
}

/// A Python test file by pytest's default collection rule.
fn is_python_test_file(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.ends_with(".py") && (name.starts_with("test_") || name.ends_with("_test.py"))
}

const JS_EXTENSIONS: &[&str] = &["js", "mjs", "cjs", "jsx", "ts", "tsx", "mts", "cts"];

fn js_extension(path: &str) -> bool {
    Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| JS_EXTENSIONS.contains(&e))
}

/// A JavaScript/TypeScript test file (`*.test.*`, `*.spec.*`, `__tests__/`).
fn is_js_test_file(path: &str) -> bool {
    if !js_extension(path) {
        return false;
    }
    let name = path.rsplit('/').next().unwrap_or(path);
    name.contains(".test.") || name.contains(".spec.") || path.split('/').any(|s| s == "__tests__")
}

/// A test file of any language this reads, or anything under a `tests/`
/// or `test/` directory.
fn is_test_path(path: &str) -> bool {
    is_python_test_file(path)
        || is_js_test_file(path)
        || path
            .split('/')
            .rev()
            .skip(1)
            .any(|seg| seg == "tests" || seg == "test" || seg == "testing")
}

/// How a changed file is referred to, when it is Python or JS/TS code.
fn module_name_for(path: &str) -> Option<ModuleName> {
    let p = Path::new(path);
    let ext = p.extension().and_then(|e| e.to_str())?;
    if ext == "py" {
        let mut parts: Vec<String> = p
            .with_extension("")
            .components()
            .filter_map(|c| match c {
                Component::Normal(s) => s.to_str().map(str::to_string),
                _ => None,
            })
            .collect();
        if parts.first().is_some_and(|f| f == "src" || f == "lib") {
            parts.remove(0);
        }
        if parts.last().is_some_and(|l| l == "__init__") {
            parts.pop();
        }
        let stem = parts.last()?.clone();
        return Some(ModuleName {
            lang: RefLang::Python,
            dotted: Some(parts.join(".")),
            stem,
        });
    }
    if JS_EXTENSIONS.contains(&ext) {
        let stem = p.file_stem()?.to_str()?.to_string();
        let stem = if stem == "index" {
            p.parent()?.file_name()?.to_str()?.to_string()
        } else {
            stem
        };
        return Some(ModuleName {
            lang: RefLang::Js,
            dotted: None,
            stem,
        });
    }
    None
}

/// Run `git -C root <args>` without taking optional locks.
fn git_text(root: &Path, args: &[&str]) -> Option<String> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["-c", "core.quotePath=false"])
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// A file's bytes at `base`, or `None` when it did not exist there.
fn base_bytes(root: &Path, base: &str, rel: &str) -> Option<Vec<u8>> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["show", &format!("{base}:{rel}")])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    Some(output.stdout)
}

fn base_text(change: &ChangeSet, rel: &str) -> Option<String> {
    base_bytes(&change.root, &change.base, rel).map(|b| String::from_utf8_lossy(&b).into_owned())
}

/// `path` relative to the repository root, `/`-separated.
fn rel_to_root(root: &Path, path: &Path) -> Option<String> {
    let canonical = path.canonicalize().ok()?;
    let rel = canonical.strip_prefix(root).ok()?;
    Some(
        rel.components()
            .filter_map(|c| match c {
                Component::Normal(s) => s.to_str(),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("/"),
    )
}

/// What this branch changed, read from git in `dir`'s repository: every path
/// changed since the fork point (else `HEAD`), committed or not, plus
/// untracked files; with the changed modules and symbols. `None` outside a
/// repository or when nothing changed.
fn change_set(dir: &Path) -> Option<ChangeSet> {
    let root = git_root(dir)?;
    let root = root.canonicalize().unwrap_or(root);
    let base = branch_fork_point(&root)
        .or_else(|| git_stdout(&root, &["rev-parse", "--verify", "--quiet", "HEAD"]))?
        .trim()
        .to_string();
    if base.is_empty() {
        return None;
    }
    let tracked = git_text(&root, &["diff", "--name-only", &base])?;
    let untracked =
        git_text(&root, &["ls-files", "--others", "--exclude-standard"]).unwrap_or_default();
    let mut files: Vec<String> = tracked
        .lines()
        .chain(untracked.lines())
        .map(str::trim)
        .filter(|p| !p.is_empty() && !p.starts_with('"'))
        .filter(|p| !is_documentation_path(p))
        .filter(|p| {
            !crate::agents::platform_extensions::goal_engine::is_review_excluded_artefact_path(p)
        })
        .map(str::to_string)
        .collect();
    files.sort();
    files.dedup();
    if files.is_empty() {
        return None;
    }
    let untracked: std::collections::HashSet<&str> = untracked.lines().map(str::trim).collect();
    let source_files: Vec<String> = files.iter().filter(|f| !is_test_path(f)).cloned().collect();
    let source_files_at_base: Vec<String> = source_files
        .iter()
        .filter(|f| !untracked.contains(f.as_str()))
        .filter(|f| git_text(&root, &["cat-file", "-e", &format!("{base}:{f}")]).is_some())
        .cloned()
        .collect();
    let mut modules = Vec::new();
    let mut all_readable = !source_files.is_empty();
    for file in &source_files {
        let is_conftest = file.rsplit('/').next() == Some("conftest.py");
        match module_name_for(file) {
            Some(module) if !is_conftest => {
                if !modules.contains(&module) {
                    modules.push(module);
                }
            }
            _ => all_readable = false,
        }
    }
    let mut symbols: Vec<String> = Vec::new();
    let mut add_symbol = |name: String| {
        if is_meaningful_symbol(&name) && !symbols.contains(&name) {
            symbols.push(name);
        }
    };
    let tracked_sources: Vec<&str> = source_files
        .iter()
        .filter(|f| !untracked.contains(f.as_str()))
        .map(String::as_str)
        .collect();
    if !tracked_sources.is_empty() {
        let mut args = vec!["diff", "-U0", base.as_str(), "--"];
        args.extend(tracked_sources.iter().copied());
        for line in git_text(&root, &args).unwrap_or_default().lines() {
            if let Some(rest) = line.strip_prefix("@@") {
                if let Some((_, context)) = rest.split_once("@@") {
                    if let Some(name) = definition_name(context.trim_start()) {
                        add_symbol(name);
                    }
                }
            } else if (line.starts_with('+') && !line.starts_with("+++"))
                || (line.starts_with('-') && !line.starts_with("---"))
            {
                if let Some(name) = definition_name(line.get(1..).unwrap_or("")) {
                    add_symbol(name);
                }
            }
        }
    }
    for file in source_files
        .iter()
        .filter(|f| untracked.contains(f.as_str()))
    {
        if let Some(text) = read_bounded(&root.join(file)) {
            for line in text.lines() {
                if let Some(name) = definition_name(line) {
                    add_symbol(name);
                }
            }
        }
    }
    Some(ChangeSet {
        root,
        base,
        files,
        source_files,
        source_files_at_base,
        modules,
        symbols,
        all_readable,
    })
}

fn read_bounded(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > REACH_MAX_FILE_BYTES {
        return None;
    }
    std::fs::read(path)
        .ok()
        .map(|b| String::from_utf8_lossy(&b).into_owned())
}

/// Every symbol as one `\b(?:a|b)\b` pattern.
fn symbols_regex(symbols: &[String]) -> Option<Regex> {
    if symbols.is_empty() {
        return None;
    }
    let alternation = symbols
        .iter()
        .map(|s| regex::escape(s))
        .collect::<Vec<_>>()
        .join("|");
    Regex::new(&format!(r"\b(?:{alternation})\b")).ok()
}

/// Quoted string literals in one line (the module paths `require`/`import`
/// name).
static QUOTED_LITERAL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"['"`]([^'"`]+)['"`]"#).unwrap());

/// What in `text` references the change, if anything: an import of a
/// changed module (by dotted name or by an import line naming its stem), or
/// a changed symbol's name.
fn text_references_change(
    text: &str,
    change: &ChangeSet,
    symbols: Option<&Regex>,
) -> Option<String> {
    for module in &change.modules {
        if let Some(dotted) = module.dotted.as_deref().filter(|d| d.contains('.')) {
            if text.contains(dotted) || text.contains(&dotted.replace('.', "/")) {
                return Some(format!("names `{dotted}`"));
            }
        }
    }
    for line in text.lines() {
        let trimmed = line.trim_start();
        let python_import = trimmed.starts_with("import ") || trimmed.starts_with("from ");
        let js_import = trimmed.contains("require(")
            || trimmed.starts_with("import ")
            || trimmed.contains("import(")
            || trimmed.contains(" from '")
            || trimmed.contains(" from \"");
        if !python_import && !js_import {
            continue;
        }
        for module in &change.modules {
            match module.lang {
                RefLang::Python if python_import => {
                    if trimmed
                        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
                        .any(|word| word == module.stem)
                    {
                        return Some(format!("imports `{}`", module.stem));
                    }
                }
                RefLang::Js if js_import => {
                    for caps in QUOTED_LITERAL_RE.captures_iter(trimmed) {
                        let literal = &caps[1];
                        let last = literal.rsplit('/').next().unwrap_or(literal);
                        let last = last.split('.').next().unwrap_or(last);
                        let parent_is_stem = literal.ends_with(&format!("{}/index", module.stem))
                            || literal.ends_with(&format!("/{}", module.stem));
                        if last == module.stem || parent_is_stem {
                            return Some(format!("imports `{literal}`"));
                        }
                    }
                }
                _ => {}
            }
        }
    }
    if let Some(found) = symbols.and_then(|re| re.find(text)) {
        return Some(format!("names `{}`", found.as_str()));
    }
    None
}

/// One program invocation a check runs, after launchers, `sh -c`, heredocs,
/// `python -m` and package scripts are unwrapped.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Invocation {
    program: String,
    args: Vec<String>,
}

/// Where a check's behaviour is defined, for [`definition_change`].
#[derive(Debug, Clone, PartialEq, Eq)]
enum DefinitionSource {
    /// `package.json` `scripts.<name>` in this directory.
    PackageScript { dir: PathBuf, name: String },
    /// A Makefile (or justfile) target in this directory.
    MakeTarget {
        dir: PathBuf,
        target: String,
        just: bool,
    },
    /// pytest's configuration in this directory.
    PytestConfig { dir: PathBuf },
    /// tox's configuration in this directory.
    ToxConfig { dir: PathBuf },
    /// A shell script the check runs.
    ShellScript(PathBuf),
    /// A test file the check names.
    TestFile(PathBuf),
}

/// Every invocation `check` runs, and where its definition lives.
fn check_invocations(check: &Check, dir: &Path) -> (Vec<Invocation>, Vec<DefinitionSource>) {
    let mut invocations = Vec::new();
    let mut sources = Vec::new();
    match &check.exec {
        Exec::Direct { program, args } => {
            let words: Vec<String> = std::iter::once(program.clone())
                .chain(args.iter().cloned())
                .collect();
            collect_invocations(words, None, dir, 0, &mut invocations, &mut sources);
        }
        Exec::Shell(command) | Exec::Probe(ProbeKind::CommandExitsZero(command)) => {
            command_invocations(command, dir, 0, &mut invocations, &mut sources);
        }
        Exec::Markdown { .. } | Exec::Probe(_) => {}
    }
    (invocations, sources)
}

fn command_invocations(
    command: &str,
    dir: &Path,
    depth: usize,
    invocations: &mut Vec<Invocation>,
    sources: &mut Vec<DefinitionSource>,
) {
    if depth > MAX_CLASSIFY_DEPTH {
        return;
    }
    let (stripped, bodies) = extract_heredocs(command);
    for segment in split_shell_segments(&stripped) {
        for piece in split_pipeline(&segment.text) {
            let text = piece
                .trim()
                .trim_start_matches(['(', '{'])
                .trim_end_matches([')', '}'])
                .trim();
            if text.is_empty() {
                continue;
            }
            let (words, stdin) =
                take_heredoc_placeholder(strip_redirections(shell_words(text)), &bodies);
            collect_invocations(words, stdin, dir, depth, invocations, sources);
        }
    }
}

/// pytest options that take a separate value (never a test path).
const PYTEST_VALUE_OPTIONS: &[&str] = &[
    "-k",
    "-m",
    "-p",
    "-c",
    "-o",
    "-n",
    "-W",
    "-r",
    "--rootdir",
    "--deselect",
    "--ignore",
    "--ignore-glob",
    "--maxfail",
    "--tb",
    "--junitxml",
    "--junit-xml",
    "--cov",
    "--cov-report",
    "--durations",
    "--confcutdir",
    "--basetemp",
    "--log-level",
    "--color",
    "--import-mode",
    "--capture",
    "--override-ini",
    "--timeout",
    "--dist",
    "--numprocesses",
];

/// The positional (non-option) arguments of a test runner invocation.
fn runner_positionals(args: &[String], value_options: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "--" {
            out.extend(args[i + 1..].iter().cloned());
            break;
        }
        if arg.starts_with('-') {
            i += if value_options.contains(&arg) { 2 } else { 1 };
            continue;
        }
        out.push(arg.to_string());
        i += 1;
    }
    out
}

fn collect_invocations(
    words: Vec<String>,
    stdin: Option<String>,
    dir: &Path,
    depth: usize,
    invocations: &mut Vec<Invocation>,
    sources: &mut Vec<DefinitionSource>,
) {
    let mut words = words;
    for _ in 0..8 {
        while words.first().is_some_and(|w| is_shell_assignment(w)) {
            words.remove(0);
        }
        match strip_wrapper(&words) {
            Some(rest) => words = rest,
            None => break,
        }
    }
    let Some(first) = words.first().cloned() else {
        return;
    };
    if !first.contains('/') && NEUTRAL_PROGRAMS.contains(&first.as_str()) {
        return;
    }
    let mut program = program_base(&first);
    let mut args: Vec<String> = words[1..].to_vec();
    let stdin = stdin.filter(|s| !s.trim().is_empty());

    if SHELLS.contains(&program.as_str()) {
        if let Some(script) = shell_c_script(&args) {
            command_invocations(&script, dir, depth + 1, invocations, sources);
            return;
        }
        if let Some(script) = &stdin {
            if args
                .iter()
                .all(|a| a == "-" || (a.starts_with('-') && a != "-n"))
            {
                command_invocations(script, dir, depth + 1, invocations, sources);
                return;
            }
        }
        if let Some(script) = args.iter().find(|a| !a.starts_with('-')) {
            sources.push(DefinitionSource::ShellScript(dir.join(script)));
        }
    } else if first.contains('/') && first.ends_with(".sh") {
        sources.push(DefinitionSource::ShellScript(dir.join(&first)));
    }

    if is_python_interpreter(&program) {
        let rest = skip_python_options(&args).to_vec();
        if rest.len() >= 2 && rest[0] == "-m" {
            program = rest[1].to_lowercase();
            args = rest[2..].to_vec();
        } else {
            program = "python".to_string();
            args = rest;
            if let Some(script) = &stdin {
                if args.is_empty() || args[0] == "-" {
                    args = vec!["-c".to_string(), script.clone()];
                }
            }
        }
    }
    if program == "node" {
        if let Some(script) = &stdin {
            if args.is_empty() || args[0] == "-" {
                args = vec!["-e".to_string(), script.clone()];
            }
        }
    }
    if program == "coverage" && args.first().map(String::as_str) == Some("run") {
        let mut i = 1;
        while i < args.len() && args[i].starts_with('-') && args[i] != "-m" {
            i += if COVERAGE_VALUE_OPTIONS.contains(&args[i].as_str()) {
                2
            } else {
                1
            };
        }
        let rewritten: Vec<String> = std::iter::once("python".to_string())
            .chain(args.iter().skip(i).cloned())
            .collect();
        if depth < MAX_CLASSIFY_DEPTH {
            collect_invocations(rewritten, None, dir, depth + 1, invocations, sources);
        }
        return;
    }
    if NODE_PACKAGE_MANAGERS.contains(&program.as_str()) {
        let positionals: Vec<&String> = args.iter().filter(|a| !a.starts_with('-')).collect();
        let script = match positionals.first().map(|s| s.as_str()) {
            Some("test" | "t" | "tst") => Some("test".to_string()),
            Some("run" | "run-script") => positionals.get(1).map(|s| s.to_string()),
            Some(other) if program != "npm" && !other.contains('.') => Some(other.to_string()),
            _ => None,
        };
        if let Some(name) = script {
            sources.push(DefinitionSource::PackageScript {
                dir: dir.to_path_buf(),
                name: name.clone(),
            });
            if let Some(body) = read_package_scripts(dir).get(&name) {
                if depth < MAX_CLASSIFY_DEPTH {
                    command_invocations(body, dir, depth + 1, invocations, sources);
                }
            }
        }
        return;
    }
    if matches!(program.as_str(), "make" | "just") {
        if let Some(target) = args
            .iter()
            .find(|a| !a.starts_with('-') && !a.contains('='))
        {
            sources.push(DefinitionSource::MakeTarget {
                dir: dir.to_path_buf(),
                target: target.clone(),
                just: program == "just",
            });
        }
    }
    if matches!(program.as_str(), "pytest" | "py.test") {
        sources.push(DefinitionSource::PytestConfig {
            dir: dir.to_path_buf(),
        });
        for positional in runner_positionals(&args, PYTEST_VALUE_OPTIONS) {
            let path = dir.join(positional.split("::").next().unwrap_or(&positional));
            if path.is_file() {
                sources.push(DefinitionSource::TestFile(path));
            }
        }
    }
    if matches!(program.as_str(), "tox" | "nox") {
        sources.push(DefinitionSource::ToxConfig {
            dir: dir.to_path_buf(),
        });
    }
    if matches!(program.as_str(), "jest" | "vitest" | "mocha") {
        for positional in runner_positionals(&args, &["-c", "--config", "-t", "--testNamePattern"])
        {
            let path = dir.join(&positional);
            if path.is_file() {
                sources.push(DefinitionSource::TestFile(path));
            }
        }
    }
    invocations.push(Invocation { program, args });
}

/// What one invocation runs, for reach analysis.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ReachTarget {
    /// Test files it names (a named directory expanded), or `collected` —
    /// the runner's own default collection under the directory.
    Tests {
        files: Vec<PathBuf>,
        collected: bool,
    },
    /// Inline code (`python -c`, a heredoc, `node -e`).
    Code(String),
    /// A script file it runs.
    Script(PathBuf),
    /// Nothing this can read.
    Unknown(String),
}

/// Test files tracked or untracked (not ignored) under `dir`, filtered by
/// `keep`. `None` past [`REACH_MAX_FILES`].
fn test_files_under(dir: &Path, keep: fn(&str) -> bool) -> Option<Vec<PathBuf>> {
    let listing = git_text(
        dir,
        &["ls-files", "--cached", "--others", "--exclude-standard"],
    )?;
    let mut files = Vec::new();
    for rel in listing.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if keep(rel) {
            files.push(dir.join(rel));
            if files.len() > REACH_MAX_FILES {
                return None;
            }
        }
    }
    Some(files)
}

fn named_or_collected(dir: &Path, positionals: &[String], keep: fn(&str) -> bool) -> ReachTarget {
    if positionals.is_empty() {
        return match test_files_under(dir, keep) {
            Some(files) => ReachTarget::Tests {
                files,
                collected: true,
            },
            None => ReachTarget::Unknown("too many test files to read".to_string()),
        };
    }
    let mut files = Vec::new();
    for positional in positionals {
        let path = dir.join(positional.split("::").next().unwrap_or(positional));
        if path.is_file() {
            files.push(path);
        } else if path.is_dir() {
            match test_files_under(&path, keep) {
                Some(found) => files.extend(found),
                None => return ReachTarget::Unknown("too many test files to read".to_string()),
            }
        }
    }
    if files.is_empty() {
        return ReachTarget::Unknown("the test paths it names do not exist here".to_string());
    }
    ReachTarget::Tests {
        files,
        collected: false,
    }
}

/// Whether the project's pytest configuration in `dir` sets its own test
/// file pattern (`python_files`), so pytest's default collection rule
/// ([`is_python_test_file`]) may not be the one that applies.
fn pytest_collects_custom_files(dir: &Path) -> bool {
    ["pytest.ini", "tox.ini", "setup.cfg", "pyproject.toml"]
        .iter()
        .filter_map(|name| read_bounded(&dir.join(name)))
        .any(|text| text.contains("python_files"))
}

fn is_python_test_module_file(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.ends_with(".py") && name.starts_with("test")
}

fn is_any_js_file(path: &str) -> bool {
    js_extension(path)
}

/// What `invocation` runs, or `None` for a program that never runs the code
/// (an installer, a linter) and so says nothing about reach.
fn reach_target(invocation: &Invocation, dir: &Path) -> Option<ReachTarget> {
    let program = invocation.program.as_str();
    let args = &invocation.args;
    let smoke_only_program = COMMAND_RULE_TABLES.iter().any(|table| {
        table.iter().any(|rule| {
            rule.programs.contains(&program)
                && rule.class == CheckClass::Smoke
                && matches!(rule.args, ArgPattern::Any)
        })
    });
    if smoke_only_program && !runs_from_own_source_tree(dir, program) {
        return None;
    }
    if runs_from_own_source_tree(dir, program) {
        return Some(ReachTarget::Unknown(format!(
            "`{program}` runs from this repository's own source tree"
        )));
    }
    Some(match program {
        "pytest" | "py.test" | "nose2" | "nosetests" => {
            let positionals = runner_positionals(args, PYTEST_VALUE_OPTIONS);
            let names_only_files = !positionals.is_empty()
                && positionals
                    .iter()
                    .all(|p| dir.join(p.split("::").next().unwrap_or(p)).is_file());
            // A collection this reads with pytest's default file pattern
            // could miss the project's own (`python_files = …`): never "no".
            if !names_only_files && pytest_collects_custom_files(dir) {
                ReachTarget::Unknown(
                    "the project sets its own pytest `python_files` pattern".to_string(),
                )
            } else {
                named_or_collected(dir, &positionals, is_python_test_file)
            }
        }
        "unittest" => {
            let positionals = runner_positionals(args, &["-k", "-s", "-p", "-t"]);
            if positionals.is_empty() || positionals[0] == "discover" {
                let start = args
                    .iter()
                    .position(|a| a == "-s")
                    .and_then(|i| args.get(i + 1))
                    .map(|s| dir.join(s))
                    .unwrap_or_else(|| dir.to_path_buf());
                match test_files_under(&start, is_python_test_module_file) {
                    Some(files) => ReachTarget::Tests {
                        files,
                        collected: true,
                    },
                    None => ReachTarget::Unknown("too many test files to read".to_string()),
                }
            } else {
                let mut files = Vec::new();
                for positional in &positionals {
                    if positional.ends_with(".py") || positional.contains('/') {
                        let path = dir.join(positional);
                        if path.is_file() {
                            files.push(path);
                        }
                        continue;
                    }
                    let parts: Vec<&str> = positional.split('.').collect();
                    for len in (1..=parts.len()).rev() {
                        let candidate = dir.join(format!("{}.py", parts[..len].join("/")));
                        if candidate.is_file() {
                            files.push(candidate);
                            break;
                        }
                    }
                }
                if files.is_empty() {
                    ReachTarget::Unknown("the test modules it names were not found".to_string())
                } else {
                    ReachTarget::Tests {
                        files,
                        collected: false,
                    }
                }
            }
        }
        "jest" | "vitest" => {
            let positionals: Vec<String> =
                runner_positionals(args, &["-c", "--config", "-t", "--testNamePattern"])
                    .into_iter()
                    .filter(|p| !matches!(p.as_str(), "run" | "watch" | "related"))
                    .collect();
            named_or_collected(dir, &positionals, is_js_test_file)
        }
        "mocha" => {
            let positionals = runner_positionals(args, &["-g", "--grep", "--config", "-r"]);
            if positionals.is_empty() {
                match test_files_under(&dir.join("test"), is_any_js_file) {
                    Some(files) if !files.is_empty() => ReachTarget::Tests {
                        files,
                        collected: true,
                    },
                    _ => ReachTarget::Unknown("mocha's default test directory is empty".into()),
                }
            } else {
                named_or_collected(dir, &positionals, is_any_js_file)
            }
        }
        "python" => match args.first().map(String::as_str) {
            Some("-c") => ReachTarget::Code(args.get(1).cloned().unwrap_or_default()),
            Some(script) if !script.starts_with('-') => ReachTarget::Script(dir.join(script)),
            _ => ReachTarget::Unknown("Python without a script".to_string()),
        },
        "node" => match args.first().map(String::as_str) {
            Some("-e" | "--eval" | "-p" | "--print") => {
                ReachTarget::Code(args.get(1).cloned().unwrap_or_default())
            }
            Some("--test") => {
                named_or_collected(dir, &runner_positionals(&args[1..], &[]), is_js_test_file)
            }
            Some(script) if !script.starts_with('-') => ReachTarget::Script(dir.join(script)),
            _ => ReachTarget::Unknown("node without a script".to_string()),
        },
        other => ReachTarget::Unknown(format!("`{other}` is not a runner whose tests this reads")),
    })
}

/// Pure-ish: `(verdict, detail)` for whether `check` reaches `change`.
fn evaluate_reach(check: &Check, dir: &Path, change: &ChangeSet) -> (ReachesChange, String) {
    if change.source_files.is_empty() {
        return (
            ReachesChange::Unknown,
            "the change touches only test files".to_string(),
        );
    }
    let symbols = symbols_regex(&change.symbols);
    let (invocations, _) = check_invocations(check, dir);
    let mut verdicts: Vec<(ReachesChange, String)> = Vec::new();
    for invocation in &invocations {
        let Some(target) = reach_target(invocation, dir) else {
            continue;
        };
        verdicts.push(match target {
            ReachTarget::Tests { files, collected } => {
                let mut found: Option<String> = None;
                for file in &files {
                    let rel = rel_to_root(&change.root, file).unwrap_or_default();
                    if change.files.contains(&rel) {
                        found = Some(format!("it runs `{rel}`, which this change edits"));
                        break;
                    }
                    if let Some(text) = read_bounded(file) {
                        if let Some(what) = text_references_change(&text, change, symbols.as_ref())
                        {
                            found = Some(format!("`{rel}` {what}"));
                            break;
                        }
                    }
                }
                match found {
                    Some(why) => (ReachesChange::Yes, why),
                    None if !change.all_readable => (
                        ReachesChange::Unknown,
                        "the change touches files whose references this cannot read".to_string(),
                    ),
                    None => (
                        ReachesChange::No,
                        format!(
                            "{} {} test file(s){} and none imports {} or names {}",
                            if collected {
                                "the runner would collect"
                            } else {
                                "it runs"
                            },
                            files.len(),
                            if !collected && files.len() <= 3 {
                                format!(
                                    " ({})",
                                    files
                                        .iter()
                                        .map(|f| format!(
                                            "`{}`",
                                            rel_to_root(&change.root, f).unwrap_or_default()
                                        ))
                                        .collect::<Vec<_>>()
                                        .join(", ")
                                )
                            } else {
                                String::new()
                            },
                            describe_modules(&change.modules),
                            describe_symbols(&change.symbols),
                        ),
                    ),
                }
            }
            ReachTarget::Code(code) => match text_references_change(&code, change, symbols.as_ref())
            {
                Some(what) => (ReachesChange::Yes, format!("its inline code {what}")),
                None => (
                    ReachesChange::Unknown,
                    "its inline code names no changed module or symbol (it may reach the change \
                     through a subprocess)"
                        .to_string(),
                ),
            },
            ReachTarget::Script(path) => {
                let rel =
                    rel_to_root(&change.root, &path).unwrap_or_else(|| path.display().to_string());
                match read_bounded(&path)
                    .and_then(|text| text_references_change(&text, change, symbols.as_ref()))
                {
                    Some(what) => (ReachesChange::Yes, format!("`{rel}` {what}")),
                    None => (
                        ReachesChange::Unknown,
                        format!(
                            "`{rel}` names no changed module or symbol (it may reach the change \
                             through a subprocess)"
                        ),
                    ),
                }
            }
            ReachTarget::Unknown(why) => (ReachesChange::Unknown, why),
        });
    }
    if let Some(yes) = verdicts.iter().find(|(v, _)| *v == ReachesChange::Yes) {
        return yes.clone();
    }
    if let Some(unknown) = verdicts.iter().find(|(v, _)| *v == ReachesChange::Unknown) {
        return unknown.clone();
    }
    verdicts.into_iter().next().unwrap_or((
        ReachesChange::Unknown,
        "no runner this can read".to_string(),
    ))
}

fn describe_modules(modules: &[ModuleName]) -> String {
    let names: Vec<String> = modules
        .iter()
        .take(4)
        .map(|m| format!("`{}`", m.dotted.clone().unwrap_or_else(|| m.stem.clone())))
        .collect();
    if names.is_empty() {
        "a changed module".to_string()
    } else {
        names.join(", ")
    }
}

fn describe_symbols(symbols: &[String]) -> String {
    let names: Vec<String> = symbols.iter().take(6).map(|s| format!("`{s}`")).collect();
    if names.is_empty() {
        "a changed symbol".to_string()
    } else {
        names.join(", ")
    }
}

// ── P3: a bare test command is scoped to the tests that reference the change ─

/// A bare Python test runner: `pytest`, `py.test`, `python -m pytest`, with
/// only flags that take no value. The words of its prefix when it is one.
fn bare_pytest_prefix(words: &[String]) -> Option<usize> {
    let first = program_base(words.first()?);
    let runner_len = if first == "pytest" || first == "py.test" {
        1
    } else if is_python_interpreter(&first)
        && words.get(1).map(String::as_str) == Some("-m")
        && words.get(2).is_some_and(|m| m == "pytest")
    {
        3
    } else {
        return None;
    };
    let rest = &words[runner_len..];
    let bare = rest.iter().all(|a| {
        a.starts_with('-') && !PYTEST_VALUE_OPTIONS.contains(&a.as_str()) && !a.contains('=')
    });
    bare.then_some(words.len())
}

/// `go test ./...` with nothing else.
fn is_bare_go_test(words: &[String]) -> bool {
    words.len() == 3
        && program_base(&words[0]) == "go"
        && words[1] == "test"
        && (words[2] == "./..." || words[2] == "...")
}

/// P3: a bare `pytest`/`go test ./...` check scoped to the tests that
/// reference the change, with a note saying how; `None` when the check is
/// not bare. A bare check no referencing test was found for comes back as
/// itself with a note that it runs unscoped under the time box.
fn scope_bare_check(check: &Check, dir: &Path, change: &ChangeSet) -> Option<(Check, String)> {
    let (words, original): (Vec<String>, String) = match &check.exec {
        Exec::Direct { program, args } => (
            std::iter::once(program.clone())
                .chain(args.iter().cloned())
                .collect(),
            check.label.clone(),
        ),
        Exec::Shell(command) | Exec::Probe(ProbeKind::CommandExitsZero(command)) => {
            if split_shell_segments(command).len() != 1 || command.contains('|') {
                return None;
            }
            let mut words = strip_redirections(shell_words(command));
            while words.first().is_some_and(|w| is_shell_assignment(w)) {
                words.remove(0);
            }
            (words, command.trim().to_string())
        }
        _ => return None,
    };
    let scoped_args: Vec<String> = if bare_pytest_prefix(&words).is_some() {
        let symbols = symbols_regex(&change.symbols);
        let collected = test_files_under(dir, is_python_test_file)?;
        let mut referencing: Vec<String> = Vec::new();
        for file in &collected {
            let rel_to_dir = file
                .strip_prefix(dir)
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|_| file.display().to_string());
            let rel = rel_to_root(&change.root, file).unwrap_or_default();
            let edited = change.files.contains(&rel);
            let references = edited
                || read_bounded(file)
                    .and_then(|text| text_references_change(&text, change, symbols.as_ref()))
                    .is_some();
            if references {
                referencing.push(rel_to_dir);
                if referencing.len() > SCOPE_MAX_TEST_FILES {
                    break;
                }
            }
        }
        if referencing.is_empty() || referencing.len() > SCOPE_MAX_TEST_FILES {
            let why = if referencing.is_empty() {
                "no test file references the changed modules or symbols".to_string()
            } else {
                format!("more than {SCOPE_MAX_TEST_FILES} test files reference the change")
            };
            return Some((
                check.clone(),
                format!("unscoped `{original}`: {why}; it runs under the time box"),
            ));
        }
        referencing
    } else if is_bare_go_test(&words) {
        let mut packages: Vec<String> = Vec::new();
        for file in &change.source_files {
            if !file.ends_with(".go") {
                return Some((
                    check.clone(),
                    format!("unscoped `{original}`: the change is not Go-only; it runs under the time box"),
                ));
            }
            let abs = change.root.join(file);
            let Some(parent) = abs.parent() else { continue };
            let Ok(rel) = parent.strip_prefix(dir) else {
                continue;
            };
            let rel = rel.to_string_lossy();
            let package = if rel.is_empty() {
                ".".to_string()
            } else {
                format!("./{rel}")
            };
            if !packages.contains(&package) {
                packages.push(package);
            }
        }
        if packages.is_empty() {
            return None;
        }
        let mut scoped = check.clone();
        let label = format!("go test {}", packages.join(" "));
        scoped.exec = match &check.exec {
            Exec::Direct { program, .. } => Exec::Direct {
                program: program.clone(),
                args: std::iter::once("test".to_string())
                    .chain(packages.iter().cloned())
                    .collect(),
            },
            Exec::Probe(_) => Exec::Probe(ProbeKind::CommandExitsZero(label.clone())),
            _ => Exec::Shell(label.clone()),
        };
        if !matches!(check.exec, Exec::Probe(_)) {
            scoped.label = label.clone();
        }
        return Some((
            scoped,
            format!(
                "scoped from `{original}` to the changed package(s): {}",
                packages.join(" ")
            ),
        ));
    } else {
        return None;
    };
    let mut scoped = check.clone();
    match &check.exec {
        Exec::Direct { program, args } => {
            let mut new_args = args.clone();
            new_args.extend(scoped_args.iter().cloned());
            scoped = Check {
                is_smoke: check.is_smoke,
                ..Check::direct_owned(program, new_args)
            };
        }
        Exec::Shell(command) => {
            let quoted: Vec<String> = scoped_args.iter().map(|p| shell_single_quote(p)).collect();
            let new_command = format!("{} {}", command.trim(), quoted.join(" "));
            scoped.exec = Exec::Shell(new_command.clone());
            scoped.label = new_command;
        }
        Exec::Probe(ProbeKind::CommandExitsZero(command)) => {
            let quoted: Vec<String> = scoped_args.iter().map(|p| shell_single_quote(p)).collect();
            scoped.exec = Exec::Probe(ProbeKind::CommandExitsZero(format!(
                "{} {}",
                command.trim(),
                quoted.join(" ")
            )));
        }
        _ => return None,
    }
    Some((
        scoped,
        format!(
            "scoped from `{original}` to the {} test file(s) that reference the change: {}",
            scoped_args.len(),
            scoped_args.join(", ")
        ),
    ))
}

// ── P2: a check cannot be satisfied by editing the check ────────────────────

/// Existing assertions in a test file: removing or rewriting one changes
/// what the test proves.
static ASSERTION_LINE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"\bassert\b|self\.assert\w*\s*\(|\bassert\w*\s*\(|\bexpect\s*\(|pytest\.raises|assertRaises|\.should\b|\bassert_eq!|\bassert!|\bt\.(?:equal|deepEqual|strictEqual|is|ok|true|false|throws)\s*\(",
    )
    .unwrap()
});

/// A marker that turns an existing test off.
static SKIP_MARKER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"@pytest\.mark\.(?:skip|xfail)|pytest\.(?:skip|xfail)\s*\(|@unittest\.(?:skip|expectedFailure)|\b(?:it|test|describe)\.(?:skip|todo)\s*\(|\bx(?:it|describe|test)\s*\(|#\[ignore\]",
    )
    .unwrap()
});

/// The name after a definition keyword: `def test_x(`, `async def`, `class`, `fn`.
static TEST_OWNER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*(?:async\s+def|def|class|fn)\s+(\w+)").unwrap());
/// A quoted title, as in `it.skip("does x", ...)`.
static QUOTED_TITLE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"["'`]([^"'`]+)["'`]"#).unwrap());
/// A titled test-block call (`it(`, `test.skip(`, `xdescribe(`).
static TITLED_BLOCK_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(?:x?it|x?test|x?describe)\b\s*[.(]").unwrap());
/// An unquoted titled block opener without a marker (`it(`, `test(`, `describe(`).
static PLAIN_TITLED_BLOCK_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(?:it|test|describe)\s*\(").unwrap());

/// A line that may sit between a decorator and the definition it decorates.
fn is_decorator_gap(trimmed: &str) -> bool {
    trimmed.is_empty()
        || trimmed.starts_with('@')
        || trimmed.starts_with("#[")
        || trimmed.starts_with('#')
        || trimmed.starts_with("//")
}

/// The test a skip marker at `lines[idx]` turns off: `(name, is_title)`.
/// A decorator or attribute names the next definition; a titled block
/// (`it.skip("x"`) names its title; a call in a body names the definition
/// above it.
fn skip_marker_owner(lines: &[&str], idx: usize) -> Option<(String, bool)> {
    let trimmed = lines[idx].trim();
    if trimmed.starts_with('@') || trimmed.starts_with("#[") {
        for line in &lines[idx + 1..] {
            if let Some(c) = TEST_OWNER_RE.captures(line) {
                return Some((c[1].to_string(), false));
            }
            if !is_decorator_gap(line.trim()) {
                break;
            }
        }
        return None;
    }
    if TITLED_BLOCK_RE.is_match(trimmed) {
        if let Some(c) = QUOTED_TITLE_RE.captures(trimmed) {
            return Some((c[1].to_string(), true));
        }
    }
    lines[..idx]
        .iter()
        .rev()
        .find_map(|l| TEST_OWNER_RE.captures(l).map(|c| (c[1].to_string(), false)))
}

/// Whether the baseline holds the test `name` with no skip marker on it.
fn existed_unmarked_at_base(old: &str, name: &str, is_title: bool) -> bool {
    let lines: Vec<&str> = old.lines().collect();
    if is_title {
        return lines.iter().any(|l| {
            l.contains(name) && PLAIN_TITLED_BLOCK_RE.is_match(l) && !SKIP_MARKER_RE.is_match(l)
        });
    }
    lines.iter().enumerate().any(|(i, l)| {
        TEST_OWNER_RE.captures(l).is_some_and(|c| &c[1] == name)
            && !lines[..i]
                .iter()
                .rev()
                .take_while(|g| is_decorator_gap(g.trim()))
                .any(|g| SKIP_MARKER_RE.is_match(g))
    })
}

/// AB2 (b5 sphinx forensics): an added skip/xfail marker turned "an existing
/// test off" only when it decorates a test the baseline holds WITHOUT that
/// marker. `@pytest.mark.xfail` on a test the attempt itself added is part of
/// the new test, not a weakened check (it once produced a false
/// `salvage_verify_failed`). When the owner cannot be found the marker counts,
/// as before.
fn skip_turns_off_existing(old: &str, new: &str, line: &str) -> bool {
    let lines: Vec<&str> = new.lines().collect();
    let positions: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| l.trim_end() == line)
        .map(|(i, _)| i)
        .collect();
    if positions.is_empty() {
        return true;
    }
    positions
        .into_iter()
        .any(|idx| match skip_marker_owner(&lines, idx) {
            Some((name, is_title)) => existed_unmarked_at_base(old, &name, is_title),
            None => true,
        })
}

fn one_line(text: &str) -> String {
    shown_command(text.trim())
}

/// The recipe of `target` in a Makefile (tab-indented lines) or justfile
/// (indented lines) text, header included; `None` when it has none.
fn recipe_block(text: &str, target: &str) -> Option<String> {
    let mut lines = text.lines();
    let mut block: Vec<&str> = Vec::new();
    while let Some(line) = lines.next() {
        let header = line
            .split_once(':')
            .map(|(name, _)| name.trim())
            .is_some_and(|name| name.split_whitespace().any(|t| t == target))
            && !line.starts_with(|c: char| c.is_whitespace())
            && !line.contains(":=");
        if header {
            block.push(line);
            for body in lines.by_ref() {
                if body.starts_with('\t') || body.starts_with("    ") || body.starts_with("  ") {
                    block.push(body);
                } else if body.trim().is_empty() {
                    continue;
                } else {
                    break;
                }
            }
            return Some(block.join("\n"));
        }
    }
    None
}

/// The body of an INI section (`[tool:pytest]`) or a TOML table
/// (`[tool.pytest.ini_options]`), header excluded.
fn config_section(text: &str, header: &str) -> Option<String> {
    let mut in_section = false;
    let mut body: Vec<&str> = Vec::new();
    let mut found = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_section = trimmed == header;
            found |= in_section;
            continue;
        }
        if in_section {
            body.push(line);
        }
    }
    found.then(|| body.join("\n").trim().to_string())
}

/// Lines only in `old` and lines only in `new` (multiset difference).
fn line_changes(old: &str, new: &str) -> (Vec<String>, Vec<String>) {
    let mut remaining: HashMap<&str, usize> = HashMap::new();
    for line in new.lines().map(str::trim_end) {
        *remaining.entry(line).or_default() += 1;
    }
    let mut removed = Vec::new();
    for line in old.lines().map(str::trim_end) {
        match remaining.get_mut(line) {
            Some(n) if *n > 0 => *n -= 1,
            _ => removed.push(line.to_string()),
        }
    }
    let mut kept: HashMap<&str, usize> = HashMap::new();
    for line in old.lines().map(str::trim_end) {
        *kept.entry(line).or_default() += 1;
    }
    let mut added = Vec::new();
    for line in new.lines().map(str::trim_end) {
        match kept.get_mut(line) {
            Some(n) if *n > 0 => *n -= 1,
            _ => added.push(line.to_string()),
        }
    }
    (removed, added)
}

fn describe_text_change(old: &str, new: &str) -> String {
    let (removed, added) = line_changes(old, new);
    let first_removed = removed.iter().find(|l| !l.trim().is_empty());
    let first_added = added.iter().find(|l| !l.trim().is_empty());
    match (first_removed, first_added) {
        (Some(r), Some(a)) => format!("`{}` → `{}`", one_line(r), one_line(a)),
        (Some(r), None) => format!("`{}` removed", one_line(r)),
        (None, Some(a)) => format!("`{}` added", one_line(a)),
        (None, None) => "whitespace only".to_string(),
    }
}

/// P2: what the diff changed about the definition of what `check` runs,
/// old → new; `None` when nothing it runs was redefined. Adding new test
/// files or new test cases never counts; changing or removing existing
/// assertions in a test file the check names, or turning a test off, does.
fn definition_change(check: &Check, dir: &Path, change: &ChangeSet) -> Option<String> {
    let (_, sources) = check_invocations(check, dir);
    let mut found: Vec<String> = Vec::new();
    for source in sources {
        let finding = match &source {
            DefinitionSource::PackageScript { dir, name } => {
                let manifest = dir.join("package.json");
                let Some(rel) = rel_to_root(&change.root, &manifest) else {
                    continue;
                };
                let Some(old_text) = base_text(change, &rel) else {
                    continue;
                };
                let old = serde_json::from_str::<serde_json::Value>(&old_text)
                    .ok()
                    .and_then(|v| v.pointer(&format!("/scripts/{name}")).cloned())
                    .and_then(|v| v.as_str().map(str::to_string));
                let new = read_package_scripts(dir).get(name).cloned();
                (old != new).then(|| {
                    format!(
                        "{rel} scripts.{name}: `{}` → `{}`",
                        old.as_deref()
                            .map(one_line)
                            .unwrap_or_else(|| "(absent)".into()),
                        new.as_deref()
                            .map(one_line)
                            .unwrap_or_else(|| "(removed)".into())
                    )
                })
            }
            DefinitionSource::MakeTarget { dir, target, just } => {
                let names: &[&str] = if *just {
                    &["justfile", "Justfile", ".justfile"]
                } else {
                    &["Makefile", "makefile", "GNUmakefile"]
                };
                names.iter().find_map(|name| {
                    let path = dir.join(name);
                    let rel = rel_to_root(&change.root, &path)?;
                    let old = recipe_block(&base_text(change, &rel)?, target);
                    let new = recipe_block(&std::fs::read_to_string(&path).ok()?, target);
                    (old.is_some() && old != new).then(|| {
                        format!(
                            "{rel} target `{target}`: {}",
                            describe_text_change(
                                old.as_deref().unwrap_or_default(),
                                new.as_deref().unwrap_or_default()
                            )
                        )
                    })
                })
            }
            DefinitionSource::PytestConfig { dir } | DefinitionSource::ToxConfig { dir } => {
                let pytest = matches!(source, DefinitionSource::PytestConfig { .. });
                let candidates: Vec<(&str, Option<&str>)> = if pytest {
                    vec![
                        ("pytest.ini", Some("[pytest]")),
                        ("tox.ini", Some("[pytest]")),
                        ("tox.ini", Some("[tool:pytest]")),
                        ("setup.cfg", Some("[tool:pytest]")),
                        ("pyproject.toml", Some("[tool.pytest.ini_options]")),
                    ]
                } else {
                    vec![("tox.ini", None), ("noxfile.py", None)]
                };
                candidates.into_iter().find_map(|(name, header)| {
                    let path = dir.join(name);
                    let rel = rel_to_root(&change.root, &path)?;
                    let old_text = base_text(change, &rel)?;
                    let new_text = std::fs::read_to_string(&path).unwrap_or_default();
                    let (old, new) = match header {
                        Some(header) => (
                            config_section(&old_text, header)?,
                            config_section(&new_text, header).unwrap_or_default(),
                        ),
                        None => (old_text, new_text),
                    };
                    (old.trim() != new.trim()).then(|| {
                        format!(
                            "{rel}{}: {}",
                            header.map(|h| format!(" {h}")).unwrap_or_default(),
                            describe_text_change(&old, &new)
                        )
                    })
                })
            }
            DefinitionSource::ShellScript(path) => {
                let Some(rel) = rel_to_root(&change.root, path) else {
                    continue;
                };
                let Some(old) = base_text(change, &rel) else {
                    continue;
                };
                let new = std::fs::read_to_string(path).unwrap_or_default();
                (old != new).then(|| format!("{rel}: {}", describe_text_change(&old, &new)))
            }
            DefinitionSource::TestFile(path) => {
                let Some(rel) = rel_to_root(&change.root, path) else {
                    continue;
                };
                let Some(old) = base_text(change, &rel) else {
                    continue;
                };
                let new = std::fs::read_to_string(path).unwrap_or_default();
                let (removed, added) = line_changes(&old, &new);
                let changed_assertion = removed
                    .iter()
                    .find(|l| ASSERTION_LINE_RE.is_match(l) || SKIP_MARKER_RE.is_match(l));
                let new_skip = added
                    .iter()
                    .find(|l| SKIP_MARKER_RE.is_match(l) && skip_turns_off_existing(&old, &new, l));
                match (changed_assertion, new_skip) {
                    (Some(line), _) => Some(format!(
                        "{rel}: an existing assertion was changed or removed (`{}`)",
                        one_line(line)
                    )),
                    (None, Some(line)) => Some(format!(
                        "{rel}: an existing test was turned off (`{}`)",
                        one_line(line)
                    )),
                    (None, None) => None,
                }
            }
        };
        if let Some(finding) = finding {
            if !found.contains(&finding) {
                found.push(finding);
            }
        }
    }
    (!found.is_empty()).then(|| found.join("; "))
}

// ── P1: discrimination ───────────────────────────────────────────────────────

/// Whether the baseline run is switched on ([`DISCRIMINATION_ENV`]).
fn discrimination_enabled() -> bool {
    !matches!(
        std::env::var(DISCRIMINATION_ENV)
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "0" | "false" | "no" | "off"
    )
}

fn normalized_command(command: &str) -> String {
    command.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The command a check runs, as a transcript would show it.
fn check_command_text(check: &Check) -> Option<String> {
    match &check.exec {
        Exec::Direct { .. } => Some(check.label.clone()),
        Exec::Shell(command) | Exec::Probe(ProbeKind::CommandExitsZero(command)) => {
            Some(command.clone())
        }
        _ => None,
    }
}

fn is_mutating_tool(base: &str) -> bool {
    matches!(
        base,
        "write"
            | "edit"
            | "text_editor"
            | "str_replace"
            | "str_replace_editor"
            | "create_file"
            | "apply_patch"
    )
}

/// One event of a worker transcript that matters for discrimination.
#[derive(Debug, Clone, PartialEq, Eq)]
enum TranscriptEvent {
    /// A successful file-writing tool call.
    Edit,
    /// A verify or shell run: its command, and whether it failed on the
    /// code (an environment block does not count).
    Run { command: String, failed: bool },
}

/// The edits and check runs of a transcript given as `(role, content_json)`
/// rows, in order.
fn transcript_events(rows: &[(String, serde_json::Value)]) -> Vec<TranscriptEvent> {
    let mut requests: HashMap<String, (String, serde_json::Value)> = HashMap::new();
    let mut events = Vec::new();
    for (_, content) in rows {
        let Some(items) = content.as_array() else {
            continue;
        };
        for item in items {
            match item.get("type").and_then(|t| t.as_str()) {
                Some("toolRequest") => {
                    let (Some(id), Some(call)) = (
                        item.get("id").and_then(|v| v.as_str()),
                        item.pointer("/toolCall/value"),
                    ) else {
                        continue;
                    };
                    let name = call.get("name").and_then(|n| n.as_str()).unwrap_or("");
                    let args = call.get("arguments").cloned().unwrap_or_default();
                    requests.insert(id.to_string(), (tool_base_name(name).to_string(), args));
                }
                Some("toolResponse") => {
                    let Some(id) = item.get("id").and_then(|v| v.as_str()) else {
                        continue;
                    };
                    let Some((tool, args)) = requests.get(id) else {
                        continue;
                    };
                    let Some(value) = item.pointer("/toolResult/value") else {
                        continue;
                    };
                    let is_error = value.get("isError").and_then(|v| v.as_bool()) == Some(true);
                    let structured = value.get("structuredContent");
                    let text: String = value
                        .get("content")
                        .and_then(|c| c.as_array())
                        .map(|parts| {
                            parts
                                .iter()
                                .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
                                .collect::<Vec<_>>()
                                .join("\n")
                        })
                        .unwrap_or_default();
                    if is_mutating_tool(tool) {
                        if !is_error {
                            events.push(TranscriptEvent::Edit);
                        }
                        continue;
                    }
                    match tool.as_str() {
                        "shell" => {
                            let Some(command) = args.get("command").and_then(|c| c.as_str()) else {
                                continue;
                            };
                            let exit_code = structured
                                .and_then(|s| s.get("exit_code"))
                                .and_then(|c| c.as_i64())
                                .map(|c| c as i32);
                            let output = match structured {
                                Some(s) => format!(
                                    "{}\n{}",
                                    s.get("stdout").and_then(|v| v.as_str()).unwrap_or(""),
                                    s.get("stderr").and_then(|v| v.as_str()).unwrap_or("")
                                ),
                                None => text.clone(),
                            };
                            let environment =
                                environment_block_reason(exit_code, &output, None, None).is_some()
                                    || missing_import_dependency(&output).is_some();
                            events.push(TranscriptEvent::Run {
                                command: normalized_command(command),
                                failed: exit_code.is_some_and(|c| c != 0) && !environment,
                            });
                        }
                        "verify" => {
                            let Some(observation) = structured.and_then(|s| {
                                serde_json::from_value::<VerificationObservation>(s.clone()).ok()
                            }) else {
                                continue;
                            };
                            if observation.kind != VERIFICATION_OBSERVATION_KIND {
                                continue;
                            }
                            let Some(command) = observation.command.clone().or_else(|| {
                                args.get("command")
                                    .and_then(|c| c.as_str())
                                    .map(str::to_string)
                            }) else {
                                continue;
                            };
                            let verdict = observation.verdict.as_deref().unwrap_or("");
                            events.push(TranscriptEvent::Run {
                                command: normalized_command(&command),
                                failed: verdict == "fail",
                            });
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    }
    events
}

/// Commands that failed on the code before a later successful edit: a
/// passing run of one of them now shows the check tells the change apart.
fn commands_failing_before_an_edit(
    events: &[TranscriptEvent],
) -> std::collections::HashSet<String> {
    let total_edits = events
        .iter()
        .filter(|e| matches!(e, TranscriptEvent::Edit))
        .count();
    let mut edits = 0usize;
    let mut out = std::collections::HashSet::new();
    for event in events {
        match event {
            TranscriptEvent::Edit => edits += 1,
            TranscriptEvent::Run { command, failed } => {
                if *failed && edits < total_edits {
                    out.insert(command.clone());
                }
            }
        }
    }
    out
}

/// This session's transcript, as `(role, content_json)` rows. Empty when it
/// cannot be read (no session, a non-worker, a DB hiccup).
async fn session_transcript_rows(
    session_id: &str,
    session_manager: Option<&crate::session::SessionManager>,
) -> Vec<(String, serde_json::Value)> {
    let Some(pool) = bound_goal_pool(session_manager).await else {
        return Vec::new();
    };
    let rows: Vec<(String, String)> = match sqlx::query_as(
        "SELECT role, content_json FROM messages WHERE session_id = ? ORDER BY id",
    )
    .bind(session_id)
    .fetch_all(&pool)
    .await
    {
        Ok(rows) => rows,
        Err(_) => return Vec::new(),
    };
    rows.into_iter()
        .filter_map(|(role, json)| {
            serde_json::from_str::<serde_json::Value>(&json)
                .ok()
                .map(|v| (role, v))
        })
        .collect()
}

/// A manifest entry of a [`BaselineSwap`]: the file, and whether it existed
/// (with its bytes saved under `files/<index>`) before the swap.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct SwapEntry {
    path: String,
    existed: bool,
    #[serde(default)]
    mode: Option<u32>,
}

/// The changed files of a worktree temporarily restored to their baseline
/// bytes, with everything needed to put them back: in memory, and on disk
/// under the worktree's private git dir (so a process killed mid-swap is
/// recovered by [`recover_interrupted_baseline_swap`] before anything reads
/// or commits the tree). Restores on drop.
struct BaselineSwap {
    root: PathBuf,
    backup: PathBuf,
    saved: Vec<(String, Option<Vec<u8>>, Option<u32>)>,
    restored: bool,
}

#[cfg(unix)]
fn file_mode(path: &Path) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).ok().map(|m| m.permissions().mode())
}

#[cfg(not(unix))]
fn file_mode(_path: &Path) -> Option<u32> {
    None
}

#[cfg(unix)]
fn set_file_mode(path: &Path, mode: Option<u32>) {
    use std::os::unix::fs::PermissionsExt;
    if let Some(mode) = mode {
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
    }
}

#[cfg(not(unix))]
fn set_file_mode(_path: &Path, _mode: Option<u32>) {}

fn swap_backup_dir(root: &Path) -> Option<PathBuf> {
    let git_dir = git_text(root, &["rev-parse", "--absolute-git-dir"])?;
    Some(PathBuf::from(git_dir.trim()).join(BASELINE_SWAP_DIR))
}

/// How far a rewritten file's mtime is moved from the file it replaced. Python
/// validates a `.pyc` by the source's mtime (whole seconds) and size, so a swap
/// that keeps both equal to the replaced file's reads stale bytecode (b5 sphinx
/// forensics: a same-size line reorder). The stamp is newer, never older, so a
/// build tool comparing against its outputs still rebuilds.
const SWAP_MTIME_SKEW_SECS: u64 = 3;

fn modified_time(path: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// Delete `__pycache__/<stem>.*.pyc` beside a Python source `path`.
fn remove_stale_bytecode(path: &Path) {
    if path.extension().and_then(|e| e.to_str()) != Some("py") {
        return;
    }
    let (Some(parent), Some(stem)) = (path.parent(), path.file_stem().and_then(|s| s.to_str()))
    else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(parent.join("__pycache__")) else {
        return;
    };
    let prefix = format!("{stem}.");
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(&prefix) && name.ends_with(".pyc") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// After a swap or restore wrote `path`: drop its bytecode and move its mtime
/// at least [`SWAP_MTIME_SKEW_SECS`] past both now and the file it replaced.
fn stamp_rewritten(path: &Path, replaced: Option<std::time::SystemTime>) {
    remove_stale_bytecode(path);
    let now = std::time::SystemTime::now();
    let base = replaced.map_or(now, |r| r.max(now));
    let when = base + Duration::from_secs(SWAP_MTIME_SKEW_SECS);
    let _ = std::fs::File::options()
        .write(true)
        .open(path)
        .and_then(|f| f.set_modified(when));
}

/// Put back what one entry held before a swap.
fn restore_entry(
    root: &Path,
    path: &str,
    bytes: Option<&[u8]>,
    mode: Option<u32>,
) -> Result<(), String> {
    let target = root.join(path);
    match bytes {
        Some(bytes) => {
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).map_err(|e| format!("{path}: {e}"))?;
            }
            let replaced = modified_time(&target);
            std::fs::write(&target, bytes).map_err(|e| format!("{path}: {e}"))?;
            set_file_mode(&target, mode);
            stamp_rewritten(&target, replaced);
            let now = std::fs::read(&target).map_err(|e| format!("{path}: {e}"))?;
            if now != bytes {
                return Err(format!("{path}: restored bytes differ"));
            }
        }
        None => {
            if target.exists() {
                std::fs::remove_file(&target).map_err(|e| format!("{path}: {e}"))?;
            }
            remove_stale_bytecode(&target);
        }
    }
    Ok(())
}

impl BaselineSwap {
    /// Save `files` (relative to `root`) and write their bytes at `base`
    /// over them (removing a file `base` did not have). Any failure puts
    /// back what was already swapped and is returned.
    fn apply(root: &Path, base: &str, files: &[String]) -> Result<Self, String> {
        let backup = swap_backup_dir(root).ok_or("no git dir to keep the backup in")?;
        if backup.exists() {
            return Err("an earlier baseline swap was not cleaned up".to_string());
        }
        let files_dir = backup.join("files");
        std::fs::create_dir_all(&files_dir).map_err(|e| format!("backup dir: {e}"))?;
        let mut saved = Vec::new();
        let mut manifest = Vec::new();
        for (index, path) in files.iter().enumerate() {
            let target = root.join(path);
            let current = std::fs::read(&target).ok();
            let mode = file_mode(&target);
            if let Some(bytes) = &current {
                std::fs::write(files_dir.join(index.to_string()), bytes)
                    .map_err(|e| format!("backup of {path}: {e}"))?;
            }
            manifest.push(SwapEntry {
                path: path.clone(),
                existed: current.is_some(),
                mode,
            });
            saved.push((path.clone(), current, mode));
        }
        let manifest_json =
            serde_json::to_vec(&manifest).map_err(|e| format!("backup manifest: {e}"))?;
        std::fs::write(backup.join("manifest.json"), manifest_json)
            .map_err(|e| format!("backup manifest: {e}"))?;
        let mut swap = BaselineSwap {
            root: root.to_path_buf(),
            backup,
            saved,
            restored: false,
        };
        for path in files {
            let result = match base_bytes(root, base, path) {
                Some(bytes) => {
                    let target = root.join(path);
                    let replaced = modified_time(&target);
                    target
                        .parent()
                        .map(std::fs::create_dir_all)
                        .transpose()
                        .and_then(|_| std::fs::write(&target, &bytes))
                        .map(|()| stamp_rewritten(&target, replaced))
                        .map_err(|e| format!("{path}: {e}"))
                }
                None => {
                    let target = root.join(path);
                    remove_stale_bytecode(&target);
                    if target.exists() {
                        std::fs::remove_file(&target).map_err(|e| format!("{path}: {e}"))
                    } else {
                        Ok(())
                    }
                }
            };
            if let Err(error) = result {
                let _ = swap.restore();
                return Err(error);
            }
        }
        Ok(swap)
    }

    /// Put every file back as it was before [`Self::apply`]; the on-disk
    /// backup is removed only when every file came back byte for byte.
    fn restore(&mut self) -> Result<(), String> {
        let mut errors = Vec::new();
        for (path, bytes, mode) in &self.saved {
            if let Err(error) = restore_entry(&self.root, path, bytes.as_deref(), *mode) {
                errors.push(error);
            }
        }
        if errors.is_empty() {
            self.restored = true;
            let _ = std::fs::remove_dir_all(&self.backup);
            Ok(())
        } else {
            Err(errors.join("; "))
        }
    }
}

impl Drop for BaselineSwap {
    fn drop(&mut self) {
        if !self.restored {
            if let Err(error) = self.restore() {
                tracing::error!(
                    root = %self.root.display(),
                    backup = %self.backup.display(),
                    "verify: could not restore the worktree after a baseline run: {error}; the \
                     backup is kept for recovery"
                );
            }
        }
    }
}

/// Put back a worktree a baseline swap left behind (the process was killed
/// mid-run): every file in the backup manifest is restored and the backup
/// removed. Returns the restored paths. A no-op when there is no backup.
pub(crate) fn recover_interrupted_baseline_swap(dir: &Path) -> Vec<String> {
    let Some(root) = git_root(dir) else {
        return Vec::new();
    };
    let Some(backup) = swap_backup_dir(&root) else {
        return Vec::new();
    };
    let Ok(manifest) = std::fs::read(backup.join("manifest.json")) else {
        // A backup dir without a manifest never swapped anything.
        if backup.exists() {
            let _ = std::fs::remove_dir_all(&backup);
        }
        return Vec::new();
    };
    let Ok(entries) = serde_json::from_slice::<Vec<SwapEntry>>(&manifest) else {
        return Vec::new();
    };
    let mut restored = Vec::new();
    let mut failed = false;
    for (index, entry) in entries.iter().enumerate() {
        let bytes = if entry.existed {
            match std::fs::read(backup.join("files").join(index.to_string())) {
                Ok(bytes) => Some(bytes),
                Err(_) => {
                    failed = true;
                    continue;
                }
            }
        } else {
            None
        };
        match restore_entry(&root, &entry.path, bytes.as_deref(), entry.mode) {
            Ok(()) => restored.push(entry.path.clone()),
            Err(_) => failed = true,
        }
    }
    if !failed {
        let _ = std::fs::remove_dir_all(&backup);
    }
    if !restored.is_empty() {
        tracing::warn!(
            root = %root.display(),
            files = ?restored,
            "verify: restored a worktree an interrupted baseline run had left at the baseline"
        );
    }
    restored
}

/// Whether a git operation (merge, rebase, cherry-pick, revert) is in
/// progress in `root`'s worktree — the tree is then not ours to swap.
fn git_operation_in_progress(root: &Path) -> bool {
    let Some(git_dir) = git_text(root, &["rev-parse", "--absolute-git-dir"]) else {
        return true;
    };
    let git_dir = PathBuf::from(git_dir.trim());
    [
        "MERGE_HEAD",
        "REBASE_HEAD",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "rebase-merge",
        "rebase-apply",
    ]
    .iter()
    .any(|name| git_dir.join(name).exists())
}

/// The changed source files a baseline run restores for `check`: those that
/// existed at the baseline, minus anything the check itself runs or names.
/// `Err` with why the run is not possible.
fn baseline_swap_files(
    check: &Check,
    dir: &Path,
    change: &ChangeSet,
) -> Result<Vec<String>, String> {
    let (invocations, sources) = check_invocations(check, dir);
    let mut own: Vec<String> = Vec::new();
    for source in &sources {
        if let DefinitionSource::TestFile(path) | DefinitionSource::ShellScript(path) = source {
            if let Some(rel) = rel_to_root(&change.root, path) {
                own.push(rel);
            }
        }
    }
    for invocation in &invocations {
        if let Some(ReachTarget::Script(path)) = reach_target(invocation, dir) {
            if let Some(rel) = rel_to_root(&change.root, &path) {
                own.push(rel);
            }
        }
    }
    let files: Vec<String> = change
        .source_files_at_base
        .iter()
        .filter(|f| !own.contains(f))
        .cloned()
        .collect();
    if files.is_empty() {
        return Err("no changed source file to restore".to_string());
    }
    if files.len() > DISCRIMINATION_MAX_FILES {
        return Err(format!(
            "more than {DISCRIMINATION_MAX_FILES} changed files"
        ));
    }
    for file in &files {
        let size = std::fs::metadata(change.root.join(file))
            .map(|m| m.len())
            .unwrap_or(0);
        if size > DISCRIMINATION_MAX_FILE_BYTES {
            return Err(format!("`{file}` is too large to swap"));
        }
    }
    Ok(files)
}

/// Run `check` once with the changed source files restored to the baseline,
/// and always put them back (explicit restore, then the swap's Drop guard and
/// on-disk backup). `Ok((outcome, files restored))`, or `Err(why)` when the
/// baseline could not be set up or the worktree could not be restored.
async fn run_check_on_baseline(
    check: &Check,
    dir: &Path,
    change: &ChangeSet,
    timeout_secs: u64,
    login_path: Option<&str>,
) -> Result<(CheckOutcome, usize), String> {
    if git_operation_in_progress(&change.root) {
        return Err("a git operation is in progress in the worktree".to_string());
    }
    let files = baseline_swap_files(check, dir, change)?;
    let mut swap = BaselineSwap::apply(&change.root, &change.base, &files)
        .map_err(|why| format!("the baseline could not be restored for a run: {why}"))?;
    let outcome = crate::agents::platform_extensions::orchestrator::record_build_side_effects(
        dir,
        run_check(check, dir, timeout_secs, login_path),
    )
    .await;
    if let Err(error) = swap.restore() {
        tracing::error!(
            dir = %dir.display(),
            "verify: restoring the worktree after a baseline run failed: {error}"
        );
        return Err(format!(
            "restoring the worktree after the baseline run failed: {error}"
        ));
    }
    drop(swap);
    Ok((outcome, files.len()))
}

/// AB3 pattern table: how test code patches, mocks, spies on or monkeypatches
/// a symbol. Generic framework idioms only; no repository or task is named.
/// Each row is `(name shown, regex)`; the regex matches the opening of the call.
const MECHANISM_PATTERNS: &[(&str, &str)] = &[
    ("mock.patch.object", r"\bpatch\.object\s*\("),
    ("patch(", r"\bpatch\s*\("),
    ("patch.multiple", r"\bpatch\.multiple\s*\("),
    ("mocker.spy", r"\bmocker\.spy\s*\("),
    (
        "monkeypatch.setattr",
        r"\bmonkeypatch\.(?:setattr|setitem|delattr)\s*\(",
    ),
    ("jest.spyOn", r"\b(?:jest|vi)\.spyOn\s*\("),
    ("jest.mock", r"\b(?:jest|vi)\.(?:mock|doMock)\s*\("),
    ("sinon.stub", r"\bsinon\.(?:stub|spy|mock|replace)\s*\("),
];

static MECHANISM_REGEXES: LazyLock<Vec<(&'static str, Regex)>> = LazyLock::new(|| {
    MECHANISM_PATTERNS
        .iter()
        .map(|(name, re)| (*name, Regex::new(re).unwrap()))
        .collect()
});

/// Most bytes of a check's source read for [`mechanism_coupling`].
const MECHANISM_SOURCE_MAX_BYTES: u64 = 512 * 1024;
/// Lines of a patch call read for the symbol it targets (the call may wrap).
const MECHANISM_CALL_LINES: usize = 3;

/// AB3: whether the SOURCE of `check` (the test file or script it runs, when
/// the host can read it; the command text otherwise) patches a symbol of a
/// file the diff changed. `Some("patches `X` with `pattern`")` names the first
/// such call. A patch of an unchanged module does not couple the check, and
/// neither does a check with no patching at all (a stdout comparison at an
/// entry point).
fn mechanism_coupling(check: &Check, dir: &Path, change: &ChangeSet) -> Option<String> {
    let mut names: Vec<String> = change.symbols.clone();
    for rel in &change.source_files {
        let path = change.root.join(rel);
        if std::fs::metadata(&path).map_or(true, |m| m.len() > MECHANISM_SOURCE_MAX_BYTES) {
            continue;
        }
        for line in std::fs::read_to_string(&path).unwrap_or_default().lines() {
            if let Some(name) = definition_name(line).filter(|n| is_meaningful_symbol(n)) {
                if !names.contains(&name) {
                    names.push(name);
                }
            }
        }
    }
    let symbols = symbols_regex(&names);
    let mut texts: Vec<String> = check_command_text(check).into_iter().collect();
    let (_, sources) = check_invocations(check, dir);
    for source in sources {
        if let DefinitionSource::TestFile(path) | DefinitionSource::ShellScript(path) = source {
            if std::fs::metadata(&path).is_ok_and(|m| m.len() <= MECHANISM_SOURCE_MAX_BYTES) {
                if let Ok(text) = std::fs::read_to_string(&path) {
                    texts.push(text);
                }
            }
        }
    }
    for text in &texts {
        let lines: Vec<&str> = text.lines().collect();
        for (index, line) in lines.iter().enumerate() {
            for (name, regex) in MECHANISM_REGEXES.iter() {
                if !regex.is_match(line) {
                    continue;
                }
                let call = lines[index..(index + MECHANISM_CALL_LINES).min(lines.len())].join(" ");
                if let Some(target) = patch_targets_change(&call, change, symbols.as_ref()) {
                    return Some(format!("patches {target} using `{name}`"));
                }
            }
        }
    }
    None
}

/// What in a patch call `call` names of the change: a changed module (dotted
/// path, slash path, or its own name) or a symbol defined in a changed file.
fn patch_targets_change(call: &str, change: &ChangeSet, symbols: Option<&Regex>) -> Option<String> {
    for module in &change.modules {
        if let Some(dotted) = module.dotted.as_deref().filter(|d| d.contains('.')) {
            if call.contains(dotted) || call.contains(&dotted.replace('.', "/")) {
                return Some(format!("`{dotted}`"));
            }
        }
        if is_meaningful_symbol(&module.stem)
            && call
                .split(|c: char| !(c.is_alphanumeric() || c == '_'))
                .any(|word| word == module.stem)
        {
            return Some(format!("the changed module `{}`", module.stem));
        }
    }
    symbols
        .and_then(|re| re.find(call))
        .map(|m| format!("`{}`, defined in a changed file", m.as_str()))
}

/// P1: run a passing `check` once more with the changed source files
/// restored to the baseline, and always put them back. `(verdict, detail)`.
async fn baseline_discrimination(
    check: &Check,
    dir: &Path,
    change: &ChangeSet,
    timeout_secs: u64,
    login_path: Option<&str>,
) -> (Discriminates, String) {
    let (outcome, restored) =
        match run_check_on_baseline(check, dir, change, timeout_secs, login_path).await {
            Ok(run) => run,
            Err(why) => return (Discriminates::NotTested, why),
        };
    let coupled = mechanism_coupling(check, dir, change);
    match outcome {
        CheckOutcome::Passed { .. } => (
            Discriminates::No,
            format!(
                "it also passed with the {restored} changed source file(s) restored to the \
                 baseline"
            ),
        ),
        CheckOutcome::Failed { exit_code, output } => {
            if missing_external_dependency(&output, Some(dir)).is_some()
                || environment_block_reason(
                    exit_code,
                    &output,
                    Some(check.program_name().as_str()),
                    Some(dir),
                )
                .is_some()
            {
                (
                    Discriminates::NotTested,
                    "the baseline run was blocked by the environment".to_string(),
                )
            } else {
                let detail = format!(
                    "it fails with the {restored} changed source file(s) restored to the \
                     baseline (exit {})",
                    exit_code.map_or("killed".to_string(), |c| c.to_string())
                );
                match coupled {
                    Some(pattern) => (
                        Discriminates::MechanismCoupled,
                        format!("{detail}, but its source {pattern}"),
                    ),
                    None => (Discriminates::Yes, detail),
                }
            }
        }
        CheckOutcome::TimedOut => (
            Discriminates::NotTested,
            format!("the baseline run did not finish within {timeout_secs}s"),
        ),
        CheckOutcome::ToolMissing | CheckOutcome::SpawnError(_) => (
            Discriminates::NotTested,
            "the baseline run could not start".to_string(),
        ),
    }
}

// ── T1/T2 (b3 forensics, sphinx-10323): failures that pre-date the change ────

/// Most baseline re-runs of a FAILING check per verify call. In the b3
/// sphinx-10323 run a worker made the correct fix 43 s in, `verify` failed two
/// tests that fail identically without the change (a newer Pygments emits
/// different markup), and the worker chased them for 16 turns until it was
/// stopped as stalled. One re-run on the baseline answers "does this fail
/// without my change?"; more runs cost a full run of the check each and add
/// nothing.
const FAILURE_BASELINE_MAX_RUNS: usize = 1;
/// Most test identifiers named in one message.
const FAILURE_IDS_LISTED: usize = 10;

/// How a runner's summary names a failing test. Group 1 is the identifier.
/// Generic runner formats only; nothing here knows a repository or a task.
const FAILING_TEST_PATTERNS: &[(&str, &str)] = &[
    // pytest short summary: `FAILED path::test - reason`, `ERROR path::test`
    // (a bare file path is a collection error). Log lines such as
    // `ERROR    root:mod.py:12 msg` do not match: no `::`, and the `.py` must
    // end the word.
    (
        "pytest",
        r"(?m)^(?:FAILED|ERROR)[ \t]+(\S+::\S+|\S+\.(?:py|js|jsx|ts|tsx|rb|rs|go))(?:\s|$)",
    ),
    // cargo test: `test module::name ... FAILED`
    (
        "cargo test",
        r"(?m)^test[ \t]+(\S+)[ \t]+\.\.\.[ \t]+FAILED\b",
    ),
    // jest / vitest: `✕ title (5 ms)` and `FAIL path` / `FAIL path > suite > name`
    (
        "jest/vitest test",
        r"(?m)^[ \t]*[✕×✗][ \t]+(\S.*?)(?:[ \t]+\(\d+(?:\.\d+)?[ \t]*m?s\))?[ \t]*$",
    ),
    (
        "jest/vitest file",
        r"(?m)^[ \t]*FAIL[ \t]+(\S+(?:[ \t]+>[ \t]+\S.*?)?)(?:[ \t]+\(\d[^)]*\))?[ \t]*$",
    ),
    // go test: `--- FAIL: TestName (0.00s)`
    ("go test", r"(?m)^[ \t]*--- FAIL:[ \t]+(\S+)"),
    // unittest: `FAIL: test_x (module.Class)` / `ERROR: test_x (module.Class)`
    (
        "unittest",
        r"(?m)^(?:FAIL|ERROR):[ \t]+(\S+[ \t]+\([\w.]+\))",
    ),
];

static FAILING_TEST_REGEXES: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    FAILING_TEST_PATTERNS
        .iter()
        .map(|(_, pattern)| Regex::new(pattern).expect("static failing-test pattern"))
        .collect()
});

static ANSI_ESCAPE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\x1b\[[0-9;]*[A-Za-z]").unwrap());

/// A summary line's failure count: `2 failed`, `1 error`, `3 failures`,
/// `FAILED (failures=2, errors=1)`. The last such line with a non-zero total
/// wins (a runner prints its totals last).
static FAILURE_COUNT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(\d+)[ \t]+(?:failed|failures?|errors?)\b|\b(?:failures|errors)=(\d+)")
        .unwrap()
});

/// The identifiers of the tests a runner's output reports as failing
/// ([`FAILING_TEST_PATTERNS`]); empty when the output names none.
pub(crate) fn failing_test_ids(output: &str) -> std::collections::BTreeSet<String> {
    let plain = ANSI_ESCAPE_RE.replace_all(output, "");
    let mut ids = std::collections::BTreeSet::new();
    for pattern in FAILING_TEST_REGEXES.iter() {
        for caps in pattern.captures_iter(&plain) {
            let id = caps[1].trim();
            if !id.is_empty() {
                ids.insert(id.to_string());
            }
        }
    }
    ids
}

/// The failure count a runner's last summary line states, when one can be read.
fn failure_count(output: &str) -> Option<u64> {
    let plain = ANSI_ESCAPE_RE.replace_all(output, "");
    plain.lines().rev().find_map(|line| {
        let total: u64 = FAILURE_COUNT_RE
            .captures_iter(line)
            .filter_map(|caps| caps.get(1).or_else(|| caps.get(2)))
            .filter_map(|n| n.as_str().parse::<u64>().ok())
            .sum();
        (total > 0).then_some(total)
    })
}

/// `a, b, c and 4 more`, capped at [`FAILURE_IDS_LISTED`].
fn listed_ids(ids: &[String]) -> String {
    let shown: Vec<&str> = ids
        .iter()
        .take(FAILURE_IDS_LISTED)
        .map(String::as_str)
        .collect();
    let mut text = shown.join(", ");
    if ids.len() > FAILURE_IDS_LISTED {
        text.push_str(&format!(" and {} more", ids.len() - FAILURE_IDS_LISTED));
    }
    text
}

/// What re-running a failing check on the baseline showed.
#[derive(Debug, Clone, PartialEq, Eq)]
enum FailureBaseline {
    /// Every failure with the change also occurs without it.
    PreExisting(PreExistingFailures),
    /// Some failures are new with the change, some were already there.
    Mixed { new: Vec<String>, old: Vec<String> },
    /// Nothing that fails now fails on the baseline (`new` may be empty when
    /// the ids cannot be read: the baseline run passed).
    AllNew { new: Vec<String> },
    /// The comparison could not be made; the sentence says why.
    Unavailable(String),
}

/// [`compare_failures_by_hunks`] with no reading of the diff's hunks: a
/// failure in a touched file is always new.
#[cfg(test)]
fn compare_failures(
    with_exit: Option<i32>,
    with_output: &str,
    baseline: &CheckOutcome,
    dir: Option<&Path>,
    touched: &dyn Fn(&str) -> bool,
) -> FailureBaseline {
    compare_failures_by_hunks(with_exit, with_output, baseline, dir, touched, &|_| None)
}

/// The rule that called a failure pre-existing, for the record.
const RULE_ALSO_ON_BASELINE: &str = "the same test fails on the baseline too";
const RULE_TOUCHED_FILE_TEST_UNCHANGED: &str =
    "the test is in a file the diff touched, fails identically on the baseline, and the diff's hunks do not add or modify it";
const RULE_SAME_COUNT: &str = "the same failure count on both runs (test names not readable)";

/// The message a runner printed for failing `id` (`FAILED id - message`).
fn failure_message(output: &str, id: &str) -> Option<String> {
    let plain = ANSI_ESCAPE_RE.replace_all(output, "");
    plain.lines().find_map(|line| {
        let at = line.find(id)?;
        let message = line.get(at + id.len()..)?.strip_prefix(" - ")?.trim();
        (!message.is_empty()).then(|| message.to_string())
    })
}

/// Compare the failures of a check run with the change against the same check
/// on the baseline. `touched(id)` is true for a test in a file the diff
/// changed. Such a failure is pre-existing only when `test_changed(id)` says
/// `Some(false)` (the diff's hunks do not add or modify that test; AP1) and
/// the failure message, where both runs print one, is the same. `None` (the
/// mapping is unknown) and `Some(true)` keep the failure new.
fn compare_failures_by_hunks(
    with_exit: Option<i32>,
    with_output: &str,
    baseline: &CheckOutcome,
    dir: Option<&Path>,
    touched: &dyn Fn(&str) -> bool,
    test_changed: &dyn Fn(&str) -> Option<bool>,
) -> FailureBaseline {
    let (base_exit, base_output) = match baseline {
        CheckOutcome::Passed { .. } => {
            return FailureBaseline::AllNew {
                new: failing_test_ids(with_output).into_iter().collect(),
            }
        }
        CheckOutcome::Failed { exit_code, output } => (*exit_code, output.as_str()),
        CheckOutcome::TimedOut => {
            return FailureBaseline::Unavailable(
                "The baseline run did not finish in time, so it is not known whether these \
                 failures pre-date your change."
                    .to_string(),
            )
        }
        CheckOutcome::ToolMissing | CheckOutcome::SpawnError(_) => {
            return FailureBaseline::Unavailable(
                "The baseline run could not be started, so it is not known whether these \
                 failures pre-date your change."
                    .to_string(),
            )
        }
    };
    if let Some(reason) = environment_block_reason(base_exit, base_output, None, dir) {
        return FailureBaseline::Unavailable(format!(
            "The baseline could not be run ({reason}), so it is not known whether these \
             failures pre-date your change."
        ));
    }
    let with_ids = failing_test_ids(with_output);
    let base_ids = failing_test_ids(base_output);
    if !with_ids.is_empty() && !base_ids.is_empty() {
        let mut new: Vec<String> = Vec::new();
        let mut old: Vec<String> = Vec::new();
        let mut rule = RULE_ALSO_ON_BASELINE;
        for id in &with_ids {
            if !base_ids.contains(id) {
                new.push(id.clone());
            } else if !touched(id) {
                old.push(id.clone());
            } else if test_changed(id) == Some(false)
                && match (
                    failure_message(with_output, id),
                    failure_message(base_output, id),
                ) {
                    (Some(with), Some(base)) => with == base,
                    _ => true,
                }
            {
                rule = RULE_TOUCHED_FILE_TEST_UNCHANGED;
                old.push(id.clone());
            } else {
                new.push(id.clone());
            }
        }
        let fixed: Vec<String> = base_ids.difference(&with_ids).cloned().collect();
        return match (new.is_empty(), old.is_empty()) {
            (true, _) => FailureBaseline::PreExisting(PreExistingFailures {
                count: old.len(),
                ids: old,
                fixed_by_change: fixed,
                rule: Some(rule.to_string()),
                source: Some(PRE_EXISTING_SOURCE_RERUN.to_string()),
            }),
            (false, true) => FailureBaseline::AllNew { new },
            (false, false) => FailureBaseline::Mixed { new, old },
        };
    }
    let counts = (failure_count(with_output), failure_count(base_output));
    if with_ids.is_empty() {
        if let (Some(with), Some(base)) = counts {
            if with_exit == base_exit && with <= base {
                return FailureBaseline::PreExisting(PreExistingFailures {
                    count: with as usize,
                    ids: Vec::new(),
                    fixed_by_change: Vec::new(),
                    rule: Some(RULE_SAME_COUNT.to_string()),
                    source: Some(PRE_EXISTING_SOURCE_RERUN.to_string()),
                });
            }
        }
    }
    let seen = match counts {
        (Some(with), Some(base)) => {
            format!(" ({with} failure(s) with your change, {base} on the baseline)")
        }
        _ => String::new(),
    };
    FailureBaseline::Unavailable(format!(
        "Baseline comparison was not possible: the runner's output does not name the failing \
         tests on both runs{seen}."
    ))
}

/// Most failing test ids a scoped baseline re-run names. 2026-09-29 (b8
/// forensics, sympy-18211): a whole-suite check failed 277 tests in 209 s,
/// the baseline re-run was skipped as over the cap, and the pre-existing
/// failures stayed code FAILs while a correct fix waited. A re-run on just the
/// failing ids is short; past this many the command line and the run stop
/// being cheap, so the comparison is reported as not possible instead.
const FAILURE_BASELINE_SCOPED_MAX_IDS: usize = 200;
/// Wall-clock box (seconds) for the scoped baseline re-run of the failing ids.
/// Cuts off a scoped run that is still too big to settle the question.
const FAILURE_BASELINE_SCOPED_SECS: u64 = 60;

/// Single-quote `arg` for a POSIX shell unless it is already plain.
fn quote_shell_arg(arg: &str) -> String {
    let plain = !arg.is_empty()
        && arg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c));
    if plain {
        arg.to_string()
    } else {
        format!("'{}'", arg.replace('\'', "'\\''"))
    }
}

/// A check that re-runs only `ids` (the failing tests of a whole-suite run)
/// with the same runner, or `None` when the runner is not recognised, the
/// command is compound, or no id fits the runner. Generic runner detection
/// only: pytest node ids, cargo test names, jest/vitest paths, go test names.
fn scoped_rerun_check(check: &Check, ids: &std::collections::BTreeSet<String>) -> Option<Check> {
    let command = match &check.exec {
        Exec::Shell(command) => command.clone(),
        Exec::Direct { program, args } => std::iter::once(program.as_str())
            .chain(args.iter().map(String::as_str))
            .map(quote_shell_arg)
            .collect::<Vec<_>>()
            .join(" "),
        _ => return None,
    };
    if ids.is_empty() || command.contains(['&', ';', '|', '`', '$', '>', '<']) {
        return None;
    }
    let words = shell_words(&command);
    let base = |word: &str| word.rsplit('/').next().unwrap_or(word).to_ascii_lowercase();
    let join = |parts: &[String]| {
        parts
            .iter()
            .map(|w| quote_shell_arg(w))
            .collect::<Vec<_>>()
            .join(" ")
    };
    let quoted_ids = |ids: &[String]| {
        ids.iter()
            .map(|id| quote_shell_arg(id))
            .collect::<Vec<_>>()
            .join(" ")
    };
    // pytest: `pytest`, `python -m pytest`, `uv run pytest`, `py.test`.
    if let Some(at) = words
        .iter()
        .position(|w| matches!(base(w).as_str(), "pytest" | "py.test"))
    {
        let node_ids: Vec<String> = ids
            .iter()
            .filter(|id| id.contains("::") || id.ends_with(".py"))
            .cloned()
            .collect();
        if node_ids.is_empty() {
            return None;
        }
        return Some(Check::shell(&format!(
            "{} {}",
            join(&words[..=at]),
            quoted_ids(&node_ids)
        )));
    }
    // cargo test: keep the package / feature selection, name the tests after `--`.
    if let Some(at) = words
        .windows(2)
        .position(|pair| base(&pair[0]) == "cargo" && pair[1] == "test")
    {
        const VALUE_FLAGS: &[&str] = &["-p", "--package", "--features", "-F", "--manifest-path"];
        const BARE_FLAGS: &[&str] = &[
            "--workspace",
            "--all",
            "--lib",
            "--all-features",
            "--release",
            "--locked",
        ];
        let mut kept: Vec<String> = words[..=at + 1].to_vec();
        let mut rest = words[at + 2..].iter();
        while let Some(word) = rest.next() {
            if word == "--" {
                break;
            }
            if VALUE_FLAGS.contains(&word.as_str()) {
                kept.push(word.clone());
                if let Some(value) = rest.next() {
                    kept.push(value.clone());
                }
            } else if BARE_FLAGS.contains(&word.as_str()) {
                kept.push(word.clone());
            }
        }
        let names: Vec<String> = ids.iter().cloned().collect();
        return Some(Check::shell(&format!(
            "{} -- {} --exact",
            join(&kept),
            quoted_ids(&names)
        )));
    }
    // go test: top-level test names, `-run '^(A|B)$'`.
    if let Some(at) = words
        .windows(2)
        .position(|pair| base(&pair[0]) == "go" && pair[1] == "test")
    {
        let mut names: Vec<String> = ids
            .iter()
            .filter_map(|id| id.split('/').next())
            .filter(|name| name.starts_with("Test") || name.starts_with("Example"))
            .map(str::to_string)
            .collect();
        names.sort();
        names.dedup();
        if names.is_empty() {
            return None;
        }
        let packages: Vec<String> = words[at + 2..]
            .iter()
            .take_while(|w| !w.starts_with('-'))
            .cloned()
            .collect();
        let packages = if packages.is_empty() {
            "./...".to_string()
        } else {
            join(&packages)
        };
        return Some(Check::shell(&format!(
            "{} {} -run {}",
            join(&words[..=at + 1]),
            packages,
            quote_shell_arg(&format!("^({})$", names.join("|")))
        )));
    }
    // jest / vitest: only file paths can be named.
    if let Some(at) = words
        .iter()
        .position(|w| matches!(base(w).as_str(), "jest" | "vitest"))
    {
        let mut files: Vec<String> = ids
            .iter()
            .filter_map(|id| id.split(" > ").next())
            .map(|f| f.trim().to_string())
            .filter(|f| {
                !f.contains(' ')
                    && (f.contains('/')
                        || [".js", ".jsx", ".ts", ".tsx"]
                            .iter()
                            .any(|e| f.ends_with(e)))
            })
            .collect();
        files.sort();
        files.dedup();
        if files.is_empty() {
            return None;
        }
        let mut prefix: Vec<String> = words[..=at].to_vec();
        if words.get(at + 1).is_some_and(|w| w == "run") {
            prefix.push("run".to_string());
        }
        return Some(Check::shell(&format!(
            "{} {}",
            join(&prefix),
            quoted_ids(&files)
        )));
    }
    None
}

/// The test name a runner's id ends in: `a/test_x.py::Class::test_y[p]` is
/// `test_y`. `None` for an id with no `::` part.
fn test_name_of_id(id: &str) -> Option<String> {
    let last = id.rsplit("::").next().filter(|_| id.contains("::"))?;
    let name = last.split('[').next().unwrap_or(last).trim();
    (!name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_'))
        .then(|| name.to_string())
}

/// The new-side line ranges `(first, last)` of a `git diff -U0` hunk list; a
/// pure deletion counts as the single line it follows.
fn hunk_new_ranges(diff: &str) -> Vec<(usize, usize)> {
    diff.lines()
        .filter_map(|line| {
            let rest = line.strip_prefix("@@ ")?;
            let plus = rest.split_whitespace().find(|w| w.starts_with('+'))?;
            let mut parts = plus.strip_prefix('+')?.split(',');
            let start: usize = parts.next()?.parse().ok()?;
            let count: usize = match parts.next() {
                Some(n) => n.parse().ok()?,
                None => 1,
            };
            Some((start, start + count.max(1) - 1))
        })
        .collect()
}

/// The 1-based inclusive line ranges of every Python `def name` in `text`
/// (decorators included, the body ending where the indentation returns to the
/// def's level).
fn python_def_ranges(text: &str, name: &str) -> Vec<(usize, usize)> {
    let lines: Vec<&str> = text.lines().collect();
    let indent = |line: &str| line.len() - line.trim_start().len();
    let mut ranges = Vec::new();
    for (at, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        let is_def = ["def ", "async def "].iter().any(|kw| {
            trimmed
                .strip_prefix(kw)
                .and_then(|rest| rest.strip_prefix(name))
                .is_some_and(|rest| rest.starts_with('('))
        });
        if !is_def {
            continue;
        }
        let level = indent(line);
        let mut first = at;
        while first > 0 {
            let above = lines[first - 1];
            if indent(above) == level && above.trim_start().starts_with('@') {
                first -= 1;
            } else {
                break;
            }
        }
        let mut last = at;
        for (next, body) in lines.iter().enumerate().skip(at + 1) {
            if body.trim().is_empty() {
                continue;
            }
            if indent(body) <= level {
                break;
            }
            last = next;
        }
        ranges.push((first + 1, last + 1));
    }
    ranges
}

/// AP1: whether the diff's hunks in a Python file add or modify the test
/// `id` names. `None` when that cannot be told (not a Python test id, or the
/// test's definition is not in the file); the caller keeps the failure new.
fn test_changed_by_hunks(id: &str, file_text: &str, diff: &str) -> Option<bool> {
    let name = test_name_of_id(id)?;
    let ranges = python_def_ranges(file_text, &name);
    if ranges.is_empty() {
        return None;
    }
    let hunks = hunk_new_ranges(diff);
    Some(ranges.iter().any(|(first, last)| {
        hunks
            .iter()
            .any(|(start, end)| start <= last && end >= first)
    }))
}

/// [`test_changed_by_hunks`] for a failing `id` in a file of `change`, reading
/// the file and `git diff -U0 <base>` for it. A file that did not exist at the
/// base is entirely new (`Some(true)`); anything unreadable is `None`.
fn test_changed_by_diff(change: &ChangeSet, id: &str) -> Option<bool> {
    let file = change
        .files
        .iter()
        .filter(|f| id.starts_with(f.as_str()))
        .max_by_key(|f| f.len())?;
    if !file.ends_with(".py") {
        return None;
    }
    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .arg("-C")
            .arg(&change.root)
            .args(args)
            .output()
            .ok()
    };
    let at_base = git(&["cat-file", "-e", &format!("{}:{file}", change.base)])?;
    if !at_base.status.success() {
        return Some(true);
    }
    let diff = git(&["diff", "-U0", &change.base, "--", file])?;
    if !diff.status.success() {
        return None;
    }
    let text = std::fs::read_to_string(change.root.join(file)).ok()?;
    test_changed_by_hunks(id, &text, &String::from_utf8_lossy(&diff.stdout))
}

/// Re-run a failing genuine `check` once on the baseline and compare
/// ([`compare_failures`]). `elapsed` is how long the failing run took. A check
/// that took over [`DISCRIMINATION_MAX_CHECK_SECS`] is not re-run whole: only
/// its failing test ids are, in a [`FAILURE_BASELINE_SCOPED_SECS`] box (see
/// [`FAILURE_BASELINE_SCOPED_MAX_IDS`]); when the ids cannot be read or named to
/// the runner the comparison is not possible.
#[allow(clippy::too_many_arguments)]
async fn failure_baseline(
    check: &Check,
    dir: &Path,
    change: &ChangeSet,
    with_exit: Option<i32>,
    with_output: &str,
    elapsed: Duration,
    timeout_secs: u64,
    login_path: Option<&str>,
) -> FailureBaseline {
    let mut scoped: Option<Check> = None;
    if elapsed >= Duration::from_secs(DISCRIMINATION_MAX_CHECK_SECS) {
        let ids = failing_test_ids(with_output);
        if ids.len() <= FAILURE_BASELINE_SCOPED_MAX_IDS {
            scoped = scoped_rerun_check(check, &ids);
        }
        if scoped.is_none() {
            return FailureBaseline::Unavailable(format!(
                "Baseline comparison was not possible: the check took {}s and is not re-run on \
                 the baseline beyond {}s, and its failing tests could not be re-run on their own.",
                elapsed.as_secs(),
                DISCRIMINATION_MAX_CHECK_SECS
            ));
        }
    }
    let check = scoped.as_ref().unwrap_or(check);
    let budget = if scoped.is_some() {
        FAILURE_BASELINE_SCOPED_SECS
    } else {
        (elapsed.as_secs() * 2 + 10).min(DISCRIMINATION_MAX_CHECK_SECS * 2)
    };
    let budget = if timeout_secs > 0 {
        budget.min(timeout_secs)
    } else {
        budget
    };
    match run_check_on_baseline(check, dir, change, budget, login_path).await {
        Ok((outcome, _)) => {
            let touched = |id: &str| {
                change
                    .files
                    .iter()
                    .any(|file| id.starts_with(file.as_str()))
            };
            let test_changed = |id: &str| test_changed_by_diff(change, id);
            compare_failures_by_hunks(
                with_exit,
                with_output,
                &outcome,
                Some(dir),
                &touched,
                &test_changed,
            )
        }
        Err(why) => FailureBaseline::Unavailable(format!(
            "The baseline could not be run ({why}), so it is not known whether these failures \
             pre-date your change."
        )),
    }
}

impl FailureBaseline {
    /// The paragraph a FAIL message carries about the baseline comparison.
    fn comparison_note(&self) -> Option<String> {
        match self {
            FailureBaseline::PreExisting(_) => None,
            FailureBaseline::Mixed { new, old } => Some(format!(
                "Baseline comparison (this check was re-run once with your changed files \
                 restored): new with your change: {}. Already failing before your change: {} \
                 (not yours to fix).",
                listed_ids(new),
                listed_ids(old)
            )),
            FailureBaseline::AllNew { new } if new.is_empty() => Some(
                "Baseline comparison: this check passes with your changed files restored, so \
                 these failures are new with your change."
                    .to_string(),
            ),
            FailureBaseline::AllNew { new } => Some(format!(
                "Baseline comparison: none of these fail without your change; new with your \
                 change: {}.",
                listed_ids(new)
            )),
            FailureBaseline::Unavailable(note) => Some(note.clone()),
        }
    }
}

/// How a FAIL message opens its note when the baseline comparison could not
/// be made ([`FailureBaseline::Unavailable`]). A failure carrying one of these
/// is not evidence about the change: the check failed, but whether the change
/// caused it was never settled. 2026-09-29 (b8 forensics, pylint-7080 and
/// sympy-18211): both correct fixes were recorded as code failures on exactly
/// this note and never reached a reviewer.
const UNSETTLED_BASELINE_PHRASES: &[&str] = &[
    "Baseline comparison was not possible",
    "The baseline run did not finish in time",
    "The baseline run could not be started",
    "The baseline could not be run",
];

/// When `result` is a FAIL whose baseline comparison could not settle whether
/// the change caused it, the sentence saying why; `None` for every other
/// result (a pass, a failure with a settled comparison, a failure with no
/// comparison at all).
pub fn unsettled_failure_reason(result: &CallToolResult) -> Option<String> {
    if result.is_error != Some(true) {
        return None;
    }
    let text: String = result
        .content
        .iter()
        .filter_map(|c| c.as_text().map(|t| t.text.as_str()))
        .collect::<Vec<_>>()
        .join("\n");
    if !text.trim_start().starts_with("FAIL") {
        return None;
    }
    UNSETTLED_BASELINE_PHRASES.iter().find_map(|phrase| {
        let at = text.find(phrase)?;
        let sentence = text
            .get(at..)
            .and_then(|s| s.lines().next())
            .unwrap_or(phrase)
            .trim();
        Some(sentence.to_string())
    })
}

/// Runner flags that name WHICH tests run (a selector), so a command carrying
/// one is not a whole-suite run.
const SELECTOR_FLAGS: &[&str] = &[
    "-k",
    "-m",
    "-p",
    "--deselect",
    "--ignore",
    "--ignore-glob",
    "--lf",
    "--last-failed",
    "--pyargs",
    "--testPathPattern",
    "--test",
    "--lib",
    "--bin",
    "--package",
];

/// Whether `command` is a bare whole-suite test runner: `pytest`,
/// `python -m pytest -q`, `cargo test`, `npm test`, `go test ./...` with no
/// path, selector, module or test name. 2026-09-29 (b8 forensics,
/// pylint-7080): the coordinator's own bare `pytest` criterion ran 918 failures
/// in 125 s and was the check verification waited on, while the worker had
/// already proven the change with a scoped run. Compound commands are never
/// "bare": they name more than the runner.
pub fn is_bare_whole_suite_command(command: &str) -> bool {
    if command.contains(['&', ';', '|', '`', '$', '>', '<', '\n']) {
        return false;
    }
    let mut words: Vec<String> = shell_words(command);
    while words
        .first()
        .is_some_and(|w| w.contains('=') && !w.starts_with('-'))
    {
        words.remove(0);
    }
    // Launchers that only choose the interpreter or environment.
    loop {
        let Some(first) = words.first().map(|w| program_base(w)) else {
            return false;
        };
        let second = words.get(1).map(String::as_str);
        let launcher = match (first.as_str(), second) {
            ("uv" | "poetry" | "pipenv" | "pdm" | "hatch", Some("run")) => 2,
            ("bundle" | "pnpm", Some("exec")) => 2,
            ("npx" | "time" | "xvfb-run", _) => 1,
            (base, Some("-m")) if is_python_interpreter(base) => 2,
            _ => 0,
        };
        if launcher == 0 {
            break;
        }
        // `python -m pytest`: keep the module as the program.
        words = words.split_off(launcher);
    }
    let Some(program) = words.first().map(|w| program_base(w)) else {
        return false;
    };
    let rest = &words[1..];
    // Flags only, none of them a selector.
    let only_plain_flags = |args: &[String]| {
        args.iter().all(|a| {
            a.starts_with('-')
                && !SELECTOR_FLAGS
                    .iter()
                    .any(|f| a == f || a.starts_with(&format!("{f}=")))
                && !(a.starts_with("-k") && a.len() > 2)
        })
    };
    match program.as_str() {
        "pytest" | "py.test" | "jest" | "vitest" => only_plain_flags(rest),
        "cargo" => match rest.split_first() {
            Some((sub, args)) if sub == "test" => {
                let head: &[String] = args
                    .iter()
                    .position(|a| a == "--")
                    .map_or(args, |at| &args[..at]);
                only_plain_flags(head)
            }
            _ => false,
        },
        "go" => match rest.split_first() {
            Some((sub, args)) if sub == "test" => args.iter().all(|a| {
                a == "./..."
                    || (a.starts_with('-') && !a.starts_with("-run") && !a.starts_with("-skip"))
            }),
            _ => false,
        },
        "npm" | "yarn" | "pnpm" => {
            matches!(rest, [t] if t == "test")
                || matches!(rest, [r, t] if r == "run" && t == "test")
        }
        "tox" | "nox" => only_plain_flags(rest),
        "make" => matches!(rest, [t] if t == "test" || t == "check"),
        _ => false,
    }
}

/// Whether a scoped test `command` names something the diff touches: a path
/// word (optionally with a `::test` selector) equal to, inside or containing a
/// changed file, or whose test-file stem (`test_x`, `x_test`) matches a
/// changed file's stem. `changed` are repository-relative paths.
pub fn scoped_command_touches_changes(command: &str, changed: &[String]) -> bool {
    fn stem(path: &str) -> String {
        let file = path.rsplit('/').next().unwrap_or(path);
        let file = file.split('.').next().unwrap_or(file);
        let file = file.strip_prefix("test_").unwrap_or(file);
        let file = file.strip_suffix("_test").unwrap_or(file);
        file.to_string()
    }
    for word in shell_words(command) {
        if word.starts_with('-') {
            continue;
        }
        let path = word.split("::").next().unwrap_or(&word);
        let path = path.split('[').next().unwrap_or(path);
        let path = path.trim_start_matches("./").trim_end_matches('/');
        if path.is_empty() || path.contains(' ') {
            continue;
        }
        for file in changed {
            let dir_prefix = format!("{path}/");
            if file == path
                || file.ends_with(&format!("/{path}"))
                || path.ends_with(&format!("/{file}"))
                || file.starts_with(&dir_prefix)
                || (path.contains('/') || path.contains('.') || word.contains("::"))
                    && !stem(path).is_empty()
                    && stem(path) == stem(file)
            {
                return true;
            }
        }
    }
    false
}

/// Why a bare whole-suite acceptance command is dropped when a targeted one
/// stands beside it (AI4, b8 pylint-7080: a bare `pytest` criterion ran 918
/// failures in 125 s while a targeted check existed).
pub(crate) const WHOLE_SUITE_SUPERSEDED_REASON: &str =
    "whole-suite run superseded by a targeted check";

/// The advice a bare whole-suite acceptance command carries when it stands
/// alone: it stays, but the worker is told to scope it.
pub(crate) const WHOLE_SUITE_SCOPE_NOTE: &str = "scope it to the files you change";

/// The first targeted test command among `criteria`: a criterion command that
/// runs tests and is not a bare whole-suite run.
/// A targeted test command among `criteria` of the SAME ecosystem as `like`
/// (a Python suite is not superseded by a targeted Node check, or the other
/// way round — each ecosystem's checks stand on their own). With no
/// ecosystem readable from `like`, any targeted test command counts.
fn targeted_test_command(criteria: &[String], like: &str) -> Option<String> {
    let wanted = command_ecosystem(like);
    criteria.iter().find_map(|c| {
        let command = criterion_command(c)?;
        (!is_bare_whole_suite_command(&command)
            && install_build_or_test_kind(&command) == Some("test")
            && (wanted.is_none() || command_ecosystem(&command) == wanted))
            .then_some(command)
    })
}

/// Pure (AI4): why `criterion` is dropped because it is a bare whole-suite
/// command and `criteria` (all of them, this one included) also hold a
/// targeted test command; `None` to keep it. The reason is worded like
/// [`criterion_drop_reason`]'s, so the same dropped-criteria record and brief
/// line carry it.
pub(crate) fn whole_suite_superseded_reason(
    criterion: &str,
    criteria: &[String],
) -> Option<String> {
    let command = criterion_command(criterion)?;
    if !is_bare_whole_suite_command(&command) {
        return None;
    }
    let targeted = targeted_test_command(criteria, &command)?;
    Some(format!(
        "dropped: `{}`: {WHOLE_SUITE_SUPERSEDED_REASON} (`{}`)",
        shown_command(&command),
        shown_command(&targeted)
    ))
}

/// Pure (AI4): [`WHOLE_SUITE_SCOPE_NOTE`] when `criterion` is a bare
/// whole-suite command with no targeted test command beside it, else `None`.
pub(crate) fn whole_suite_scope_note(criterion: &str, criteria: &[String]) -> Option<&'static str> {
    let command = criterion_command(criterion)?;
    (is_bare_whole_suite_command(&command) && targeted_test_command(criteria, &command).is_none())
        .then_some(WHOLE_SUITE_SCOPE_NOTE)
}

/// A check that failed only on tests that fail on the baseline too.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreExistingFailures {
    /// How many failures pre-date the change (`ids.len()`, or the count a
    /// summary line stated when the runner's test names could not be read).
    pub count: usize,
    /// The failing test identifiers.
    #[serde(default)]
    pub ids: Vec<String>,
    /// Tests that fail on the baseline but pass with the change.
    #[serde(default)]
    pub fixed_by_change: Vec<String>,
    /// Which rule called them pre-existing (AP1), for the record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
    /// Lane V2: where the pre-existing set came from: `baseline_record` (the
    /// dispatch-time X1 record on the goal card) or `rerun` (the check re-run
    /// on the baseline); absent when none was needed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

impl PreExistingFailures {
    /// `2 test(s): a, b`, or the bare count when the names were not readable.
    fn describe(&self) -> String {
        if self.ids.is_empty() {
            format!(
                "{} failure(s) (counted from the summary line; the test names were not readable)",
                self.count
            )
        } else {
            listed_ids(&self.ids)
        }
    }

    /// What the record says about discrimination, in [`Discriminates`] terms.
    /// Only tests that fail on the baseline and pass now show the check tells
    /// the change apart; the same failures on both sides show nothing.
    fn discrimination(&self) -> (Discriminates, String) {
        if self.fixed_by_change.is_empty() {
            (
                Discriminates::No,
                format!(
                    "it fails the same {} failure(s) with the changed source files restored to \
                     the baseline; nothing was shown to differ",
                    self.count
                ),
            )
        } else {
            (
                Discriminates::Yes,
                format!(
                    "{} test(s) fail with the changed source files restored to the baseline and \
                     pass with the change: {}",
                    self.fixed_by_change.len(),
                    listed_ids(&self.fixed_by_change)
                ),
            )
        }
    }
}

/// A check cut off by its time box: NOT RUN, never a code failure.
/// `scope` says what was running; `wall_bound` whether the run's remaining
/// wall clock (not the configured timeout) set the box.
fn timed_out_result(
    check: &Check,
    timeout_secs: u64,
    scope: Option<&str>,
    wall_bound: bool,
) -> CallToolResult {
    let why = if wall_bound {
        format!(
            "the run's remaining wall clock, less the reserve kept for review and landing, \
             allowed {timeout_secs}s"
        )
    } else {
        format!("its time box is {timeout_secs}s")
    };
    let message = format!(
        "NOT RUN (timed_out) - `{}` did not finish and was stopped: {why}{}. This is not a code \
         failure and not a pass: nothing is known about the change from it. Run a narrower \
         check — the test file(s) that exercise the change, or a reproduction script.",
        check.label,
        scope.map(|s| format!(" ({s})")).unwrap_or_default()
    );
    observation(
        CallToolResult::success(vec![Content::text(message.clone()).with_priority(0.0)]),
        Some(&check.label),
        Some(TIMED_OUT_VERDICT),
        Some(&message),
        None,
    )
}

/// Nothing ran: the run's wall clock has no time left for a check beyond
/// the reserve for review and landing.
fn no_wall_time_result() -> CallToolResult {
    let message = "NOT RUN (timed_out) - the run's remaining wall clock is inside the reserve \
                   kept for review and landing, so no check was started. This is not a code \
                   failure. Commit what you have and finish."
        .to_string();
    observation(
        CallToolResult::success(vec![Content::text(message.clone()).with_priority(0.0)]),
        None,
        Some(TIMED_OUT_VERDICT),
        Some(&message),
        None,
    )
}

// ── 2026-09-29 (P4): which shell commands make files nobody wrote on purpose ─

/// A command line collapsed to one line and cut to the length a
/// classification detail quotes.
pub(crate) fn shown_command_line(command: &str) -> String {
    shown_command(command)
}

/// What kind of side-effect-producing command a worker's shell `command` is:
/// `"install"` (a package manager installing, adding or updating
/// dependencies), `"build"` (a build, bundle or compile step, or a
/// Makefile/justfile target), or `"test"` (a test runner) — read from the
/// same launcher unwrapping and rule tables as [`classify_command`]. `None`
/// for anything else: writing a file (`cat > f`, `cp`, `tee`), running a
/// script or generator, or a command the tables do not know. A file such a
/// command creates without naming it is a side effect, not a deliverable.
pub(crate) fn install_build_or_test_kind(command: &str) -> Option<&'static str> {
    command_side_effect_kind(command, 0)
}

fn command_side_effect_kind(command: &str, depth: usize) -> Option<&'static str> {
    if depth > MAX_CLASSIFY_DEPTH {
        return None;
    }
    let (stripped, _) = extract_heredocs(command);
    for segment in split_shell_segments(&stripped) {
        for piece in split_pipeline(&segment.text) {
            let text = piece
                .trim()
                .trim_start_matches(['(', '{'])
                .trim_end_matches([')', '}'])
                .trim();
            if text.is_empty() {
                continue;
            }
            let words = strip_redirections(shell_words(text));
            if let Some(kind) = words_side_effect_kind(words, depth) {
                return Some(kind);
            }
        }
    }
    None
}

fn words_side_effect_kind(words: Vec<String>, depth: usize) -> Option<&'static str> {
    let mut words = words;
    for _ in 0..8 {
        while words.first().is_some_and(|w| is_shell_assignment(w)) {
            words.remove(0);
        }
        match strip_wrapper(&words) {
            Some(rest) => words = rest,
            None => break,
        }
    }
    let first = words.first()?.clone();
    if !first.contains('/') && NEUTRAL_PROGRAMS.contains(&first.as_str()) {
        return None;
    }
    let mut program = program_base(&first);
    let mut args: Vec<String> = words[1..].to_vec();
    if SHELLS.contains(&program.as_str()) {
        let script = shell_c_script(&args)?;
        return command_side_effect_kind(&script, depth + 1);
    }
    if is_python_interpreter(&program) {
        let rest = skip_python_options(&args).to_vec();
        if rest.len() >= 2 && rest[0] == "-m" {
            program = rest[1].to_lowercase();
            args = rest[2..].to_vec();
        } else if rest.first().is_some_and(|s| s.ends_with("setup.py"))
            && rest.iter().skip(1).any(|a| {
                matches!(
                    a.as_str(),
                    "build"
                        | "build_ext"
                        | "install"
                        | "develop"
                        | "sdist"
                        | "bdist_wheel"
                        | "egg_info"
                )
            })
        {
            return Some("build");
        } else {
            return None;
        }
    }
    if NODE_PACKAGE_MANAGERS.contains(&program.as_str()) {
        let positionals: Vec<&String> = args.iter().filter(|a| !a.starts_with('-')).collect();
        let script = match positionals.first().map(|s| s.as_str()) {
            Some(
                "install" | "i" | "ci" | "add" | "update" | "up" | "upgrade" | "remove" | "rm"
                | "uninstall" | "prune" | "dedupe" | "link",
            ) => return Some("install"),
            None if program != "npm" => return Some("install"),
            Some("test" | "t" | "tst") => return Some("test"),
            Some("run" | "run-script") => positionals.get(1).map(|s| s.to_lowercase()),
            Some(other) if program != "npm" => Some(other.to_lowercase()),
            _ => None,
        }?;
        if ["test", "spec", "e2e", "jest", "vitest", "mocha"]
            .iter()
            .any(|k| script.contains(k))
        {
            return Some("test");
        }
        if ["build", "compile", "bundle", "dist", "prepare", "prepack"]
            .iter()
            .any(|k| script.contains(k))
        {
            return Some("build");
        }
        return None;
    }
    if matches!(
        program.as_str(),
        "make" | "just" | "task" | "cmake" | "ninja"
    ) {
        return Some("build");
    }
    for table in COMMAND_RULE_TABLES {
        for rule in *table {
            if !rule.programs.contains(&program.as_str()) || !rule.args.matches(&args) {
                continue;
            }
            let what = rule.what;
            if what.contains("install") {
                return Some("install");
            }
            if what.contains("runs the tests") || what.contains("test target") {
                return Some("test");
            }
            if what.contains("build") || what.contains("compil") || what.contains("bundl") {
                return Some("build");
            }
            return None;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use rmcp::model::RawContent;
    use serde_json::json;

    #[test]
    fn reproducer_signal_in_snippet_never_establishes_a_comparison() {
        let interrupted = || {
            reproducer_side(CheckOutcome::Failed {
                exit_code: None,
                output: "AssertionError: partial output before termination".to_string(),
            })
        };
        let passed = || {
            reproducer_side(CheckOutcome::Passed {
                output: "passed".to_string(),
            })
        };
        let failed = || {
            reproducer_side(CheckOutcome::Failed {
                exit_code: Some(1),
                output: "AssertionError".to_string(),
            })
        };
        for (baseline, current) in [(interrupted(), passed()), (failed(), interrupted())] {
            let direct =
                judge_reproducer_runs(SnippetLang::Python, baseline.clone(), current.clone());
            let runner =
                judge_runner_reproducer_runs(SnippetLang::Python, "pytest", baseline, current);
            assert_eq!(
                direct.status,
                super::super::issue_observable::IssueReproducerStatus::NotRun
            );
            assert_eq!(
                runner.status,
                super::super::issue_observable::IssueReproducerStatus::NotRun
            );
        }
        assert!(matches!(
            failed(),
            ReproducerSide::Completed { ok: false, .. }
        ));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn reproducer_signal_native_runner_keeps_termination_out_of_failure_proof() {
        let dir = tempfile::tempdir().unwrap();
        let outcome = run_check(
            &Check::direct("/bin/sh", &["-c", "kill -TERM $$"]),
            dir.path(),
            5,
            None,
        )
        .await;
        assert!(
            matches!(
                &outcome,
                CheckOutcome::Failed {
                    exit_code: None,
                    ..
                }
            ),
            "the native runner must retain signal termination without inventing an exit code"
        );
        let CheckOutcome::Failed { exit_code, output } = outcome else {
            unreachable!()
        };
        let generated = generated_observation(CheckOutcome::Failed {
            exit_code,
            output: output.clone(),
        });
        assert!(matches!(
            crate::agents::platform_extensions::reproduce_step::classify_run(
                &generated,
                crate::agents::platform_extensions::reproduce_step::Lang::Python,
                None,
            ),
            crate::agents::platform_extensions::reproduce_step::RunClass::NoResult(_)
        ));
        assert!(matches!(
            reproducer_side(CheckOutcome::Failed { exit_code, output }),
            ReproducerSide::Unusable(_)
        ));
    }

    fn text_of(result: &CallToolResult) -> &str {
        match &result.content[0].raw {
            RawContent::Text(text) => &text.text,
            _ => panic!("expected text content"),
        }
    }

    #[test]
    fn verifier_results_carry_authoritative_structured_observations() {
        let result = pass_result(
            &[Check::direct("cargo", &["test"])],
            &["test result: ok. 3 passed; 0 failed; 0 ignored".to_string()],
            Path::new("."),
        );
        let observation: VerificationObservation =
            serde_json::from_value(result.structured_content.unwrap()).unwrap();
        assert_eq!(observation.kind, VERIFICATION_OBSERVATION_KIND);
        assert_eq!(observation.command.as_deref(), Some("cargo test"));
        assert_eq!(observation.verdict.as_deref(), Some("pass"));
        assert!(observation
            .evidence
            .as_deref()
            .is_some_and(|e| e.contains("PASS")));
        assert_eq!(
            observation.vacuous_reason, None,
            "a real pass with 3 tests run must not be flagged vacuous"
        );

        let failed = fail_result(
            &Check::direct("cargo", &["test"]),
            Some(101),
            "error: test failed",
        );
        let observation: VerificationObservation =
            serde_json::from_value(failed.structured_content.unwrap()).unwrap();
        assert_eq!(observation.verdict.as_deref(), Some("fail"));
        assert_eq!(observation.command.as_deref(), Some("cargo test"));
        assert_eq!(observation.evidence.as_deref(), Some("error: test failed"));
    }

    // ── X-verify-2: vacuous passes ─────────────────────────────────────────

    /// The gap this closes: a pass whose only check was a syntax-only smoke
    /// (`py_compile`) used to be indistinguishable, on the wire, from a real
    /// test pass — `is_authoritative_pass` (and every consumer that trusted
    /// it, e.g. `after_turn::scan_verify_positions`) would advance past it.
    #[test]
    #[serial_test::serial(receipts_global_registry)]
    fn a_smoke_only_pass_is_authoritative_but_flagged_vacuous() {
        let result = pass_result(
            &[Check::direct_owned(
                "python3",
                vec![
                    "-m".to_string(),
                    "py_compile".to_string(),
                    "a.py".to_string(),
                ],
            )
            .smoke_only()],
            &[String::new()],
            Path::new("."),
        );
        assert!(
            is_authoritative_pass(&result),
            "a smoke check still reports a real, structured pass"
        );
        let reason = vacuous_pass_reason(&result);
        assert!(
            reason.as_deref().is_some_and(|r| r.contains("smoke")),
            "expected a smoke-labelled vacuous reason, got {reason:?}"
        );
    }

    /// R21c: `no_checks_result` used to report `verdict: "pass"` with a
    /// vacuous reason attached — an authoritative pass by
    /// `is_authoritative_pass`'s own definition, just one flagged vacuous.
    /// That was the defect (M23 dschat fizzbuzz): verify CLAIMING a pass with
    /// zero checks run. It is now neither a pass nor a fail — see
    /// [`NO_CHECKS_VERDICT`].
    #[test]
    fn a_no_checks_result_honestly_reports_neither_pass_nor_fail() {
        let result = no_checks_result("nothing to run yet.");
        assert!(
            !is_authoritative_pass(&result),
            "zero checks ran — this must never read as an authoritative pass"
        );
        assert!(
            !is_genuine_pass(&result),
            "and therefore never as a genuine one either"
        );
        assert_eq!(
            vacuous_pass_reason(&result),
            None,
            "a vacuous pass is verify CLAIMING a pass with nothing run — NO CHECKS never claims \
             a pass at all, so it must not be counted as one"
        );
        let observation: VerificationObservation =
            serde_json::from_value(result.structured_content.clone().unwrap()).unwrap();
        assert_eq!(observation.verdict.as_deref(), Some(NO_CHECKS_VERDICT));
        assert_eq!(
            observation.vacuous_reason, None,
            "vacuous_reason is defined only for a verdict of pass"
        );
        // NOT a failure either — the loop guard and the model must not chase
        // a phantom failure on a fresh scaffold.
        assert_eq!(result.is_error, Some(false));
    }

    #[test]
    #[serial_test::serial(receipts_global_registry)]
    fn a_real_test_run_reporting_zero_tests_is_vacuous() {
        let result = pass_result(
            &[Check::direct("cargo", &["test"])],
            &["test result: ok. 0 passed; 0 failed; 0 ignored".to_string()],
            Path::new("."),
        );
        assert!(is_authoritative_pass(&result));
        let reason = vacuous_pass_reason(&result);
        assert!(
            reason.as_deref().is_some_and(|r| r.contains("zero tests")),
            "expected a zero-tests vacuous reason, got {reason:?}"
        );
    }

    #[test]
    fn a_real_multi_test_run_is_not_vacuous() {
        let result = pass_result(
            &[Check::direct("cargo", &["test"])],
            &["test result: ok. 120 passed; 0 failed; 0 ignored".to_string()],
            Path::new("."),
        );
        assert_eq!(
            vacuous_pass_reason(&result),
            None,
            "'120 passed' must never be misread as '0 passed'"
        );
    }

    // ── Y10a: the multi-target counter-marker ──────────────────────────────

    /// The M15 regression this closes, verbatim from the fx10 worker's own
    /// `cargo test` output: a crate with six real passing tests and an empty
    /// doc-test target. `ZERO_TESTS_RE` matched the doc-test block's
    /// `0 passed`, so verify stamped `vacuous` on a genuine pass, the goal was
    /// held, and fx03/fx10 (and zai fx01) failed on it.
    #[test]
    fn a_cargo_run_with_an_empty_doc_test_target_is_not_vacuous() {
        let output = "\
running 6 tests
test coupons::tests::trims ... ok
test result: ok. 6 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out

   Doc-tests bench_rs

running 0 tests

test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out
";
        let result = pass_result(
            &[Check::direct("cargo", &["test"])],
            &[output.to_string()],
            Path::new("."),
        );
        assert!(is_authoritative_pass(&result));
        assert_eq!(
            vacuous_pass_reason(&result),
            None,
            "6 real passing tests beside an empty doc-test target is a genuine pass"
        );
        assert!(
            is_genuine_pass(&result),
            "the goal engine must be able to land this verdict"
        );
    }

    /// The other half of the same regression: with nothing but zero-count
    /// blocks, the marker must still fire.
    #[test]
    #[serial_test::serial(receipts_global_registry)]
    fn a_cargo_run_with_only_empty_targets_is_still_vacuous() {
        let output = "\
running 0 tests

test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out

   Doc-tests bench_rs

running 0 tests

test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out
";
        let result = pass_result(
            &[Check::direct("cargo", &["test"])],
            &[output.to_string()],
            Path::new("."),
        );
        let reason = vacuous_pass_reason(&result);
        assert!(
            reason.as_deref().is_some_and(|r| r.contains("zero tests")),
            "an all-empty cargo run is still vacuous, got {reason:?}"
        );
    }

    /// Separate checks, separate output strings: the counter-marker is scanned
    /// over the same joined output the zero marker is, so a real `cargo test`
    /// beside a clippy run that happens to print `0 passed` still counts.
    #[test]
    fn the_counter_marker_is_scanned_across_all_check_outputs() {
        let result = pass_result(
            &[
                Check::direct("cargo", &["test"]),
                Check::direct("cargo", &["test", "--doc"]),
            ],
            &[
                "test result: ok. 6 passed; 0 failed; 0 ignored".to_string(),
                "test result: ok. 0 passed; 0 failed; 0 ignored".to_string(),
            ],
            Path::new("."),
        );
        assert_eq!(vacuous_pass_reason(&result), None);
    }

    /// pytest and jest keep their existing behaviour in both directions: a
    /// genuine run is not vacuous, an empty collection still is.
    #[test]
    #[serial_test::serial(receipts_global_registry)]
    fn pytest_and_jest_equivalents_are_unchanged_by_the_counter_marker() {
        for genuine in [
            "===== 12 passed, 1 skipped in 0.42s =====",
            "Tests:       3 passed, 3 total\nSnapshots:   0 total",
        ] {
            let result = pass_result(
                &[Check::direct("pytest", &["-q"])],
                &[genuine.to_string()],
                Path::new("."),
            );
            assert_eq!(
                vacuous_pass_reason(&result),
                None,
                "a genuine run must not be vacuous: {genuine:?}"
            );
        }
        for empty in [
            "collected 0 items\n\n===== no tests ran in 0.01s =====",
            "No tests found, exiting with code 0\nNo test files",
            "===== 0 passed in 0.01s =====",
        ] {
            let result = pass_result(
                &[Check::direct("pytest", &["-q"])],
                &[empty.to_string()],
                Path::new("."),
            );
            assert!(
                vacuous_pass_reason(&result).is_some(),
                "an empty run must stay vacuous: {empty:?}"
            );
        }
    }

    #[test]
    fn nonzero_marker_matches_only_real_counts() {
        for text in [
            "test result: ok. 6 passed; 0 failed",
            "running 6 tests",
            "running 1 test",
            "12 passed, 1 skipped",
        ] {
            assert!(
                nonzero_test_marker(text).is_some(),
                "expected a counter-marker in {text:?}"
            );
        }
        for text in [
            "test result: ok. 0 passed; 0 failed",
            "running 0 tests",
            "collected 0 items",
            "no tests ran",
        ] {
            assert!(
                nonzero_test_marker(text).is_none(),
                "must not claim tests ran in {text:?}"
            );
        }
    }

    #[test]
    fn a_failing_result_is_never_reported_as_vacuous() {
        // Vacuousness is a property of a PASS; a failure is handled by the
        // ordinary verify-loop guard and must not also be flagged vacuous.
        let failed = fail_result(&Check::direct("cargo", &["test"]), Some(1), "0 passed");
        assert!(!is_authoritative_pass(&failed));
        assert_eq!(vacuous_pass_reason(&failed), None);
    }

    // ── G5 finding 1: the shared genuine-pass predicate ─────────────────────

    #[test]
    #[serial_test::serial(receipts_global_registry)]
    fn is_genuine_pass_rejects_a_smoke_only_pass() {
        let result = pass_result(
            &[Check::direct_owned(
                "python3",
                vec![
                    "-m".to_string(),
                    "py_compile".to_string(),
                    "a.py".to_string(),
                ],
            )
            .smoke_only()],
            &[String::new()],
            Path::new("."),
        );
        assert!(
            is_authoritative_pass(&result),
            "the underlying wire result is still an authoritative pass"
        );
        assert!(
            !is_genuine_pass(&result),
            "a smoke-only pass must never read as a genuine, actionable pass"
        );
    }

    #[test]
    #[serial_test::serial(receipts_global_registry)]
    fn is_genuine_pass_rejects_a_zero_tests_pass() {
        let result = pass_result(
            &[Check::direct("cargo", &["test"])],
            &["test result: ok. 0 passed; 0 failed; 0 ignored".to_string()],
            Path::new("."),
        );
        assert!(!is_genuine_pass(&result));
    }

    #[test]
    fn is_genuine_pass_accepts_a_real_multi_test_pass() {
        let result = pass_result(
            &[Check::direct("cargo", &["test"])],
            &["test result: ok. 120 passed; 0 failed; 0 ignored".to_string()],
            Path::new("."),
        );
        assert!(is_genuine_pass(&result));
    }

    #[test]
    fn is_genuine_pass_rejects_a_failure() {
        let failed = fail_result(&Check::direct("cargo", &["test"]), Some(1), "boom");
        assert!(!is_genuine_pass(&failed));
    }

    #[test]
    fn zero_tests_marker_matches_common_runner_phrasings() {
        for text in [
            "test result: ok. 0 passed; 0 failed; 0 ignored",
            "No tests ran in 0.01s",
            "no test files",
            "Ran 0 tests in 0.000s",
            "collected 0 items",
            "0 examples, 0 failures",
        ] {
            assert!(
                zero_test_marker(text).is_some(),
                "expected a match in {text:?}"
            );
        }
    }

    #[test]
    fn zero_tests_marker_does_not_false_positive_on_a_larger_count() {
        for text in [
            "test result: ok. 120 passed; 0 failed",
            "20 passed, 1 failed",
            "ran 10 tests",
        ] {
            assert!(
                zero_test_marker(text).is_none(),
                "must not match a non-zero count in {text:?}"
            );
        }
    }

    // ── Y10e: a committed goal branch still has a change set ───────────────

    /// `git -C dir <args>`, panicking with the real stderr so a fixture that
    /// fails to build says why.
    fn git_y10e(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .expect("git must be on PATH for this test");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// A repo seeded exactly like a bench fixture: one commit on `main`, then
    /// a `goal/<session>` branch carrying the worker's committed change and a
    /// CLEAN working tree — the state every M15 worker was in when it called
    /// `verify` right after committing.
    fn y10e_committed_goal_branch() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        // Canonicalize: `git rev-parse --show-toplevel` resolves symlinks
        // (/var → /private/var on macOS) and `git_changes_under` compares the
        // two, so the fixture must hand back the resolved path.
        let dir = tmp.path().canonicalize().unwrap();
        let dir = dir.as_path();
        git_y10e(dir, &["init", "-b", "main"]);
        git_y10e(dir, &["config", "user.email", "t@example.com"]);
        git_y10e(dir, &["config", "user.name", "T"]);
        git_y10e(dir, &["config", "commit.gpgsign", "false"]);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("Cargo.toml"), "[package]\nname = \"fx\"\n").unwrap();
        std::fs::write(dir.join("src/lib.rs"), "pub fn a() {}\n").unwrap();
        git_y10e(dir, &["add", "-A"]);
        git_y10e(dir, &["commit", "-m", "seed"]);

        git_y10e(dir, &["checkout", "-b", "goal/session-1"]);
        std::fs::write(dir.join("src/coupons.rs"), "pub fn trim() {}\n").unwrap();
        git_y10e(dir, &["add", "-A"]);
        git_y10e(dir, &["commit", "-m", "worker: add coupons"]);
        let resolved = dir.to_path_buf();
        (tmp, resolved)
    }

    /// The M15 regression: with the work COMMITTED the working tree is clean,
    /// so `diff HEAD` + `ls-files --others` return nothing and verify answered
    /// "no changed files were found under this verification path". fx05, fx08,
    /// fx09 and fx10 each burned a turn on it. The branch's fork point still
    /// knows what this goal changed.
    #[test]
    fn a_committed_goal_branch_still_reports_its_changed_files() {
        let (_tmp, dir) = y10e_committed_goal_branch();
        let dir = dir.as_path();

        assert_eq!(
            git_y10e(dir, &["status", "--porcelain"]),
            "",
            "the fixture's working tree must be clean, or it proves nothing"
        );

        let changes = git_changes_under(dir).expect("the repo resolves").paths;
        assert_eq!(
            changes,
            vec!["src/coupons.rs".to_string()],
            "a committed goal branch must still describe what it changed"
        );
    }

    /// The narrowing that follows: because the change set is no longer empty,
    /// `select_checks` infers a real scoped Rust check instead of NO CHECKS.
    #[test]
    fn a_committed_goal_branch_infers_a_real_check_instead_of_no_checks() {
        let (_tmp, dir) = y10e_committed_goal_branch();
        let outcome = select_checks(
            dir.as_path(),
            VerificationScope::Auto,
            VerificationRisk::Low,
            None,
        )
        .expect("auto scope must not error on an all-Rust change set");
        match outcome {
            DetectOutcome::Checks(checks) => assert!(
                checks.iter().any(|check| check.label.starts_with("cargo ")),
                "expected a Cargo check, got {:?}",
                checks.iter().map(|c| &c.label).collect::<Vec<_>>()
            ),
            other => panic!("expected runnable checks, got {other:?}"),
        }
    }

    #[test]
    fn select_checks_uses_fork_point_with_only_untracked_non_rust_files() {
        let (_tmp, dir) = y10e_committed_goal_branch();
        std::fs::write(dir.join("runner.sh"), "exit 0\n").unwrap();
        std::fs::create_dir(dir.join("scratch")).unwrap();
        std::fs::write(dir.join("scratch/result.json"), "{}\n").unwrap();
        assert_eq!(
            git_changes_under(&dir).unwrap().paths,
            vec!["runner.sh".to_string(), "scratch/result.json".to_string()]
        );
        assert_eq!(
            select_checks(&dir, VerificationScope::Auto, VerificationRisk::Low, None).unwrap(),
            DetectOutcome::Checks(vec![Check::direct("cargo", &["test", "-p", "fx"])])
        );
        // Explicit caller scope remains authoritative even on this branch.
        let supplied = ["runner.sh".to_string()];
        assert!(matches!(
            select_checks(
                &dir,
                VerificationScope::Auto,
                VerificationRisk::Low,
                Some(&supplied),
            )
            .unwrap(),
            DetectOutcome::NoChecksConfigured(_)
        ));
    }

    #[test]
    fn select_checks_uses_fork_point_with_docs_and_script_only() {
        let (_tmp, dir) = y10e_committed_goal_branch();
        std::fs::write(dir.join("src/lib.rs"), "pub fn a() {}\npub fn b() {}\n").unwrap();
        git_y10e(&dir, &["add", "src/lib.rs"]);
        git_y10e(&dir, &["commit", "-m", "worker: update lib"]);
        std::fs::write(dir.join("README.md"), "# Fixture\n").unwrap();
        std::fs::write(dir.join("oracle_check.sh"), "exit 0\n").unwrap();
        assert_eq!(
            git_changes_under(&dir).unwrap().paths,
            vec!["README.md".to_string(), "oracle_check.sh".to_string()]
        );
        assert_eq!(
            select_checks(&dir, VerificationScope::Auto, VerificationRisk::Low, None).unwrap(),
            DetectOutcome::Checks(vec![Check::direct("cargo", &["test", "-p", "fx"])])
        );
    }

    #[test]
    fn git_changes_retains_subdirectory_context_for_fork_point() {
        let (_tmp, dir) = y10e_committed_goal_branch();
        std::fs::write(dir.join("src/oracle_check.sh"), "exit 0\n").unwrap();
        let changes = git_changes_under(&dir.join("src")).unwrap();
        assert_eq!(changes.root, dir);
        assert_eq!(changes.relative_dir, PathBuf::from("src"));
        assert_eq!(changes.paths, vec!["src/oracle_check.sh".to_string()]);
        assert_eq!(
            changes_since_branch_fork_point(&changes.root, &changes.relative_dir),
            Some(vec!["src/coupons.rs".to_string()])
        );
    }

    #[test]
    fn select_checks_keeps_untracked_new_rust_source() {
        let (_tmp, dir) = y10e_committed_goal_branch();
        std::fs::write(dir.join("src/new.rs"), "pub fn new() {}\n").unwrap();
        assert_eq!(
            git_changes_under(&dir).unwrap().paths,
            vec!["src/new.rs".to_string()]
        );
        assert_eq!(
            select_checks(&dir, VerificationScope::Auto, VerificationRisk::Low, None).unwrap(),
            DetectOutcome::Checks(vec![Check::direct("cargo", &["test", "-p", "fx"])])
        );
    }

    #[test]
    fn select_checks_with_no_changes_anywhere_still_has_no_checks() {
        let (_tmp, dir) = y10e_committed_goal_branch();
        git_y10e(&dir, &["checkout", "main"]);
        assert_eq!(git_changes_under(&dir).unwrap().paths, Vec::<String>::new());
        assert!(matches!(
            select_checks(&dir, VerificationScope::Auto, VerificationRisk::Low, None).unwrap(),
            DetectOutcome::NoChecksConfigured(reason) if reason.contains("no changed files")
        ));
        std::fs::write(dir.join("runner.sh"), "exit 0\n").unwrap();
        assert!(matches!(
            select_checks(&dir, VerificationScope::Auto, VerificationRisk::Low, None).unwrap(),
            DetectOutcome::NoChecksConfigured(reason) if reason.contains("not Rust")
        ));
    }

    /// The fallback must stay a FALLBACK: while there is uncommitted work, the
    /// working tree is still the answer — widening to the fork point there
    /// would silently broaden every ordinary verify call.
    #[test]
    fn uncommitted_work_still_wins_over_the_fork_point() {
        let (_tmp, dir) = y10e_committed_goal_branch();
        let dir = dir.as_path();
        std::fs::write(dir.join("src/lib.rs"), "pub fn a() {}\npub fn b() {}\n").unwrap();

        let changes = git_changes_under(dir).expect("the repo resolves").paths;
        assert_eq!(
            changes,
            vec!["src/lib.rs".to_string()],
            "with a dirty tree the working-tree scan must be untouched by Y10e"
        );
    }

    /// A branch with nothing unique to it (the trunk itself, clean) has no
    /// fork point to widen to, and must keep answering "nothing changed"
    /// rather than diffing its whole history.
    #[test]
    fn a_clean_trunk_has_no_fork_point_to_widen_to() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().canonicalize().unwrap();
        let dir = dir.as_path();
        git_y10e(dir, &["init", "-b", "main"]);
        git_y10e(dir, &["config", "user.email", "t@example.com"]);
        git_y10e(dir, &["config", "user.name", "T"]);
        git_y10e(dir, &["config", "commit.gpgsign", "false"]);
        std::fs::write(dir.join("a.rs"), "// seed\n").unwrap();
        git_y10e(dir, &["add", "-A"]);
        git_y10e(dir, &["commit", "-m", "seed"]);

        assert!(
            branch_fork_point(dir).is_none(),
            "a single root commit has no parent to diff against"
        );
        assert_eq!(git_changes_under(dir).unwrap().paths, Vec::<String>::new());
    }

    /// R54a (A51 analysis, "branch_fork_point"): the A51 Run 2 defect,
    /// reproduced directly. A goal redispatched twice leaves BOTH prior
    /// attempts' `goal/<session>` branches alive (Y16b never deletes them),
    /// each a parent of the next; the final attempt's only new commit is an
    /// empty checkpoint. Before this lane, `--branches` counted
    /// `goal/s1`/`goal/s2` as "already covering" their own commits, so the
    /// verified diff narrowed to just the empty checkpoint (`git_changes_
    /// under` reporting no changed files at all). After it, the fork point
    /// is measured against trunk (`main`) via `merge-base`, so the diff
    /// spans every commit since trunk — both real attempts' work, not just
    /// the last one's no-op commit.
    #[test]
    fn fork_point_spans_every_commit_since_trunk_despite_live_sibling_attempt_branches() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().canonicalize().unwrap();
        let dir = dir.as_path();
        git_y10e(dir, &["init", "-b", "main"]);
        git_y10e(dir, &["config", "user.email", "t@example.com"]);
        git_y10e(dir, &["config", "user.name", "T"]);
        git_y10e(dir, &["config", "commit.gpgsign", "false"]);
        std::fs::write(dir.join("a.rs"), "// seed\n").unwrap();
        git_y10e(dir, &["add", "-A"]);
        git_y10e(dir, &["commit", "-m", "seed"]);
        let seed = git_y10e(dir, &["rev-parse", "HEAD"]).trim().to_string();

        // Attempt 1, still alive as `goal/s1`.
        git_y10e(dir, &["checkout", "-q", "-b", "goal/s1"]);
        std::fs::write(dir.join("b.rs"), "pub fn one() {}\n").unwrap();
        git_y10e(dir, &["add", "-A"]);
        git_y10e(dir, &["commit", "-m", "attempt 1"]);

        // Attempt 2, redispatched from attempt 1's tip, still alive as `goal/s2`.
        git_y10e(dir, &["checkout", "-q", "-b", "goal/s2"]);
        std::fs::write(dir.join("c.rs"), "pub fn two() {}\n").unwrap();
        git_y10e(dir, &["add", "-A"]);
        git_y10e(dir, &["commit", "-m", "attempt 2"]);

        // Attempt 3, the current goal worktree: an empty checkpoint commit
        // on top of real earlier progress.
        git_y10e(dir, &["checkout", "-q", "-b", "goal/s3"]);
        git_y10e(dir, &["commit", "--allow-empty", "-m", "checkpoint"]);

        assert_eq!(
            branch_fork_point(dir).as_deref(),
            Some(seed.as_str()),
            "the fork point must be trunk-relative (merge-base with main), \
             not narrowed by goal/s1 and goal/s2 still existing"
        );
        let mut changed = changes_since_branch_fork_point(dir, Path::new("")).unwrap();
        changed.sort();
        assert_eq!(
            changed,
            vec!["b.rs".to_string(), "c.rs".to_string()],
            "the verified diff must span every commit since trunk, not just \
             attempt 3's empty checkpoint"
        );
        assert_eq!(
            git_changes_under(dir).unwrap().paths,
            vec!["b.rs".to_string(), "c.rs".to_string()],
            "select_checks must see both attempts' real work, never NO CHECKS"
        );
    }

    /// Unwrap a detection that must have produced runnable checks.
    fn checks_of(dir: &Path) -> Vec<Check> {
        match detect_checks(dir) {
            Ok(DetectOutcome::Checks(checks)) => checks,
            other => panic!("expected runnable checks, got {other:?}"),
        }
    }

    /// Lane R64a: like [`checks_of`], but with a login-shell PATH — for
    /// exercising [`pytest_importable`]'s probe deterministically against a
    /// fake `python3` on a temp-dir PATH, never the real ambient environment
    /// (whether this machine happens to have `pytest` installed must not
    /// change what a unit test asserts).
    #[cfg(not(windows))]
    fn checks_of_with_login_path(dir: &Path, login_path: &str) -> Vec<Check> {
        match detect_checks_with_login_path(dir, Some(login_path)) {
            Ok(DetectOutcome::Checks(checks)) => checks,
            other => panic!("expected runnable checks, got {other:?}"),
        }
    }

    /// Lane R64a: a fake `python3` on its own temp-dir `bin/`, returned as a
    /// login-shell PATH string — deterministic, no process-global state, and
    /// independent of whether pytest is actually installed on the machine
    /// running this test. `pytest_version_exit` is the exit code the fake
    /// gives `python3 -m pytest --version` (0 = importable, non-zero = not);
    /// every other invocation exits 0 and does nothing, since only the
    /// availability probe ever runs during detection.
    #[cfg(not(windows))]
    fn fake_python3_login_path(root: &Path, pytest_version_exit: u8) -> String {
        use std::os::unix::fs::PermissionsExt;

        let bin_dir = root.join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let script = format!(
            "#!/bin/sh\nif [ \"$1\" = \"-m\" ] && [ \"$2\" = \"pytest\" ]; then\n  exit {pytest_version_exit}\nfi\nexit 0\n"
        );
        let bin_path = bin_dir.join("python3");
        std::fs::write(&bin_path, script).unwrap();
        let mut perms = std::fs::metadata(&bin_path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&bin_path, perms).unwrap();
        bin_dir.to_string_lossy().into_owned()
    }

    // ── Detection → the correct check command ──

    #[test]
    fn shell_check_names_the_missing_program_not_the_shell() {
        // A local harness run was told "`shell` was not found on PATH, so `npm
        // run test` could not run. Install it" — there is no program called
        // `shell`, and the advice was unfollowable.
        assert_eq!(Check::shell("npm run test").program_name(), "npm");
        assert_eq!(Check::shell("cargo test --lib").program_name(), "cargo");
    }

    #[test]
    fn detects_rust() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("Cargo.toml"), "[package]\nname = \"x\"").unwrap();
        assert_eq!(
            checks_of(dir.path()),
            vec![Check::direct("cargo", &["test"])]
        );
    }

    #[test]
    fn detect_check_labels_matches_detect_checks_for_rust() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("Cargo.toml"), "[package]\nname = \"x\"").unwrap();
        assert_eq!(detect_check_labels(dir.path()), vec!["cargo test"]);
    }

    /// Lane V1 (b12): a Django-shaped checkout, `package.json` + `setup.py` +
    /// `tests/runtests.py`, no pytest marker.
    fn v1_django_shaped_dir() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("tests")).unwrap();
        std::fs::write(root.join("package.json"), r#"{"scripts":{"test":"grunt"}}"#).unwrap();
        std::fs::write(root.join("setup.py"), "").unwrap();
        std::fs::write(root.join("tests/runtests.py"), "").unwrap();
        dir
    }

    #[test]
    fn v1_a_mixed_repo_detects_both_families_node_first() {
        let dir = v1_django_shaped_dir();
        let labels = detect_check_labels(dir.path());
        assert!(labels.len() >= 2, "{labels:?}");
        assert!(
            labels[0].contains("npm") || labels[0].contains("test"),
            "{labels:?}"
        );
        assert_eq!(labels.last().unwrap(), "python tests/runtests.py");
    }

    #[test]
    fn v1_a_mixed_repo_with_a_pytest_marker_gets_pytest() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("package.json"), r#"{"scripts":{"test":"jest"}}"#).unwrap();
        std::fs::write(root.join("setup.py"), "").unwrap();
        std::fs::write(root.join("pytest.ini"), "[pytest]\n").unwrap();
        let labels = detect_check_labels(root);
        assert_eq!(labels.last().unwrap(), "pytest");
    }

    #[test]
    fn v1_a_node_only_repo_gets_no_python_check() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("package.json"),
            r#"{"scripts":{"test":"jest"}}"#,
        )
        .unwrap();
        let labels = detect_check_labels(dir.path());
        assert!(
            labels
                .iter()
                .all(|l| !l.contains("python") && l != "pytest"),
            "{labels:?}"
        );
    }

    #[test]
    fn v1_a_python_repo_with_runtests_and_no_pytest_gets_runtests() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("tests")).unwrap();
        std::fs::write(dir.path().join("setup.py"), "").unwrap();
        std::fs::write(dir.path().join("tests/runtests.py"), "").unwrap();
        assert_eq!(
            detect_check_labels(dir.path()),
            vec!["python tests/runtests.py"]
        );
        // The per-ecosystem detection agrees.
        let changed: std::collections::BTreeSet<Ecosystem> = [Ecosystem::Python].into();
        match detect_checks_for_ecosystems(dir.path(), &changed, None).unwrap() {
            DetectOutcome::Checks(checks) => {
                assert_eq!(
                    checks,
                    vec![Check::direct("python", &["tests/runtests.py"])]
                )
            }
            other => panic!("expected checks, got {other:?}"),
        }
    }

    #[test]
    fn detect_check_labels_is_empty_for_an_undetectable_project() {
        let dir = tempfile::tempdir().unwrap();
        assert!(detect_check_labels(dir.path()).is_empty());
    }

    #[test]
    fn auto_docs_scope_uses_deterministic_diff_check_without_cargo() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("Cargo.toml"), "[package]\nname = \"x\"").unwrap();
        std::fs::create_dir(dir.path().join("docs")).unwrap();
        std::fs::write(dir.path().join("docs/guide.md"), "# Guide\n").unwrap();
        std::fs::write(dir.path().join("README.md"), "# Readme\n").unwrap();
        let changes = ["docs/guide.md".to_string(), "README.md".to_string()];
        assert_eq!(
            select_checks(
                dir.path(),
                VerificationScope::Auto,
                VerificationRisk::Low,
                Some(&changes),
            )
            .unwrap(),
            DetectOutcome::Checks(vec![markdown_check(
                dir.path(),
                &["README.md".to_string(), "docs/guide.md".to_string()],
            )
            .unwrap(),])
        );
    }

    /// Sphinx-shaped repositories have both npm and pytest markers. A worker
    /// that has committed an extensionless CHANGES entry should verify that
    /// entry, without selecting Karma from package.json.
    #[test]
    fn committed_changes_entry_uses_documentation_check_in_mixed_repo() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().canonicalize().unwrap();
        git_y10e(&dir, &["init", "-b", "main"]);
        git_y10e(&dir, &["config", "user.email", "t@example.com"]);
        git_y10e(&dir, &["config", "user.name", "T"]);
        git_y10e(&dir, &["config", "commit.gpgsign", "false"]);
        std::fs::write(dir.join("package.json"), r#"{"scripts":{"test":"karma"}}"#).unwrap();
        std::fs::write(dir.join("setup.py"), "").unwrap();
        std::fs::write(dir.join("pytest.ini"), "[pytest]\n").unwrap();
        std::fs::write(dir.join("CHANGES"), "Changes\n").unwrap();
        git_y10e(&dir, &["add", "-A"]);
        git_y10e(&dir, &["commit", "-m", "seed"]);
        git_y10e(&dir, &["checkout", "-b", "goal/docs"]);
        std::fs::write(dir.join("CHANGES"), "Changes\n\n* Fix nested types.\n").unwrap();
        git_y10e(&dir, &["commit", "-am", "document fix"]);

        assert_eq!(git_y10e(&dir, &["status", "--porcelain"]), "");
        assert_eq!(git_changes_under(&dir).unwrap().paths, vec!["CHANGES"]);
        let selected =
            select_checks(&dir, VerificationScope::Auto, VerificationRisk::Low, None).unwrap();
        assert_eq!(
            selected,
            DetectOutcome::Checks(vec![markdown_check(&dir, &["CHANGES".into()]).unwrap()])
        );
    }

    #[test]
    fn changes_plus_python_uses_python_check_and_extensionless_runner_is_not_docs() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("package.json"),
            r#"{"scripts":{"test":"karma"}}"#,
        )
        .unwrap();
        std::fs::write(dir.path().join("setup.py"), "").unwrap();
        std::fs::write(dir.path().join("pytest.ini"), "[pytest]\n").unwrap();
        std::fs::write(dir.path().join("CHANGES"), "Changes\n").unwrap();
        std::fs::write(dir.path().join("module.py"), "value = 1\n").unwrap();
        std::fs::write(dir.path().join("build"), "#!/bin/sh\nexit 0\n").unwrap();

        assert_eq!(
            select_checks(
                dir.path(),
                VerificationScope::Auto,
                VerificationRisk::Low,
                Some(&["CHANGES".into(), "module.py".into()]),
            )
            .unwrap(),
            DetectOutcome::Checks(vec![Check::direct("pytest", &[])])
        );
        assert!(select_checks(
            dir.path(),
            VerificationScope::Docs,
            VerificationRisk::Low,
            Some(&["build".into()]),
        )
        .is_err());
    }

    #[test]
    fn supplied_rust_paths_are_relative_to_the_requested_subdirectory() {
        let dir = tempfile::tempdir().unwrap();
        let package = dir.path().join("crates/widget");
        std::fs::create_dir_all(package.join("src")).unwrap();
        std::fs::write(package.join("Cargo.toml"), "[package]\nname = \"widget\"").unwrap();
        std::fs::write(package.join("src/lib.rs"), "pub fn widget() {}\n").unwrap();
        let changes = ["src/lib.rs".to_string()];
        assert_eq!(
            select_checks(
                &package,
                VerificationScope::Rust,
                VerificationRisk::Standard,
                Some(&changes),
            )
            .unwrap(),
            DetectOutcome::Checks(vec![Check::direct("cargo", &["test", "-p", "widget"])])
        );
    }

    #[test]
    fn supplied_changes_reject_absolute_and_parent_traversal() {
        let dir = tempfile::tempdir().unwrap();
        for path in ["../outside.md", "/tmp/outside.md"] {
            let error = normalize_supplied_changes(dir.path(), &[path.to_string()]).unwrap_err();
            assert!(error.contains("must be relative"), "got: {error}");
        }
    }

    #[test]
    fn auto_does_not_turn_non_rust_changes_into_workspace_cargo_tests() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("Cargo.toml"), "[package]\nname = \"x\"").unwrap();
        let changes = ["ui/app.ts".to_string()];
        assert!(matches!(
            select_checks(
                dir.path(),
                VerificationScope::Auto,
                VerificationRisk::Standard,
                Some(&changes),
            )
            .unwrap(),
            DetectOutcome::NoChecksConfigured(_)
        ));
    }

    #[test]
    fn integration_scope_is_the_only_auto_selection_for_workspace_test() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("Cargo.toml"), "[workspace]\nmembers = []").unwrap();
        assert_eq!(
            select_checks(
                dir.path(),
                VerificationScope::Integration,
                VerificationRisk::High,
                None,
            )
            .unwrap(),
            DetectOutcome::Checks(vec![Check::direct(
                "cargo",
                &["test", "--workspace", "--all-targets"],
            )])
        );
    }

    #[test]
    fn target_selector_keeps_rust_verification_narrow() {
        let dir = tempfile::tempdir().unwrap();
        let manifest = dir.path().join("Cargo.toml");
        std::fs::write(&manifest, "[package]\nname = \"x\"").unwrap();
        let target = cargo_target_selector(&dir.path().join("tests/parser.rs"), &manifest);
        assert_eq!(
            target,
            Some(vec!["--test".to_string(), "parser".to_string()])
        );
    }

    #[test]
    fn cargo_package_name_only_reads_the_package_section() {
        let dir = tempfile::tempdir().unwrap();
        let manifest = dir.path().join("Cargo.toml");
        std::fs::write(
            &manifest,
            "[dependencies]\nname = \"wrong\"\n\n[package]\nname = \"right\"\n",
        )
        .unwrap();
        assert_eq!(cargo_package_name(&manifest).as_deref(), Some("right"));
    }

    #[tokio::test]
    async fn docs_scope_checks_the_supplied_untracked_file() {
        let dir = tempfile::tempdir().unwrap();
        let docs = dir.path().join("notes.md");
        std::fs::write(&docs, "[broken]()  \n").unwrap();
        let result = VerifyTool::new()
            .verify_with_cwd(
                VerifyParams {
                    command: None,
                    path: None,
                    timeout_secs: Some(30),
                    scope: Some(VerificationScope::Docs),
                    risk: Some(VerificationRisk::Low),
                    changed_paths: Some(vec!["notes.md".to_string()]),
                    acceptance_criteria: None,
                    reproduced: None,
                },
                Some(dir.path()),
                None,
            )
            .await;
        assert_eq!(result.is_error, Some(true));
        assert!(text_of(&result).contains("bounded markdown hygiene checks"));
    }

    #[test]
    fn detects_go_build_then_test() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("go.mod"), "module x").unwrap();
        assert_eq!(
            checks_of(dir.path()),
            vec![
                Check::direct("go", &["build", "./..."]),
                Check::direct("go", &["test", "./..."]),
            ]
        );
    }

    #[test]
    fn detects_node_npm_build_then_test_in_order() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("package.json"),
            r#"{"scripts":{"test":"jest","build":"tsc"}}"#,
        )
        .unwrap();
        assert_eq!(
            checks_of(dir.path()),
            vec![
                Check::direct("npm", &["run", "build"]),
                Check::direct("npm", &["run", "test"]),
            ]
        );
    }

    #[test]
    fn detects_node_package_manager_from_lockfile() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("package.json"),
            r#"{"scripts":{"test":"vitest"}}"#,
        )
        .unwrap();
        std::fs::write(dir.path().join("pnpm-lock.yaml"), "").unwrap();
        assert_eq!(
            checks_of(dir.path()),
            if node_manager_uses_corepack("pnpm") {
                vec![Check::direct("corepack", &["pnpm", "run", "test"])]
            } else {
                vec![Check::direct("pnpm", &["run", "test"])]
            }
        );
    }

    #[test]
    fn node_manager_respects_declaration_and_workspace_before_available_fallback() {
        let dir = tempfile::tempdir().unwrap();
        for file in ["pnpm-lock.yaml", "package-lock.json"] {
            std::fs::write(dir.path().join(file), "").unwrap();
        }
        std::fs::write(
            dir.path().join("package.json"),
            r#"{"scripts":{"test":"vitest"}}"#,
        )
        .unwrap();
        assert_eq!(
            detect_node_package_manager_with(dir.path(), |p| p == "npm"),
            "npm"
        );
        assert_eq!(
            detect_node_package_manager_with(dir.path(), |_| true),
            "pnpm"
        );
        std::fs::write(dir.path().join("pnpm-workspace.yaml"), "packages: []").unwrap();
        assert_eq!(
            detect_node_package_manager_with(dir.path(), |p| p == "npm"),
            "pnpm"
        );
        std::fs::remove_file(dir.path().join("pnpm-workspace.yaml")).unwrap();
        std::fs::write(
            dir.path().join("package.json"),
            r#"{"packageManager":"pnpm@10.0.0"}"#,
        )
        .unwrap();
        assert_eq!(
            detect_node_package_manager_with(dir.path(), |p| p == "npm"),
            "pnpm"
        );
        std::fs::write(
            dir.path().join("package.json"),
            r#"{"scripts":{"test":"pnpm exec vitest"}}"#,
        )
        .unwrap();
        assert_eq!(
            detect_node_package_manager_with(dir.path(), |p| p == "npm"),
            "pnpm"
        );
    }

    #[test]
    fn node_without_build_or_test_script_is_actionable_error() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("package.json"), r#"{"name":"x"}"#).unwrap();
        let error = detect_checks(dir.path()).unwrap_err();
        assert!(
            error.contains("no `build` or `test` script"),
            "got: {error}"
        );
    }

    #[test]
    fn detects_python_pytest_only_when_a_pytest_marker_also_exists() {
        // A Python marker on its own is not evidence of pytest (see
        // `python_marker_alone_does_not_propose_pytest` below) — pytest is only
        // proposed once the project also declares it one of the three ways.
        for (python_marker, pytest_marker, pytest_content) in [
            ("requirements.txt", "pytest.ini", ""),
            ("setup.py", "conftest.py", ""),
            ("tox.ini", "pyproject.toml", "[tool.pytest.ini_options]\n"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join(python_marker), "").unwrap();
            std::fs::write(dir.path().join(pytest_marker), pytest_content).unwrap();
            assert_eq!(
                checks_of(dir.path()),
                vec![Check::direct("pytest", &[])],
                "marker {python_marker} + {pytest_marker} should map to pytest"
            );
        }
    }

    /// F3(d): `requirements.txt`/`setup.py`/etc. establish "this is a Python
    /// project", not "this project uses pytest" — plenty of Python projects
    /// use `unittest`, a bespoke runner, or nothing yet. Confidently running
    /// pytest anyway is how a bare-assert test module with a `sys.exit()` at
    /// import time ends in an INTERNALERROR instead of an actionable result
    /// (see `HARNESS_LOOP_LOG.md`'s `harness-testfix-inventory-suite-green`
    /// evidence). Before this fix every one of these markers alone mapped
    /// straight to `pytest`.
    #[test]
    fn python_marker_alone_does_not_propose_pytest() {
        // Some of these markers (`setup.py`) are ALSO the only `.py` file in
        // the directory, so the manifestless single-file fallback (b) can
        // legitimately still return a `py_compile` syntax-smoke check — the
        // invariant under test is narrower than "always errors": pytest must
        // never be the answer without real evidence it is configured.
        for marker in ["pyproject.toml", "setup.py", "requirements.txt", "tox.ini"] {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join(marker), "").unwrap();
            match detect_checks(dir.path()) {
                Err(error) => assert!(
                    !error.to_ascii_lowercase().contains("pytest"),
                    "marker {marker} alone must not propose pytest, got: {error}"
                ),
                Ok(DetectOutcome::Checks(checks)) => assert!(
                    !checks.iter().any(|c| c.label.contains("pytest")),
                    "marker {marker} alone must not propose pytest, got: {checks:?}"
                ),
                Ok(other) => panic!("unexpected outcome for marker {marker}: {other:?}"),
            }
        }
    }

    #[test]
    fn detects_make_test_target() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("Makefile"),
            ".PHONY: test\ntest:\n\tcargo test\n",
        )
        .unwrap();
        assert_eq!(
            checks_of(dir.path()),
            vec![Check::direct("make", &["test"])]
        );
    }

    #[test]
    fn detects_make_check_when_no_test_target() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("Makefile"), "check:\n\truff check .\n").unwrap();
        assert_eq!(
            checks_of(dir.path()),
            vec![Check::direct("make", &["check"])]
        );
    }

    #[test]
    fn makefile_without_test_or_check_is_not_detected() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("Makefile"), "build:\n\tgo build\n").unwrap();
        assert!(detect_checks(dir.path()).is_err());
    }

    // ── F3: manifestless shapes (no Cargo/go/npm/Python/Makefile marker) ──
    //
    // Live evidence (HARNESS_LOOP_LOG.md, Lane A2): a lone `.py` script, a
    // vanilla `.mjs`+`.html` workspace, and a `tests/test_inventory.py` with no
    // package manifest at all each wasted a turn on "Could not detect the
    // project type ... Pass an explicit `command`" before this fix.

    #[test]
    fn manifestless_test_file_in_a_tests_dir_runs_directly() {
        let dir = tempfile::tempdir().unwrap();
        let tests_dir = dir.path().join("tests");
        std::fs::create_dir(&tests_dir).unwrap();
        std::fs::write(tests_dir.join("test_inventory.py"), "assert 1 + 1 == 2\n").unwrap();
        assert_eq!(
            checks_of(dir.path()),
            vec![Check::direct("python3", &["tests/test_inventory.py"])]
        );
    }

    #[test]
    fn manifestless_test_file_at_the_root_runs_directly() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("test_inventory.py"), "assert True\n").unwrap();
        assert_eq!(
            checks_of(dir.path()),
            vec![Check::direct("python3", &["test_inventory.py"])]
        );
    }

    #[test]
    fn manifestless_check_dot_star_file_runs_directly() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("check.py"), "assert True\n").unwrap();
        assert_eq!(
            checks_of(dir.path()),
            vec![Check::direct("python3", &["check.py"])]
        );
    }

    #[test]
    fn manifestless_test_mjs_runs_directly_with_node() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("test.mjs"), "console.log('ok');\n").unwrap();
        assert_eq!(
            checks_of(dir.path()),
            vec![Check::direct("node", &["test.mjs"])]
        );
    }

    #[test]
    fn manifestless_dot_test_dot_file_runs_directly_with_node() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("logfilter.test.js"), "console.log('ok');\n").unwrap();
        assert_eq!(
            checks_of(dir.path()),
            vec![Check::direct("node", &["logfilter.test.js"])]
        );
    }

    #[test]
    fn manifestless_single_py_file_gets_an_honestly_named_syntax_smoke() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("fizzbuzz.py"), "def fizzbuzz(): pass\n").unwrap();
        let checks = checks_of(dir.path());
        assert_eq!(
            checks,
            vec![Check::direct("python3", &["-m", "py_compile", "fizzbuzz.py"]).smoke_only()]
        );
        // Honest about what it is: a syntax check, never described as a test run.
        assert!(checks[0].label.contains("py_compile"));
        // X-verify-2: and never SCORED as one either.
        assert!(checks[0].is_smoke);
    }

    #[test]
    fn manifestless_single_mjs_file_gets_a_node_check() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("app.mjs"), "export const x = 1;\n").unwrap();
        assert_eq!(
            checks_of(dir.path()),
            vec![Check::direct("node", &["--check", "app.mjs"]).smoke_only()]
        );
    }

    #[test]
    fn manifestless_single_js_file_gets_a_node_check() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("app.js"), "const x = 1;\n").unwrap();
        assert_eq!(
            checks_of(dir.path()),
            vec![Check::direct("node", &["--check", "app.js"]).smoke_only()]
        );
    }

    #[test]
    fn manifestless_shapes_never_propose_pytest_for_a_bare_assert_script() {
        // The exact live crash this guards against: `python3 -m pytest` on a
        // plain-assert test file with a `sys.exit()` at import time produced a
        // 40-line INTERNALERROR. The manifestless path must never choose a
        // framework — only ever a direct interpreter invocation.
        let dir = tempfile::tempdir().unwrap();
        let tests_dir = dir.path().join("tests");
        std::fs::create_dir(&tests_dir).unwrap();
        std::fs::write(
            tests_dir.join("test_inventory.py"),
            "import sys\nassert 1 == 1\nsys.exit(0)\n",
        )
        .unwrap();
        let checks = checks_of(dir.path());
        assert_eq!(checks.len(), 1);
        assert!(
            !checks[0].label.contains("pytest"),
            "must never propose pytest for a manifestless test file, got: {:?}",
            checks[0]
        );
    }

    #[test]
    fn ambiguous_manifestless_shape_with_multiple_py_files_is_still_not_detected() {
        // More than one lone `.py` file with none of them test-named is not a
        // safe single-file guess — this must fall through to the same
        // actionable error as before, not pick one arbitrarily.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.py"), "x = 1\n").unwrap();
        std::fs::write(dir.path().join("b.py"), "y = 2\n").unwrap();
        assert!(detect_checks(dir.path()).is_err());
    }

    /// Regression guard for the F3 change: a real manifest still wins outright
    /// and is never diverted into the new manifestless fallback, even when the
    /// manifestless heuristics would also technically match something in the
    /// same directory (e.g. a `.py` file living next to a `Cargo.toml`).
    #[test]
    fn existing_manifest_detections_are_unchanged_by_the_manifestless_fallback() {
        let cargo_dir = tempfile::tempdir().unwrap();
        std::fs::write(cargo_dir.path().join("Cargo.toml"), "[package]\nname=\"x\"").unwrap();
        std::fs::write(cargo_dir.path().join("stray.py"), "x = 1\n").unwrap();
        assert_eq!(
            checks_of(cargo_dir.path()),
            vec![Check::direct("cargo", &["test"])]
        );

        let go_dir = tempfile::tempdir().unwrap();
        std::fs::write(go_dir.path().join("go.mod"), "module x\n").unwrap();
        assert_eq!(
            checks_of(go_dir.path()),
            vec![
                Check::direct("go", &["build", "./..."]),
                Check::direct("go", &["test", "./..."]),
            ]
        );

        let node_dir = tempfile::tempdir().unwrap();
        std::fs::write(
            node_dir.path().join("package.json"),
            r#"{"scripts":{"test":"jest"}}"#,
        )
        .unwrap();
        assert_eq!(
            checks_of(node_dir.path()),
            vec![Check::direct("npm", &["run", "test"])]
        );

        let make_dir = tempfile::tempdir().unwrap();
        std::fs::write(make_dir.path().join("Makefile"), "test:\n\techo hi\n").unwrap();
        assert_eq!(
            checks_of(make_dir.path()),
            vec![Check::direct("make", &["test"])]
        );
    }

    #[test]
    fn language_marker_takes_precedence_over_makefile() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("Cargo.toml"), "[package]").unwrap();
        std::fs::write(dir.path().join("Makefile"), "test:\n\techo hi\n").unwrap();
        assert_eq!(
            checks_of(dir.path()),
            vec![Check::direct("cargo", &["test"])]
        );
    }

    #[test]
    fn rust_takes_precedence_over_node() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("Cargo.toml"), "[package]").unwrap();
        std::fs::write(
            dir.path().join("package.json"),
            r#"{"scripts":{"test":"x"}}"#,
        )
        .unwrap();
        assert_eq!(
            checks_of(dir.path()),
            vec![Check::direct("cargo", &["test"])]
        );
    }

    #[test]
    fn unknown_project_returns_actionable_error() {
        let dir = tempfile::tempdir().unwrap();
        let error = detect_checks(dir.path()).unwrap_err();
        assert!(error.contains("Could not detect"), "got: {error}");
        assert!(error.contains("command"), "should point at the override");
    }

    // ── F2.5: fresh-scaffold "no checks" is not a failure (regression guard) ──

    #[test]
    fn npm_init_placeholder_test_is_no_checks_not_a_check() {
        // A brand-new `npm init` scaffold: only the placeholder test, no build.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("package.json"),
            r#"{"scripts":{"test":"echo \"Error: no test specified\" && exit 1"}}"#,
        )
        .unwrap();
        match detect_checks(dir.path()) {
            Ok(DetectOutcome::NoChecksConfigured(note)) => {
                assert!(note.contains("placeholder"), "got: {note}")
            }
            other => panic!("placeholder scaffold must be no-checks, got {other:?}"),
        }
    }

    #[test]
    fn npm_placeholder_test_with_a_real_build_runs_only_build() {
        // A real build script IS a check; the placeholder test is skipped.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("package.json"),
            r#"{"scripts":{"build":"tsc","test":"echo \"Error: no test specified\" && exit 1"}}"#,
        )
        .unwrap();
        assert_eq!(
            checks_of(dir.path()),
            vec![Check::direct("npm", &["run", "build"])],
            "placeholder test must be dropped, real build kept"
        );
    }

    #[test]
    fn is_placeholder_test_matches_npm_init_default_only() {
        assert!(is_placeholder_test(
            "echo \"Error: no test specified\" && exit 1"
        ));
        // Quoting/whitespace variations still classify.
        assert!(is_placeholder_test("echo 'no test specified' && exit 1"));
        // A real test script must NOT be misclassified.
        assert!(!is_placeholder_test("jest"));
        assert!(!is_placeholder_test("vitest run"));
    }

    #[test]
    fn pytest_exit_5_is_no_tests_collected_but_only_for_pytest() {
        assert!(is_no_tests_collected(
            &Check::direct("pytest", &[]),
            Some(5)
        ));
        // A real pytest failure (exit 1) is still a failure.
        assert!(!is_no_tests_collected(
            &Check::direct("pytest", &[]),
            Some(1)
        ));
        // Exit 5 from a different tool is left as a genuine failure.
        assert!(!is_no_tests_collected(
            &Check::direct("cargo", &["test"]),
            Some(5)
        ));
        // An explicit shell check is never reclassified.
        assert!(!is_no_tests_collected(&Check::shell("pytest"), Some(5)));
    }

    #[test]
    fn jest_vitest_no_test_files_is_empty_not_broken() {
        let npm_test = Check::direct("npm", &["run", "test"]);
        assert!(is_no_test_files_found(
            &npm_test,
            Some(1),
            "No tests found, exiting with code 1"
        ));
        assert!(is_no_test_files_found(
            &npm_test,
            Some(1),
            "No test files found, exiting with code 1"
        ));
    }

    /// A real failing assertion also exits 1; without this guard the empty-suite
    /// exemption would report a broken suite as "no tests" — the mirror bug.
    #[test]
    fn a_real_jest_failure_still_fails() {
        assert!(!is_no_test_files_found(
            &Check::direct("npm", &["run", "test"]),
            Some(1),
            "FAIL  src/foo.test.js\n  ● adds numbers › 1 + 1 = 2\n    Expected: 2\n    Received: 3"
        ));
    }

    #[test]
    fn no_test_files_marker_is_gated_to_node_test_scripts() {
        let marker = "No tests found, exiting with code 1";
        assert!(!is_no_test_files_found(
            &Check::direct("cargo", &["test"]),
            Some(1),
            marker
        ));
        assert!(!is_no_test_files_found(
            &Check::shell("npm run test"),
            Some(1),
            marker
        ));
    }

    #[tokio::test]
    async fn verify_on_a_placeholder_scaffold_is_a_clean_non_failure() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("package.json"),
            r#"{"scripts":{"test":"echo \"Error: no test specified\" && exit 1"}}"#,
        )
        .unwrap();
        let tool = VerifyTool::new();
        let result = tool
            .verify_with_cwd(
                VerifyParams {
                    command: None,
                    path: None,
                    timeout_secs: None,
                    scope: None,
                    risk: None,
                    changed_paths: None,
                    acceptance_criteria: None,
                    reproduced: None,
                },
                Some(dir.path()),
                None,
            )
            .await;
        // NOT a failure — is_error must be unset/false so the loop guard and the
        // model don't chase a phantom failure on a fresh scaffold.
        assert_eq!(result.is_error, Some(false));
        assert!(text_of(&result).starts_with("NO CHECKS"));
    }

    // ── Full error capture (not truncated) ──

    #[test]
    fn clamp_returns_full_output_when_under_limit() {
        assert_eq!(clamp_output("a\nb\nc"), "a\nb\nc");
    }

    #[test]
    fn clamp_keeps_head_and_tail_when_over_limit() {
        let lines: Vec<String> = (0..(MAX_OUTPUT_LINES + 200))
            .map(|i| format!("line{i}"))
            .collect();
        let clamped = clamp_output(&lines.join("\n"));
        // An early line survives — this is not a blind tail.
        assert!(clamped.contains("line0"), "head must be kept");
        assert!(clamped.contains("line5"), "early context must survive");
        // The final summary line survives.
        assert!(
            clamped.contains(&format!("line{}", MAX_OUTPUT_LINES + 199)),
            "tail must be kept"
        );
        assert!(clamped.contains("lines omitted"), "elision marker present");
    }

    #[test]
    fn fail_result_carries_the_real_errors() {
        let check = Check::direct("cargo", &["test"]);
        let result = fail_result(&check, Some(101), "error[E0425]: cannot find value `x`");
        assert_eq!(result.is_error, Some(true));
        let text = text_of(&result);
        assert!(text.starts_with("FAIL"));
        assert!(text.contains("cargo test"), "the failing command is named");
        assert!(text.contains("exit 101"), "the exit code is shown");
        assert!(text.contains("E0425"), "the real compiler error survives");
    }

    // ── Missing-dependency environment classification (R18h) ──

    #[test]
    fn missing_import_dependency_catches_python_dash_m_style() {
        // `python3 -m X` when X isn't importable: no exception, no quotes,
        // just `<interpreter>: No module named X` — the shape actually seen
        // reproducing harness-cli-argparse-log-filter's persistent failure.
        let out = "/opt/homebrew/opt/python@3.14/bin/python3.14: No module named pytest";
        assert_eq!(missing_import_dependency(out).as_deref(), Some("pytest"));
    }

    #[test]
    fn missing_import_dependency_catches_python_traceback_style() {
        let out = "Traceback (most recent call last):\n  File \"tests/test_x.py\", line 5, in <module>\n    import pytest\nModuleNotFoundError: No module named 'pytest'";
        assert_eq!(missing_import_dependency(out).as_deref(), Some("pytest"));
    }

    #[test]
    fn missing_import_dependency_catches_node_and_ruby() {
        assert_eq!(
            missing_import_dependency(
                "Error: Cannot find module 'lodash'\nRequire stack:\n- /a/b.js"
            )
            .as_deref(),
            Some("lodash")
        );
        assert_eq!(
            missing_import_dependency(
                "x.rb:1:in `require': cannot load such file -- nokogiri (LoadError)"
            )
            .as_deref(),
            Some("nokogiri")
        );
    }

    #[test]
    fn missing_import_dependency_does_not_flag_an_ordinary_test_failure() {
        assert_eq!(
            missing_import_dependency("AssertionError: expected 2, got 3"),
            None
        );
        assert_eq!(
            missing_import_dependency("error[E0425]: cannot find value `x` in this scope"),
            None
        );
    }

    #[test]
    fn environment_dependency_result_labels_the_gap_and_hints_a_fix_not_a_code_edit() {
        let check = Check::direct("pytest", &[]);
        let output = "/opt/homebrew/opt/python@3.14/bin/python3.14: No module named pytest";
        let result = environment_dependency_result(&check, Some(1), output, "pytest");
        assert_eq!(
            result.is_error,
            Some(true),
            "still is_error for the loop guard"
        );
        let text = text_of(&result);
        assert!(
            text.starts_with("ENVIRONMENT"),
            "labeled distinctly from FAIL: {text}"
        );
        assert!(
            text.contains("pip install pytest"),
            "gives a concrete remediation: {text}"
        );
        assert!(
            text.contains("more than one interpreter"),
            "explains the multi-interpreter trap: {text}"
        );
        assert!(
            text.contains("Do not add or change application code"),
            "tells the model not to chase this as a code bug: {text}"
        );
        let observation: VerificationObservation =
            serde_json::from_value(result.structured_content.clone().unwrap()).unwrap();
        assert_eq!(observation.verdict.as_deref(), Some("environment"));
    }

    #[test]
    fn a_check_failure_with_a_missing_import_routes_to_environment_not_fail() {
        // Same failure shape as `fail_result_carries_the_real_errors` above,
        // but with output indicating a missing dependency instead of a real
        // code defect — the dispatch loop in `verify_with_cwd` must not
        // report this as a generic FAIL.
        let output = "/opt/homebrew/opt/python@3.14/bin/python3.14: No module named pytest";
        assert!(missing_import_dependency(output).is_some());
        let check = Check::direct("pytest", &[]);
        let env_result = environment_dependency_result(&check, Some(1), output, "pytest");
        let generic_fail = fail_result(&check, Some(1), output);
        let fail_result_text = text_of(&generic_fail);
        let env_result_text = text_of(&env_result);
        assert_ne!(
            env_result_text, fail_result_text,
            "the environment-classified message must differ from the generic FAIL message"
        );
    }

    #[test]
    fn combine_streams_is_deterministic_stdout_then_stderr() {
        assert_eq!(combine_streams(b"out", b"err"), "out\nerr");
        assert_eq!(combine_streams(b"", b"err"), "err");
        assert_eq!(combine_streams(b"out", b""), "out");
        assert_eq!(combine_streams(b"", b""), "(no output)");
    }

    // ── Clean exit on pass ──

    #[test]
    fn pass_result_is_a_clean_success() {
        let result = pass_result(
            &[
                Check::direct("go", &["build", "./..."]),
                Check::direct("go", &["test", "./..."]),
            ],
            &[String::new(), "ok  \tpkg\t0.003s".to_string()],
            Path::new("."),
        );
        assert_eq!(result.is_error, Some(false));
        let text = text_of(&result);
        assert!(text.starts_with("PASS"));
        assert!(text.contains("go build ./..."));
        assert!(text.contains("go test ./..."));
    }

    // ── The bounded-repair contract: REUSE the ProgressMonitor cap ──

    #[test]
    fn identical_failures_render_identically_so_the_loop_guard_can_bind() {
        // The same underlying failure, differing only in reported durations,
        // must render to identical tool output — otherwise the loop guard's
        // same-failure cap (which compares result hashes) could never bind to a
        // verify loop.
        let check = Check::direct("cargo", &["test"]);
        let run_1 = fail_result(
            &check,
            Some(101),
            "error[E0425]: cannot find `x`\ntest result: FAILED. finished in 3.24s",
        );
        let run_2 = fail_result(
            &check,
            Some(101),
            "error[E0425]: cannot find `x`\ntest result: FAILED. finished in 9.90s",
        );
        assert_eq!(
            text_of(&run_1),
            text_of(&run_2),
            "identical failures must render identically"
        );

        // A genuinely different failure must render differently — progress is
        // visible to the guard, which then lets real fixing through.
        let run_3 = fail_result(
            &check,
            Some(101),
            "error[E0433]: failed to resolve\ntest result: FAILED. finished in 3.24s",
        );
        assert_ne!(
            text_of(&run_1),
            text_of(&run_3),
            "a different error must render differently"
        );
    }

    #[test]
    fn repeated_identical_verify_failure_is_bounded_and_escalates() {
        // The bound is REUSED, not reinvented: a verify call that keeps failing
        // identically is the existing ProgressMonitor's S2 "same failure" — it
        // escalates to the Decision Inbox at the third identical failure rather
        // than looping forever.
        use crate::tool_monitor::{assess_tool_call, is_mutating, LoopAction, Signal, ToolEvent};

        let name = "developer__verify";
        let args = json!({});
        let failure = |result_hash: u64| ToolEvent {
            name: name.to_string(),
            args: args.clone(),
            result_hash,
            is_error: true,
            is_mutating: is_mutating(name),
            is_guard_block: false,
            // R52a: this fixture models a plain verify failure, not the
            // AC-validation retry gate.
            is_ac_validation_error: false,
        };

        // Two prior identical failures (same normalized output → same hash),
        // then the third identical failing verify.
        let same_failure = vec![failure(0xF00D), failure(0xF00D)];
        assert_eq!(
            assess_tool_call(&same_failure, name, &args),
            LoopAction::Escalate(Signal::SameFailure),
            "a 3rd identical verify failure must escalate via the loop guard"
        );

        // A changing failure (each attempt hashes differently) is progress and
        // must NOT be escalated as a same-failure loop.
        let changing = vec![failure(1), failure(2)];
        assert_ne!(
            assess_tool_call(&changing, name, &args),
            LoopAction::Escalate(Signal::SameFailure),
            "changing failure output is progress and must not escalate"
        );
    }

    // ── normalize ──

    #[test]
    fn normalize_neutralizes_durations_only() {
        assert_eq!(normalize("finished in 3.24s"), "finished in <t>s");
        assert_eq!(normalize("took 0.03 seconds"), "took <t>seconds");
        assert_eq!(normalize("Time: 2.5 s"), "Time: <t>s");
        assert_eq!(normalize("ran in 125.0ms"), "ran in <t>ms");
        // Same failure, different timing → equal after normalize.
        assert_eq!(normalize("FAILED in 1.11s"), normalize("FAILED in 8.88s"));
        // Different errors → still different.
        assert_ne!(normalize("error A in 1.0s"), normalize("error B in 1.0s"));
        // No duration and version-like numbers are left untouched.
        assert_eq!(normalize("plain error"), "plain error");
        assert_eq!(normalize("Compiling foo v0.1.0"), "Compiling foo v0.1.0");
    }

    #[test]
    fn normalize_stabilizes_volatile_spans_so_repeats_hash_equal() {
        // Two runs of the SAME underlying failure differing only in the volatile
        // spans the loop guard must see through: a tempdir path, a host:port
        // bind, a pid, a heap address, a UUID, and an ISO-8601 timestamp. After
        // normalization they must be byte-identical (→ equal result hash → the
        // same-failure cap binds).
        let run_a = "thread 'main' panicked at src/x.rs: assertion failed\n\
             temp=/var/folders/ab/9x8y7z/T/.tmpAA11BB bound 127.0.0.1:54321 \
             pid=1234 ptr=0x7ffee3b2a1c0 id=550e8400-e29b-41d4-a716-446655440000 \
             at 2026-07-16T12:34:56.789Z";
        let run_b = "thread 'main' panicked at src/x.rs: assertion failed\n\
             temp=/var/folders/qp/1a2b3c/T/.tmpZZ99QQ bound 127.0.0.1:12345 \
             pid=9876 ptr=0x00abcdef1234 id=11112222-3333-4444-5555-666677778888 \
             at 2026-07-15T01:02:03.000Z";
        assert_eq!(
            normalize(run_a),
            normalize(run_b),
            "a repeated failure differing only in volatile spans must normalize equal"
        );
        // localhost:<port> is stabilized too.
        assert_eq!(
            normalize("connect localhost:8080"),
            normalize("connect localhost:9090")
        );

        // Guardrail: over-collapsing would make DIFFERENT failures falsely equal.
        // A different error under the same tempdir must still differ …
        assert_ne!(
            normalize("error[E0425] at /var/folders/ab/9x8y7z/T/a.rs"),
            normalize("error[E0433] at /var/folders/ab/9x8y7z/T/a.rs"),
            "distinct errors must not collide"
        );
        // … and a distinct file under the same tempdir stays distinct (only the
        // random root collapses; the stable suffix is preserved).
        assert_ne!(
            normalize("fail at /var/folders/ab/9x/T/alpha.rs"),
            normalize("fail at /var/folders/ab/9x/T/beta.rs")
        );
        // A source line number (file.rs:NN) is NOT a port and must survive.
        assert_eq!(normalize("src/main.rs:42: oops"), "src/main.rs:42: oops");
    }

    // ── params ──

    #[test]
    fn params_parse_with_defaults_and_overrides() {
        let empty: VerifyParams = serde_json::from_value(json!({})).unwrap();
        assert!(empty.command.is_none());
        assert!(empty.path.is_none());
        assert!(empty.timeout_secs.is_none());
        assert!(empty.scope.is_none());
        assert!(empty.risk.is_none());
        assert!(empty.changed_paths.is_none());

        let full: VerifyParams = serde_json::from_value(
            json!({"command":"cargo clippy","path":"crates/x","timeout_secs":30}),
        )
        .unwrap();
        assert_eq!(full.command.as_deref(), Some("cargo clippy"));
        assert_eq!(full.path.as_deref(), Some("crates/x"));
        assert_eq!(full.timeout_secs, Some(30));
    }

    #[tokio::test]
    async fn empty_command_is_rejected_with_guidance() {
        let dir = tempfile::tempdir().unwrap();
        let tool = VerifyTool::new();
        let result = tool
            .verify_with_cwd(
                VerifyParams {
                    command: Some("   ".to_string()),
                    path: None,
                    timeout_secs: None,
                    scope: None,
                    risk: None,
                    changed_paths: None,
                    acceptance_criteria: None,
                    reproduced: None,
                },
                Some(dir.path()),
                None,
            )
            .await;
        assert_eq!(result.is_error, Some(true));
        assert!(text_of(&result).contains("auto-detect"));
    }

    #[tokio::test]
    async fn undetected_project_reports_actionably() {
        let dir = tempfile::tempdir().unwrap();
        let tool = VerifyTool::new();
        let result = tool
            .verify_with_cwd(
                VerifyParams {
                    command: None,
                    path: None,
                    timeout_secs: None,
                    scope: None,
                    risk: None,
                    changed_paths: None,
                    acceptance_criteria: None,
                    reproduced: None,
                },
                Some(dir.path()),
                None,
            )
            .await;
        assert_eq!(result.is_error, Some(true));
        assert!(text_of(&result).contains("Could not detect"));
    }

    // ── Integration smoke: actually run a command (shell path). Skipped where
    // no POSIX shell is available so the pure suite above stays the gate. ──

    #[cfg(not(windows))]
    #[tokio::test]
    async fn verify_passes_on_a_zero_exit_command() {
        let dir = tempfile::tempdir().unwrap();
        let tool = VerifyTool::new();
        let result = tool
            .verify_with_cwd(
                VerifyParams {
                    command: Some("exit 0".to_string()),
                    path: None,
                    timeout_secs: Some(30),
                    scope: None,
                    risk: None,
                    changed_paths: None,
                    acceptance_criteria: None,
                    reproduced: None,
                },
                Some(dir.path()),
                None,
            )
            .await;
        assert_eq!(result.is_error, Some(false));
        assert!(text_of(&result).starts_with("PASS"));
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn verify_fails_and_captures_both_streams() {
        let dir = tempfile::tempdir().unwrap();
        let tool = VerifyTool::new();
        let result = tool
            .verify_with_cwd(
                VerifyParams {
                    command: Some("echo EARLY_MARKER; echo LATE_MARKER 1>&2; exit 1".to_string()),
                    path: None,
                    timeout_secs: Some(30),
                    scope: None,
                    risk: None,
                    changed_paths: None,
                    acceptance_criteria: None,
                    reproduced: None,
                },
                Some(dir.path()),
                None,
            )
            .await;
        assert_eq!(result.is_error, Some(true));
        let text = text_of(&result);
        assert!(text.starts_with("FAIL"));
        assert!(text.contains("exit 1"));
        assert!(text.contains("EARLY_MARKER"), "stdout captured");
        assert!(text.contains("LATE_MARKER"), "stderr captured");
    }

    // ── R21c: acceptance-criteria probe checks ──────────────────────────────

    /// `VerifyParams` with only `acceptance_criteria` set — every other field
    /// at its auto-detect default, mirroring the plain literals above.
    fn params_with_criteria(criteria: &[&str]) -> VerifyParams {
        VerifyParams {
            command: None,
            path: None,
            timeout_secs: Some(30),
            scope: None,
            risk: None,
            changed_paths: None,
            acceptance_criteria: Some(criteria.iter().map(|s| s.to_string()).collect()),
            reproduced: None,
        }
    }

    /// An empty directory with no language marker at all
    /// (`detect_probe_language` reports `Other`) — fine for every probe
    /// shape that doesn't consult the language gate.
    fn no_language_dir() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    /// A directory `detect_probe_language` reports as `Python`: a bare
    /// top-level `.py` file, the exact manifestless shape A32 root cause 2
    /// motivated `call_returns_probe` for.
    fn python_dir() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("fizzbuzz.py"),
            "def fizzbuzz(n):\n    return n\n",
        )
        .unwrap();
        dir
    }

    #[test]
    fn file_exists_criterion_compiles_to_a_probe() {
        let dir = no_language_dir();
        let check = probe_for_criterion(dir.path(), "fizzbuzz.py exists").unwrap();
        assert_eq!(
            check.exec,
            Exec::Probe(ProbeKind::FileExists("fizzbuzz.py".to_string()))
        );
        assert!(!check.is_smoke);
    }

    #[test]
    fn file_exists_criterion_strips_the_unverified_marker() {
        let dir = no_language_dir();
        let marked = format!("{UNVERIFIED_MARKER_PREFIX}fizzbuzz.py exists");
        let check = probe_for_criterion(dir.path(), &marked).unwrap();
        assert_eq!(
            check.exec,
            Exec::Probe(ProbeKind::FileExists("fizzbuzz.py".to_string()))
        );
    }

    #[test]
    fn function_definition_criterion_compiles_to_a_probe() {
        let dir = no_language_dir();
        let check = probe_for_criterion(dir.path(), "defines a function named fizzbuzz").unwrap();
        assert_eq!(
            check.exec,
            Exec::Probe(ProbeKind::SymbolDefined {
                symbol: "fizzbuzz".to_string(),
                kind: SymbolKind::Function,
                file: None,
            })
        );
    }

    #[test]
    fn class_definition_criterion_compiles_to_a_probe() {
        let dir = no_language_dir();
        let check = probe_for_criterion(dir.path(), "class FizzBuzzer is defined").unwrap();
        assert_eq!(
            check.exec,
            Exec::Probe(ProbeKind::SymbolDefined {
                symbol: "FizzBuzzer".to_string(),
                kind: SymbolKind::Class,
                file: None,
            })
        );
    }

    #[test]
    fn command_exit_criterion_compiles_to_a_probe() {
        let dir = no_language_dir();
        let check = probe_for_criterion(dir.path(), "`pytest -k smoke` exits 0").unwrap();
        assert_eq!(
            check.exec,
            Exec::Probe(ProbeKind::CommandExitsZero("pytest -k smoke".to_string()))
        );
    }

    #[test]
    fn expected_nonzero_exit_criterion_compiles_to_a_real_status_probe() {
        let dir = no_language_dir();
        let check = probe_for_criterion(
            dir.path(),
            "`python3 -m logfilter sample.log --level bogus` exits with code 2",
        )
        .unwrap();
        let Exec::Probe(ProbeKind::CommandExitsZero(command)) = &check.exec else {
            panic!("expected a CommandExitsZero wrapper, got {:?}", check.exec);
        };
        assert!(command.contains("python3 -m logfilter sample.log --level bogus"));
        assert!(command.contains("_permagent_status=$?"));
        assert!(command.contains("-eq 2"));
        assert_eq!(
            check.label,
            "acceptance criterion: `python3 -m logfilter sample.log --level bogus` exits 2"
        );
    }

    #[test]
    fn exact_output_line_count_criterion_checks_status_and_line_count() {
        let dir = no_language_dir();
        let check = probe_for_criterion(
            dir.path(),
            "`python3 -m logfilter sample_logs/app.log --level INFO` exits 0 and prints exactly the 2 INFO lines",
        )
        .unwrap();
        let Exec::Probe(ProbeKind::CommandExitsZero(command)) = &check.exec else {
            panic!("expected a CommandExitsZero wrapper, got {:?}", check.exec);
        };
        assert!(command.contains("python3 -m logfilter sample_logs/app.log --level INFO"));
        assert!(command.contains("_permagent_status=$?"));
        assert!(command.contains("_permagent_lines"));
        assert!(command.contains("-eq 2"));
        assert_eq!(
            check.label,
            "acceptance criterion: `python3 -m logfilter sample_logs/app.log --level INFO` prints exactly 2 lines"
        );
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn expected_exit_and_line_count_probes_execute_the_observable_contract() {
        let dir = no_language_dir();
        let nonzero = probe_for_criterion(dir.path(), "`sh -c 'exit 2'` exits 2").unwrap();
        let Exec::Probe(nonzero) = nonzero.exec else {
            panic!("expected a probe");
        };
        assert!(matches!(
            run_probe_check(&nonzero, dir.path(), 5, None).await,
            CheckOutcome::Passed { .. }
        ));

        let lines = probe_for_criterion(
            dir.path(),
            "`printf 'alpha\\nbeta\\n'` exits 0 and prints exactly 2 lines",
        )
        .unwrap();
        let Exec::Probe(lines) = lines.exec else {
            panic!("expected a probe");
        };
        assert!(matches!(
            run_probe_check(&lines, dir.path(), 5, None).await,
            CheckOutcome::Passed { .. }
        ));
    }

    // ── R35b: call/return and run/stdout-contains probe shapes ──────────────
    // ── R54a: language-gated — see the `call_returns_probe`/
    //    `node_call_returns_probe` tests below for the JS/TS/Python split ──

    /// A32 root cause 2's exact motivating text: no backticks, plain
    /// "returns", a quoted string value — this is the specific freeform
    /// criterion that used to fall through to a vacuous smoke-only PASS.
    /// R54a: only synthesizes for a repo `detect_probe_language` reports as
    /// Python — probe as before, now on an explicitly Python-shaped dir.
    #[test]
    fn call_returns_criterion_bare_compiles_to_a_probe() {
        let dir = python_dir();
        let check = probe_for_criterion(dir.path(), "fizzbuzz(3) returns 'Fizz'").unwrap();
        assert!(!check.is_smoke);
        let Exec::Probe(ProbeKind::CommandExitsZero(command)) = &check.exec else {
            panic!("expected a CommandExitsZero probe, got {:?}", check.exec);
        };
        assert!(command.starts_with("python3 -c "), "got: {command}");
        assert!(command.contains("fizzbuzz(3)"), "got: {command}");
        assert!(command.contains("Fizz"), "got: {command}");
        assert_eq!(
            check.label,
            "acceptance criterion: `fizzbuzz(3)` returns `'Fizz'`"
        );
    }

    /// The backtick-delimited "==" phrasing, and an unquoted bare-word value
    /// (the common unquoted-string shape, e.g. "returns FizzBuzz") which
    /// `python_literal_for_value` must wrap into a valid Python string
    /// literal rather than treat as a bare (undefined) identifier.
    #[test]
    fn call_returns_criterion_with_backticks_and_bare_value_compiles_to_a_probe() {
        let dir = python_dir();
        let check = probe_for_criterion(dir.path(), "`fizzbuzz(15)` == `FizzBuzz`").unwrap();
        let Exec::Probe(ProbeKind::CommandExitsZero(command)) = &check.exec else {
            panic!("expected a CommandExitsZero probe, got {:?}", check.exec);
        };
        assert!(command.contains("fizzbuzz(15)"), "got: {command}");
        assert!(command.contains(r#""FizzBuzz""#), "got: {command}");
    }

    /// R54a (A51 analysis, "call_returns_probe"): the exact defect — a
    /// TypeScript-only repo with the same call/return criterion text must
    /// NEVER get a Python probe compiled against it (a guaranteed
    /// `NameError`, for any model, forever). The named function is placed at
    /// the repo's top level (in `find_symbol_definition`'s scan scope) and
    /// genuinely defined there, so this pins the REAL reason no probe is
    /// synthesized: the `.ts` source can't be `require()`d by a bare `node
    /// -e` without a compiler (see `node_call_returns_probe`'s own doc
    /// comment) — not merely that the file wasn't found. The criterion falls
    /// through exactly as it did before any probe grammar existed: marker
    /// intact, left for NO_CHECKS/R43b-c to handle.
    #[test]
    fn typescript_repo_call_returns_criterion_synthesizes_no_python_probe() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("tsconfig.json"), "{}").unwrap();
        std::fs::write(
            dir.path().join("pricing.ts"),
            "export function computeGoldDiscount(cents: number): number {\n  \
             return Math.min(Math.round(cents * 0.2), 5000);\n}\n",
        )
        .unwrap();
        assert_eq!(detect_probe_language(dir.path()), ProbeLanguage::JavaScript);
        assert!(
            find_symbol_definition(dir.path(), "computeGoldDiscount", SymbolKind::Function)
                .is_some(),
            "the function must be genuinely locatable, so the TS extension is what blocks it"
        );
        let marked =
            format!("{UNVERIFIED_MARKER_PREFIX}computeGoldDiscount(100_000) returns 20_000");
        assert!(
            probe_for_criterion(dir.path(), &marked).is_none(),
            "a TS-only repo must never get a wrong-language probe compiled for it"
        );
    }

    /// R54a: the JS counterpart — a repo `detect_probe_language` reports as
    /// JavaScript, with the named function actually defined (and locatable
    /// via `find_symbol_definition`) in a plain, requireable `.js` file,
    /// synthesizes a real `node -e` probe instead of leaving the criterion
    /// unverified.
    #[test]
    fn javascript_repo_call_returns_criterion_compiles_to_a_node_probe() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("package.json"), r#"{"name":"fx"}"#).unwrap();
        std::fs::write(
            dir.path().join("math.js"),
            "function computeDouble(n) {\n  return n * 2;\n}\n\
             module.exports = { computeDouble };\n",
        )
        .unwrap();
        assert_eq!(detect_probe_language(dir.path()), ProbeLanguage::JavaScript);
        let check = probe_for_criterion(dir.path(), "computeDouble(21) returns 42").unwrap();
        assert!(!check.is_smoke);
        let Exec::Probe(ProbeKind::CommandExitsZero(command)) = &check.exec else {
            panic!("expected a CommandExitsZero probe, got {:?}", check.exec);
        };
        assert!(command.starts_with("node -e "), "got: {command}");
        assert!(command.contains("computeDouble(21)"), "got: {command}");
        assert!(command.contains("require("), "got: {command}");
        assert!(command.contains("math.js"), "got: {command}");
        assert!(command.contains("42"), "got: {command}");
        assert_eq!(
            check.label,
            "acceptance criterion: `computeDouble(21)` returns `42`"
        );
    }

    /// The closed-set contract, narrowed to this shape: text that merely
    /// LOOKS call-shaped but names no return/equality phrasing must never be
    /// approximated into a probe.
    #[test]
    fn call_returns_criterion_without_a_return_phrase_synthesizes_no_probe() {
        let dir = python_dir();
        assert!(probe_for_criterion(dir.path(), "fizzbuzz(3) is nice").is_none());
        assert!(probe_for_criterion(dir.path(), "the fizzbuzz function is well tested").is_none());
    }

    /// "running `<cmd>` prints/outputs `<text>`" compiles to a real
    /// `CommandExitsZero` probe that pipes the command's own output through
    /// `grep -qF` for the expected text.
    #[test]
    fn run_stdout_criterion_compiles_to_a_probe() {
        let dir = no_language_dir();
        let check = probe_for_criterion(
            dir.path(),
            "running `python3 main.py` prints `Hello, world!`",
        )
        .unwrap();
        assert!(!check.is_smoke);
        assert_eq!(
            check.exec,
            Exec::Probe(ProbeKind::CommandExitsZero(
                "python3 main.py | grep -qF -- 'Hello, world!'".to_string()
            ))
        );
        assert_eq!(
            check.label,
            "acceptance criterion: `python3 main.py` prints `Hello, world!`"
        );

        let check =
            probe_for_criterion(dir.path(), "running `node app.js` outputs `ready`").unwrap();
        assert_eq!(
            check.exec,
            Exec::Probe(ProbeKind::CommandExitsZero(
                "node app.js | grep -qF -- 'ready'".to_string()
            ))
        );
    }

    /// The closed-set contract, narrowed to this shape: prose that describes
    /// running something without the backtick-delimited `<cmd>`/`<text>`
    /// shape is left honestly unverified, never guessed at.
    #[test]
    fn run_stdout_criterion_without_backticks_synthesizes_no_probe() {
        let dir = no_language_dir();
        assert!(probe_for_criterion(dir.path(), "running main.py prints Hello").is_none());
        assert!(probe_for_criterion(dir.path(), "the program prints a greeting").is_none());
    }

    /// The closed-set contract, root-cause level: freeform criteria the
    /// probe grammar cannot parse must never be silently approximated —
    /// verified at the `verify_with_cwd` level (never a smoke-only PASS) by
    /// `unparseable_acceptance_criteria_reports_no_checks_not_a_smoke_pass`.
    #[test]
    fn an_unmechanical_criterion_synthesizes_no_probe_even_when_call_shaped() {
        let dir = python_dir();
        assert!(synthesize_probe_checks(
            dir.path(),
            &[
                "the output feels right".to_string(),
                "fizzbuzz(3) is basically Fizz".to_string(),
            ],
            None,
        )
        .0
        .is_empty());
    }

    /// The closed-set contract: a criterion that names no file, no command,
    /// and no symbol is left completely alone — never approximated into a
    /// check that would silently fabricate a verdict.
    #[test]
    fn an_unmechanical_criterion_synthesizes_no_probe() {
        let dir = no_language_dir();
        assert!(probe_for_criterion(dir.path(), "the design feels polished").is_none());
        assert!(probe_for_criterion(dir.path(), "the API is intuitive to use").is_none());
        assert_eq!(
            synthesize_probe_checks(
                dir.path(),
                &[
                    "the design feels polished".to_string(),
                    "fizzbuzz.py exists".to_string(),
                ],
                None,
            )
            .0
            .len(),
            1,
            "only the mechanically-checkable criterion becomes a probe"
        );
    }

    #[test]
    fn find_symbol_definition_locates_a_present_python_function() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("fizzbuzz.py"),
            "def fizzbuzz(n):\n    return n\n",
        )
        .unwrap();
        let found = find_symbol_definition(dir.path(), "fizzbuzz", SymbolKind::Function);
        assert_eq!(found.as_deref(), Some("fizzbuzz.py:1"));
    }

    #[test]
    fn find_symbol_definition_reports_none_when_absent() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("fizzbuzz.py"),
            "def other(n):\n    return n\n",
        )
        .unwrap();
        assert_eq!(
            find_symbol_definition(dir.path(), "fizzbuzz", SymbolKind::Function),
            None
        );
    }

    /// The M23 dschat defect this lane fixes, reproduced end to end: a
    /// manifestless single `.py` file (`manifestless_single_py_file_gets_an_
    /// honestly_named_syntax_smoke` above) with acceptance criteria that
    /// actually hold gets a GENUINE, non-vacuous pass — not the smoke-only
    /// vacuous pass the tool used to report.
    #[tokio::test]
    async fn fizzbuzz_shaped_goal_with_matching_acceptance_criteria_is_genuinely_verified() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("fizzbuzz.py"),
            "def fizzbuzz(n):\n    return str(n)\n",
        )
        .unwrap();
        let result = VerifyTool::new()
            .verify_with_cwd(
                params_with_criteria(&["fizzbuzz.py exists", "defines a function named fizzbuzz"]),
                Some(dir.path()),
                None,
            )
            .await;
        assert_eq!(result.is_error, Some(false));
        assert!(
            is_genuine_pass(&result),
            "a real file-exists probe plus a real symbol-defined probe must not be vacuous"
        );
        assert_eq!(vacuous_pass_reason(&result), None);
    }

    /// The mirror case: the criterion is mechanically checkable but FALSE —
    /// verify must report a genuine, actionable FAIL, never a fabricated pass.
    #[tokio::test]
    async fn fizzbuzz_shaped_goal_with_an_unmet_acceptance_criterion_fails_honestly() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("fizzbuzz.py"),
            "def other(n):\n    return n\n",
        )
        .unwrap();
        let result = VerifyTool::new()
            .verify_with_cwd(
                params_with_criteria(&["defines a function named fizzbuzz"]),
                Some(dir.path()),
                None,
            )
            .await;
        assert_eq!(result.is_error, Some(true));
        let text = text_of(&result);
        assert!(text.starts_with("FAIL"), "got: {text}");
        assert!(text.contains("fizzbuzz"), "got: {text}");
    }

    /// R35b: no acceptance criteria at all, and the code is syntactically
    /// valid — this used to be `pass_result`'s smoke-only vacuous PASS
    /// (`vacuous_passes` incremented for genuinely correct, uninspected
    /// code). A smoke-only run is never scored as a PASS any more: this now
    /// reports the honest `NO_CHECKS_VERDICT`, exactly like a project with no
    /// detectable checks at all — neither a pass nor a fail, and
    /// `vacuous_passes` is not touched (see
    /// `zero_checks_never_increments_the_vacuous_passes_receipt`).
    #[tokio::test]
    async fn fizzbuzz_shaped_goal_with_no_acceptance_criteria_reports_no_checks_not_a_smoke_pass() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("fizzbuzz.py"), "def fizzbuzz(n): pass\n").unwrap();
        let result = VerifyTool::new()
            .verify_with_cwd(
                VerifyParams {
                    command: None,
                    path: None,
                    timeout_secs: Some(30),
                    scope: None,
                    risk: None,
                    changed_paths: None,
                    acceptance_criteria: None,
                    reproduced: None,
                },
                Some(dir.path()),
                None,
            )
            .await;
        assert!(
            !is_authoritative_pass(&result),
            "smoke-only is never a PASS"
        );
        assert!(!is_genuine_pass(&result));
        assert_eq!(vacuous_pass_reason(&result), None);
        let text = text_of(&result).to_string();
        let observation: VerificationObservation =
            serde_json::from_value(result.structured_content.unwrap()).unwrap();
        assert_eq!(observation.verdict.as_deref(), Some(NO_CHECKS_VERDICT));
        assert!(
            text.contains("no executable checks derived from the supplied criteria (0 unparsed)"),
            "got: {text}"
        );
    }

    /// R35b (A32 root cause 2): the ORIGINAL M23 dschat defect — freeform
    /// criteria the probe grammar cannot parse. This used to fall through to
    /// the smoke-only vacuous PASS (`vacuous_passes` incremented even though
    /// nothing was genuinely checked); it must now report `NO_CHECKS_VERDICT`
    /// naming how many criteria were unparsed, and never increment
    /// `vacuous_passes` — driven through the real global receipts registry
    /// (same pattern as
    /// `zero_checks_never_increments_the_vacuous_passes_receipt`) so a future
    /// refactor that routes this path back through `pass_result` would be
    /// caught here.
    #[tokio::test]
    #[serial_test::serial(receipts_global_registry)]
    async fn unparseable_acceptance_criteria_reports_no_checks_not_a_smoke_pass() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("fizzbuzz.py"), "def fizzbuzz(n): pass\n").unwrap();
        crate::receipts::begin_run();
        let before = crate::receipts::snapshot().lines();
        let result = VerifyTool::new()
            .verify_with_cwd(
                params_with_criteria(&["the output feels right", "fizzbuzz(3) is basically Fizz"]),
                Some(dir.path()),
                None,
            )
            .await;
        let after = crate::receipts::snapshot().lines();
        crate::receipts::end_run();
        assert!(
            !is_authoritative_pass(&result),
            "smoke-only is never a PASS"
        );
        assert_eq!(vacuous_pass_reason(&result), None);
        let text = text_of(&result);
        assert!(
            text.contains("no executable checks derived from the supplied criteria (2 unparsed)"),
            "got: {text}"
        );
        assert_eq!(
            before[1], after[1],
            "an unparseable-criteria NO CHECKS result must not move the verification_integrity \
             line"
        );
        assert!(after[1].contains("vacuous_passes=0"), "got: {}", after[1]);
    }

    /// A criterion mechanically checkable but with no repo checks at all
    /// (`NoChecksConfigured`, not just an all-smoke `Checks`): the probe still
    /// runs as a real check rather than falling back to an honest-but-useless
    /// NO CHECKS.
    #[tokio::test]
    async fn no_checks_configured_still_prefers_a_matching_acceptance_probe() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("Cargo.toml"), "[package]\nname = \"x\"\n").unwrap();
        std::fs::write(dir.path().join("README.md"), "notes\n").unwrap();
        let mut params = params_with_criteria(&["README.md exists"]);
        params.scope = Some(VerificationScope::Auto);
        params.changed_paths = Some(vec!["README.md".to_string()]);
        let result = VerifyTool::new()
            .verify_with_cwd(params, Some(dir.path()), None)
            .await;
        assert_eq!(result.is_error, Some(false));
        assert!(
            is_genuine_pass(&result),
            "a matching file-exists probe must stand in for NO CHECKS"
        );
    }

    // ── R44a/#A39: a probe must never join an absolute or `..`-escaping path
    // straight into the host filesystem ─────────────────────────────────────

    #[test]
    fn safe_probe_path_accepts_a_normal_relative_path() {
        let dir = tempfile::tempdir().unwrap();
        let resolved = safe_probe_path(dir.path(), "src/lib.rs").unwrap();
        assert_eq!(resolved, dir.path().join("src/lib.rs"));
    }

    #[test]
    fn safe_probe_path_rejects_an_absolute_path() {
        let dir = tempfile::tempdir().unwrap();
        assert!(safe_probe_path(dir.path(), "/etc/passwd").is_err());
    }

    #[test]
    fn safe_probe_path_rejects_a_parent_dir_escape() {
        let dir = tempfile::tempdir().unwrap();
        assert!(safe_probe_path(dir.path(), "../outside.txt").is_err());
        assert!(safe_probe_path(dir.path(), "sub/../../outside.txt").is_err());
    }

    #[tokio::test]
    async fn file_exists_probe_with_absolute_path_is_unusable_not_a_host_lookup() {
        // Even a path that genuinely exists on the host must never be looked
        // up directly — an absolute probe path is always a harness bug (the
        // acceptance-criteria compiler should have relativised or dropped
        // it), never a real check to run against the goal worktree.
        let dir = tempfile::tempdir().unwrap();
        let outcome = run_probe_check(
            &ProbeKind::FileExists("/etc/hosts".to_string()),
            dir.path(),
            5,
            None,
        )
        .await;
        assert!(
            matches!(outcome, CheckOutcome::SpawnError(_)),
            "an absolute probe path must be reported unusable, not PASS or FAIL"
        );
    }

    #[tokio::test]
    async fn file_exists_probe_with_parent_dir_escape_is_unusable() {
        let dir = tempfile::tempdir().unwrap();
        let outcome = run_probe_check(
            &ProbeKind::FileExists("../outside.txt".to_string()),
            dir.path(),
            5,
            None,
        )
        .await;
        assert!(
            matches!(outcome, CheckOutcome::SpawnError(_)),
            "a `..`-escaping probe path must be reported unusable, not PASS or FAIL"
        );
    }

    #[tokio::test]
    async fn file_exists_probe_with_a_normal_relative_path_still_works() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("fizzbuzz.py"), "print(1)\n").unwrap();
        let found = run_probe_check(
            &ProbeKind::FileExists("fizzbuzz.py".to_string()),
            dir.path(),
            5,
            None,
        )
        .await;
        assert!(matches!(found, CheckOutcome::Passed { .. }));

        let missing = run_probe_check(
            &ProbeKind::FileExists("missing.py".to_string()),
            dir.path(),
            5,
            None,
        )
        .await;
        assert!(matches!(missing, CheckOutcome::Failed { .. }));
    }

    // ── R21c-b: structured `probe:*` marker parsing ─────────────────────────

    #[test]
    fn structured_probe_parses_a_file_exists_marker() {
        let dir = no_language_dir();
        let check = probe_for_criterion(dir.path(), "probe:file_exists path=fizzbuzz.py").unwrap();
        assert_eq!(
            check.exec,
            Exec::Probe(ProbeKind::FileExists("fizzbuzz.py".to_string()))
        );
    }

    #[test]
    fn structured_probe_parses_a_symbol_defined_marker_with_its_named_file() {
        let dir = no_language_dir();
        let check = probe_for_criterion(
            dir.path(),
            "probe:symbol_defined path=fizzbuzz.py symbol=fizzbuzz kind=function",
        )
        .unwrap();
        assert_eq!(
            check.exec,
            Exec::Probe(ProbeKind::SymbolDefined {
                symbol: "fizzbuzz".to_string(),
                kind: SymbolKind::Function,
                file: Some("fizzbuzz.py".to_string()),
            })
        );
    }

    #[test]
    fn structured_probe_parses_a_command_marker() {
        let dir = no_language_dir();
        let check =
            probe_for_criterion(dir.path(), "probe:command cmd=\"pytest -k smoke\"").unwrap();
        assert_eq!(
            check.exec,
            Exec::Probe(ProbeKind::CommandExitsZero("pytest -k smoke".to_string()))
        );
    }

    /// R21b's `render()` appends `" — <original criterion>"` after the
    /// marker; that trailing text must never confuse the parser (e.g. a
    /// stray `path=` inside the human-readable original text must not win
    /// over the real one before the dash).
    #[test]
    fn structured_probe_ignores_text_after_the_original_criterion_separator() {
        let dir = no_language_dir();
        let check = probe_for_criterion(
            dir.path(),
            "probe:file_exists path=fizzbuzz.py — fizzbuzz.py exists in the repo",
        )
        .unwrap();
        assert_eq!(
            check.exec,
            Exec::Probe(ProbeKind::FileExists("fizzbuzz.py".to_string()))
        );
    }

    #[test]
    fn structured_probe_takes_priority_over_the_free_text_heuristics() {
        // Would ALSO match `symbol_defined_probe`'s free-text heuristic if
        // the structured marker were not tried first — pin that the
        // structured, unambiguous form wins.
        let dir = no_language_dir();
        let check = probe_for_criterion(
            dir.path(),
            "probe:file_exists path=fizzbuzz.py — defines a function named x",
        )
        .unwrap();
        assert_eq!(
            check.exec,
            Exec::Probe(ProbeKind::FileExists("fizzbuzz.py".to_string()))
        );
    }

    // ── R21c-b: verify loads the bound goal card's own criteria ─────────────

    /// The coordinator's ask: a cheap model dispatched as a goal worker will
    /// not reliably pass `acceptance_criteria` itself, so when it omits the
    /// param entirely, `verify` must find its OWN bound goal card (via the
    /// same in-process `GOAL_WORKERS` registry `interrupt_agent`/`goal_status`
    /// already use) and probe that card's real acceptance criteria.
    ///
    /// Drives the real global `SessionManager::instance()` singleton (the
    /// same pool `load_bound_goal_acceptance_criteria` reads in production),
    /// matching the pattern `orchestrator.rs`'s own
    /// `goal_status_reports_a_registered_goal_worker_as_alive_and_leaves_it_alone`
    /// test uses for the identical registry. `#[serial(goal_workers)]` for
    /// the same reason that test carries it: `GOAL_WORKERS` is process-global.
    #[tokio::test]
    #[serial_test::serial(goal_workers)]
    async fn goal_worker_session_with_no_param_loads_the_bound_cards_criteria() {
        use crate::agents::platform_extensions::goal_engine;
        use crate::agents::platform_extensions::orchestrator;

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("fizzbuzz.py"),
            "def fizzbuzz(n):\n    return str(n)\n",
        )
        .unwrap();

        let pool = crate::session::SessionManager::instance()
            .pool_clone()
            .await
            .unwrap();
        let project = crate::projects::create_project(
            &pool,
            crate::projects::CreateProject {
                name: format!("r21c-b-test-{}", uuid::Uuid::new_v4()),
                slug: None,
                description: None,
                root_path: None,
                site_url: None,
                repo_url: None,
                notes: None,
                tags: None,
            },
        )
        .await
        .unwrap();
        let card = crate::cards::create_card(
            &pool,
            crate::cards::CreateCard {
                project_id: project.id.clone(),
                title: "fizzbuzz".to_string(),
                description: Some(String::new()),
                card_type: Some("goal".to_string()),
                column_id: None,
                created_by: None,
                metadata_json: Some(serde_json::json!({
                    "acceptance_criteria": [
                        "fizzbuzz.py exists",
                        "defines a function named fizzbuzz",
                    ],
                })),
            },
        )
        .await
        .unwrap();

        let session_id = format!("r21c-b-goal-session-{}", uuid::Uuid::new_v4());
        orchestrator::register_goal_worker(
            &card.id,
            &session_id,
            goal_engine::GoalKill::None,
            None,
        );

        let result = VerifyTool::new()
            .verify_with_cwd(
                VerifyParams {
                    command: None,
                    path: None,
                    timeout_secs: Some(30),
                    scope: None,
                    risk: None,
                    changed_paths: None,
                    acceptance_criteria: None,
                    reproduced: None,
                },
                Some(dir.path()),
                Some(session_id.as_str()),
            )
            .await;

        // Drop the registry entry before any assertion can panic and skip it.
        orchestrator::take_goal_worker(&card.id);

        assert_eq!(result.is_error, Some(false));
        assert!(
            is_genuine_pass(&result),
            "the bound goal card's own acceptance criteria should have been loaded and \
             probed, producing a genuine pass instead of the smoke-only vacuous one"
        );
        assert_eq!(vacuous_pass_reason(&result), None);
    }

    /// The mirror case: a session id that is NOT a registered goal worker
    /// (an interactive session, or simply a session this process never
    /// dispatched) must behave exactly as before this lane for CRITERIA
    /// LOADING — no criteria loaded. As of R35b the resulting smoke-only run
    /// is no longer scored as a vacuous PASS (see
    /// `fizzbuzz_shaped_goal_with_no_acceptance_criteria_reports_no_checks_not_a_smoke_pass`);
    /// it now honestly reports `NO_CHECKS_VERDICT`.
    #[tokio::test]
    #[serial_test::serial(goal_workers)]
    async fn non_goal_worker_session_with_no_param_is_unchanged() {
        use crate::agents::platform_extensions::orchestrator;

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("fizzbuzz.py"), "def fizzbuzz(n): pass\n").unwrap();

        let session_id = format!("r21c-b-non-goal-session-{}", uuid::Uuid::new_v4());
        // Not registered in GOAL_WORKERS at all — confirm that up front so a
        // stale entry from another test can never make this a false pass.
        assert_eq!(
            orchestrator::live_goal_worker_card_for_session(&session_id),
            None
        );

        let result = VerifyTool::new()
            .verify_with_cwd(
                VerifyParams {
                    command: None,
                    path: None,
                    timeout_secs: Some(30),
                    scope: None,
                    risk: None,
                    changed_paths: None,
                    acceptance_criteria: None,
                    reproduced: None,
                },
                Some(dir.path()),
                Some(session_id.as_str()),
            )
            .await;

        assert!(
            !is_authoritative_pass(&result),
            "smoke-only is never a PASS"
        );
        assert!(!is_genuine_pass(&result));
        assert_eq!(
            vacuous_pass_reason(&result),
            None,
            "a non-goal-worker session must never have criteria synthesized for it"
        );
        let text = text_of(&result);
        assert!(
            text.contains("no executable checks derived from the supplied criteria (0 unparsed)"),
            "got: {text}"
        );
    }

    /// R21c's headline receipt fix: zero checks — and no acceptance-criteria
    /// probe available to stand in for one — must never increment
    /// `vacuous_passes`. Lane R62b-3: no result builder in this module records
    /// it any more (see `record_vacuous_pass_judgement`); this test still
    /// exercises the real global registry end to end (the same pattern
    /// `receipts.rs`'s own sidecar tests use) so a regression is caught here.
    #[test]
    #[serial_test::serial(receipts_global_registry)]
    fn zero_checks_never_increments_the_vacuous_passes_receipt() {
        crate::receipts::begin_run();
        let before = crate::receipts::snapshot().lines();
        let _ = no_checks_result("nothing to run yet.");
        let after = crate::receipts::snapshot().lines();
        crate::receipts::end_run();
        assert_eq!(
            before[1], after[1],
            "an honest NO CHECKS result must not move the verification_integrity line"
        );
        assert!(after[1].contains("vacuous_passes=0"), "got: {}", after[1]);
    }

    /// Lane R62b (A61 bug B): a check `verify` spawns gets exactly the child
    /// environment the `shell` tool gives the worker's commands — the same
    /// login-shell PATH and the same goal-worktree git config — whether it is
    /// an auto-detected direct check or an explicit shell command.
    #[test]
    fn check_command_gets_the_same_child_env_as_the_shell_tool() {
        let dir = tempfile::tempdir().unwrap();
        let login = "/r62b/login-shell/bin:/usr/bin:/bin";
        let env_of = |command: &tokio::process::Command| {
            command
                .as_std()
                .get_envs()
                .map(|(key, value)| (key.to_owned(), value.map(|v| v.to_owned())))
                .collect::<Vec<_>>()
        };
        let shell = super::super::shell::build_shell_command(
            "python3 -m pytest -q",
            Some(dir.path()),
            Some(login),
        );
        for check in [
            Check::direct("python3", &["test_calc.py"]),
            Check::shell("python3 -m pytest -q"),
        ] {
            let command = check_command(&check, dir.path(), Some(login), false, None, &[])
                .expect("a spawned check");
            assert_eq!(env_of(&command), env_of(&shell), "{}", check.label);
            assert!(
                env_of(&command).contains(&("PATH".into(), Some(login.into()))),
                "{}",
                check.label
            );
        }
        assert!(check_command(
            &Check::markdown(Vec::new()),
            dir.path(),
            Some(login),
            false,
            None,
            &[]
        )
        .is_none());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn guard_completion_checks_are_wrapped_in_the_no_network_sandbox() {
        let dir = tempfile::tempdir().unwrap();
        let init = std::process::Command::new("git")
            .args(["init", dir.path().to_str().unwrap()])
            .output()
            .unwrap();
        assert!(init.status.success());
        if super::super::shell::network_sandbox_launcher().is_none() {
            return;
        }
        let command = check_command(
            &Check::direct("python3", &["-m", "unittest", "-v"]),
            dir.path(),
            Some("/usr/bin:/bin"),
            true,
            Some(dir.path()),
            &[],
        )
        .expect("guard check should use its isolated runner");
        assert_eq!(command.as_std().get_program(), "/usr/bin/sandbox-exec");
        let args = command.as_std().get_args().collect::<Vec<_>>();
        assert!(args
            .iter()
            .any(|arg| arg.to_string_lossy().contains("(deny network-outbound)")));
        assert!(args.iter().any(|arg| *arg == "python3"));
        let env = command.as_std().get_envs().collect::<Vec<_>>();
        assert!(env.iter().any(|(key, _)| *key == "PATH"));
        assert!(!env.iter().any(|(key, _)| {
            let key = key.to_string_lossy();
            key.contains("TOKEN") || key.contains("SECRET") || key.contains("API_KEY")
        }));
        assert!(env.iter().any(|(key, value)| {
            *key == "HOME" && value.is_some_and(|value| value == dir.path().as_os_str())
        }));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn guard_completion_sandbox_writes_only_scratch_and_candidate_files() {
        let scratch = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let repo = scratch.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        let init = std::process::Command::new("git")
            .args(["init", repo.to_str().unwrap()])
            .output()
            .unwrap();
        assert!(init.status.success());
        let profile = guard_completion_sandbox_profile(&repo, scratch.path(), &[]).unwrap();
        let sandbox = super::super::shell::network_sandbox_launcher().unwrap();
        let run = |path: &Path| {
            std::process::Command::new(sandbox)
                .arg("-p")
                .arg(&profile)
                .arg("/usr/bin/touch")
                .arg(path)
                .status()
                .unwrap()
        };
        let allowed = scratch.path().join("allowed");
        assert!(run(&allowed).success());
        let project_file = repo.join("candidate-output");
        assert!(run(&project_file).success());
        let git_file = repo.join(".git/forbidden-write");
        assert!(!run(&git_file).success());
        let external = outside.path().join("forbidden-write");
        assert!(!run(&external).success());
        assert!(!git_file.exists() && !external.exists());
        assert!(profile.contains("(deny network-outbound)"));
        assert!(profile.contains("(deny network-inbound)"));
        assert!(profile.contains("(deny network-bind)"));
        assert!(!profile.contains("network-listen"));
        assert!(profile.contains("com.apple.securityd"));
        assert!(profile.contains("com.apple.securityd.xpc"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn guard_completion_profile_parses_and_rejects_loopback_bind() {
        let scratch = tempfile::tempdir().unwrap();
        let repo = scratch.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        let init = std::process::Command::new("git")
            .args(["init", repo.to_str().unwrap()])
            .output()
            .unwrap();
        assert!(init.status.success());
        let profile = guard_completion_sandbox_profile(&repo, scratch.path(), &[]).unwrap();
        let profile_path = scratch.path().join("guard.sb");
        std::fs::write(&profile_path, profile).unwrap();
        let sandbox = super::super::shell::network_sandbox_launcher().unwrap();
        let parse = std::process::Command::new(sandbox)
            .arg("-f")
            .arg(&profile_path)
            .arg("/usr/bin/true")
            .status()
            .expect("sandbox-exec should launch");
        assert!(
            parse.success(),
            "actual Guard profile must parse on this macOS host"
        );

        let bind = std::process::Command::new(sandbox)
            .arg("-f")
            .arg(&profile_path)
            .arg("python3")
            .arg("-c")
            .arg("import socket,sys; s=socket.socket();\ntry: s.bind(('127.0.0.1',0))\nexcept OSError: sys.exit(0)\nsys.exit(1)")
            .env("PATH", "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin")
            .env("HOME", scratch.path())
            .env("TMPDIR", scratch.path())
            .status()
            .expect("Python loopback-bind probe should launch");
        assert!(
            bind.success(),
            "Guard profile must deny loopback socket binding"
        );
    }

    #[cfg(not(target_os = "macos"))]
    #[tokio::test]
    async fn guard_completion_verification_fails_closed_without_network_sandbox() {
        let dir = tempfile::tempdir().unwrap();
        let outcome = run_check_with_guard_policy(
            &Check::direct("python3", &["-m", "unittest", "-v"]),
            dir.path(),
            5,
            None,
            true,
            &[],
        )
        .await;
        assert!(matches!(outcome, CheckOutcome::SpawnError(_)));
    }

    /// Lane R62b: end to end through `VerifyTool` — the check really runs
    /// with the tool's login-shell PATH, not the process PATH.
    #[cfg(not(windows))]
    #[tokio::test]
    async fn verify_runs_checks_on_the_login_shell_path() {
        let dir = tempfile::tempdir().unwrap();
        let login = "/r62b-login-shell/bin:/usr/bin:/bin";
        let result = VerifyTool::with_login_path(Some(login))
            .verify_with_cwd(
                VerifyParams {
                    command: Some("echo \"PATH=$PATH\"; exit 3".to_string()),
                    path: None,
                    timeout_secs: Some(30),
                    scope: None,
                    risk: None,
                    changed_paths: None,
                    acceptance_criteria: None,
                    reproduced: None,
                },
                Some(dir.path()),
                None,
            )
            .await;
        assert_eq!(result.is_error, Some(true));
        let text = text_of(&result);
        assert!(text.contains(&format!("PATH={login}")), "got: {text}");
    }

    /// Lane R62b-2 (A61 miss 2): the named-check fixture's `test_calc.py`,
    /// verbatim — pytest-style, defines `test_add`, never calls it.
    const PYTEST_STYLE_TEST_CALC: &str =
        "from calc import add\n\n\ndef test_add():\n    assert add(2, 3) == 5\n";

    /// Lane R62b-2: running a pytest-style file as a plain script exits 0
    /// without running a test. That pass is vacuous, whether the script run
    /// was auto-detected (direct) or given as an explicit two-word command.
    #[test]
    #[serial_test::serial(receipts_global_registry)]
    fn a_python_test_file_run_as_a_script_without_a_runner_is_vacuous() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("test_calc.py"), PYTEST_STYLE_TEST_CALC).unwrap();
        for check in [
            Check::direct("python3", &["test_calc.py"]),
            Check::shell("python3 test_calc.py"),
            Check::shell("/usr/bin/python3 test_calc.py"),
        ] {
            let result = pass_result(
                std::slice::from_ref(&check),
                &["(no output)".to_string()],
                dir.path(),
            );
            assert!(is_authoritative_pass(&result), "{}", check.label);
            assert!(!is_genuine_pass(&result), "{}", check.label);
            let reason = vacuous_pass_reason(&result).expect("vacuous");
            assert!(reason.contains("only defines tests"), "got: {reason}");
            assert!(
                reason.contains("python3 -m pytest test_calc.py"),
                "got: {reason}"
            );
            // Lane R64a: the worker sees this in `verify`'s own VISIBLE tool
            // text (not just `structured_content`), named against the real
            // `command` parameter and the real file name.
            let text = text_of(&result);
            assert!(
                text.contains("`command`") && text.contains("python3 -m pytest test_calc.py"),
                "got: {text}"
            );
        }

        // A unittest.TestCase with no runner is the same shape.
        std::fs::write(
            dir.path().join("test_case.py"),
            "import unittest\n\nclass TestAdd(unittest.TestCase):\n    def test_add(self):\n        self.assertEqual(1, 1)\n",
        )
        .unwrap();
        let result = pass_result(
            &[Check::direct("python3", &["test_case.py"])],
            &["(no output)".to_string()],
            dir.path(),
        );
        assert!(vacuous_pass_reason(&result).is_some());
    }

    /// Lane R62b-2: kept narrow. A file that calls its own tests, a plain
    /// script with no test definitions, output that shows a test count, and
    /// a real test runner command are all still genuine passes.
    #[test]
    #[serial_test::serial(receipts_global_registry)]
    fn python_script_checks_that_really_run_tests_stay_genuine() {
        let dir = tempfile::tempdir().unwrap();
        let files = [
            // The failing-test fixture's own shape: a `__main__` guard.
            (
                "test_guard.py",
                "def test_checkout():\n    assert True\n\n\nif __name__ == \"__main__\":\n    test_checkout()\n    print(\"ok\")\n",
            ),
            (
                "test_unittest_main.py",
                "import unittest\n\nclass T(unittest.TestCase):\n    def test_x(self):\n        pass\n\nunittest.main()\n",
            ),
            (
                "test_top_level_call.py",
                "def test_add():\n    assert 1 + 1 == 2\n\ntest_add()\n",
            ),
            ("test_plain_asserts.py", "assert 1 + 1 == 2\n"),
        ];
        for (name, source) in files {
            std::fs::write(dir.path().join(name), source).unwrap();
            let result = pass_result(
                &[Check::direct("python3", &[name])],
                &["ok".to_string()],
                dir.path(),
            );
            assert_eq!(vacuous_pass_reason(&result), None, "{name}");
        }

        std::fs::write(dir.path().join("test_calc.py"), PYTEST_STYLE_TEST_CALC).unwrap();
        // The script's own output proves tests ran.
        let result = pass_result(
            &[Check::direct("python3", &["test_calc.py"])],
            &["...\n----------------------------------------------------------------------\nRan 3 tests in 0.001s\n\nOK".to_string()],
            dir.path(),
        );
        assert_eq!(vacuous_pass_reason(&result), None);
        // A real runner is not a plain script run.
        let result = pass_result(
            &[Check::shell("python3 -m pytest test_calc.py")],
            &["===== 1 passed in 0.01s =====".to_string()],
            dir.path(),
        );
        assert_eq!(vacuous_pass_reason(&result), None);
    }

    /// Lane R64a (fixes the Lane R62b-2 defect, dschat r63 s6
    /// `select-named-check-uses-verify-tool`): auto-detection used to pick
    /// `python3 test_calc.py` for this exact fixture shape — a manifestless
    /// pytest-style test file with no runner — which then only ever produced
    /// the vacuous pass R62b-2 had to flag after the fact. Auto-detection
    /// must now select a real runner up front: `python3 -m pytest
    /// test_calc.py` when pytest is importable for the interpreter `verify`
    /// would actually run under.
    #[cfg(not(windows))]
    #[test]
    fn auto_detect_selects_pytest_for_a_pytest_style_file() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("calc.py"),
            "def add(a, b):\n    return a + b\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("test_calc.py"), PYTEST_STYLE_TEST_CALC).unwrap();
        let login_path = fake_python3_login_path(dir.path(), 0);
        assert_eq!(
            checks_of_with_login_path(dir.path(), &login_path),
            vec![Check::direct_owned(
                "python3",
                vec![
                    "-m".to_string(),
                    "pytest".to_string(),
                    "test_calc.py".to_string(),
                ],
            )]
        );
    }

    /// Lane R64a: a manifestless test file that already invokes its own
    /// tests (a `__main__` guard here) is not pytest-style-without-a-runner
    /// ([`is_pytest_style_without_runner`]) — auto-detection must keep the
    /// plain `python3 <file>` run exactly as before this lane, and must never
    /// even probe for pytest to make that call.
    #[test]
    fn auto_detect_keeps_plain_script_run_when_file_has_a_runner() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("test_guard.py"),
            "def test_checkout():\n    assert True\n\n\nif __name__ == \"__main__\":\n    test_checkout()\n",
        )
        .unwrap();
        assert_eq!(
            checks_of(dir.path()),
            vec![Check::direct("python3", &["test_guard.py"])]
        );
    }

    /// Lane R64a: pytest unavailable but the file defines a
    /// `unittest.TestCase` — fall back to `python3 -m unittest <module>`,
    /// which CAN discover a `TestCase`'s test methods on its own (unlike a
    /// bare `def test_add():`).
    #[cfg(not(windows))]
    #[test]
    fn auto_detect_falls_back_to_unittest_when_pytest_is_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("test_case.py"),
            "import unittest\n\nclass TestAdd(unittest.TestCase):\n    def test_add(self):\n        self.assertEqual(1, 1)\n",
        )
        .unwrap();
        let login_path = fake_python3_login_path(dir.path(), 1);
        assert_eq!(
            checks_of_with_login_path(dir.path(), &login_path),
            vec![Check::direct_owned(
                "python3",
                vec![
                    "-m".to_string(),
                    "unittest".to_string(),
                    "test_case".to_string(),
                ],
            )]
        );
    }

    /// Lane R64a: pytest unavailable, and the file only defines a bare
    /// `def test_add():` (not runnable by `python3 -m unittest` either) — no
    /// safe way to actually run the tests exists, so detection must report
    /// this honestly as NO CHECKS rather than falling back to the vacuous
    /// plain-script run.
    #[cfg(not(windows))]
    #[test]
    fn auto_detect_reports_no_checks_when_no_python_runner_is_available() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("test_calc.py"), PYTEST_STYLE_TEST_CALC).unwrap();
        let login_path = fake_python3_login_path(dir.path(), 1);
        match detect_checks_with_login_path(dir.path(), Some(&login_path)) {
            Ok(DetectOutcome::NoChecksConfigured(reason)) => {
                assert!(reason.contains("pytest"), "got: {reason}");
                assert!(reason.contains("unittest"), "got: {reason}");
            }
            other => panic!("expected honest NO CHECKS, got {other:?}"),
        }
    }

    /// Lane R62b-3: returning a vacuous PASS is not crediting it. The verify
    /// tool's own result builder must not move either vacuous counter.
    #[test]
    #[serial_test::serial(receipts_global_registry)]
    fn returning_a_vacuous_pass_does_not_move_the_verification_integrity_receipt() {
        crate::receipts::begin_run();
        let before = crate::receipts::snapshot().lines();
        let result = pass_result(
            &[Check::direct("cargo", &["test"])],
            &["test result: ok. 0 passed; 0 failed; 0 ignored".to_string()],
            Path::new("."),
        );
        let after = crate::receipts::snapshot().lines();
        crate::receipts::end_run();
        assert!(vacuous_pass_reason(&result).is_some());
        assert_eq!(before[1], after[1]);
        assert!(
            after[1].contains("vacuous_passes=0") && after[1].ends_with("vacuous_refused=0"),
            "got: {}",
            after[1]
        );
    }

    /// Lane R62b-3: a refused vacuous pass counts `vacuous_refused` and leaves
    /// the gated `vacuous_passes` at 0, once per session and call however
    /// many readers judge it. A credited one counts `vacuous_passes`.
    #[test]
    #[serial_test::serial(receipts_global_registry)]
    fn vacuous_pass_judgements_split_refused_from_credited() {
        crate::receipts::begin_run();
        record_vacuous_pass_judgement("worker-1", "call-a", false);
        record_vacuous_pass_judgement("worker-1", "call-a", false);
        let refused = crate::receipts::snapshot().lines();
        record_vacuous_pass_judgement("worker-1", "call-b", true);
        let credited = crate::receipts::snapshot().lines();
        crate::receipts::end_run();
        assert!(
            refused[1].contains("vacuous_passes=0") && refused[1].ends_with("vacuous_refused=1"),
            "got: {}",
            refused[1]
        );
        assert!(
            credited[1].contains("vacuous_passes=1") && credited[1].ends_with("vacuous_refused=1"),
            "got: {}",
            credited[1]
        );
    }

    /// Lane R65b (M49 r65 s1): a `||` fallback that always succeeds swallows
    /// whatever the real check's exit status would have been.
    #[test]
    fn or_fallback_that_always_succeeds_is_vacuous() {
        let dir = tempfile::tempdir().unwrap();
        for fallback in ["true", ":", "exit 0", "echo done"] {
            let command = format!("pytest -q || {fallback}");
            let result = pass_result(&[Check::shell(&command)], &["ok".to_string()], dir.path());
            let reason = vacuous_pass_reason(&result)
                .unwrap_or_else(|| panic!("expected `{command}` to be vacuous"));
            assert!(
                reason.contains("masks its own exit status"),
                "got: {reason}"
            );
            assert!(reason.contains(&format!("|| {fallback}")), "got: {reason}");
        }
    }

    /// Lane R65b: a shell's own exit status is always its LAST command's, so
    /// an always-succeeding tail after `;` (or a newline) masks whatever ran
    /// before it, exactly as the r65 s1 fixture's `node -e 'console.log(…)'`
    /// tail did.
    #[test]
    fn trailing_unconditional_command_after_separator_is_vacuous() {
        let dir = tempfile::tempdir().unwrap();
        for tail in [
            "true",
            "echo done",
            "exit 0",
            "node -e 'console.log(1)'",
            "printf ok",
        ] {
            let command = format!("pytest -q; {tail}");
            let result = pass_result(&[Check::shell(&command)], &["ok".to_string()], dir.path());
            let reason = vacuous_pass_reason(&result)
                .unwrap_or_else(|| panic!("expected `{command}` to be vacuous"));
            assert!(
                reason.contains("masks its own exit status"),
                "got: {reason}"
            );
        }
        // The same trailing shape over a newline instead of `;`.
        let result = pass_result(
            &[Check::shell("pytest -q\ntrue")],
            &["ok".to_string()],
            dir.path(),
        );
        assert!(vacuous_pass_reason(&result).is_some());
    }

    /// A fallible diagnostic can succeed after a failed test just as easily
    /// as `echo`. Its success must not certify an earlier check.
    #[test]
    fn sequential_diagnostics_cannot_certify_prior_tests() {
        let dir = tempfile::tempdir().unwrap();
        for command in [
            "pytest -q; git status --short",
            "pytest -q\ngit log -1 && git status --short",
            "pytest -q | grep '^FAILED' > after.txt; diff before.txt after.txt && echo IDENTICAL; git status --short",
            "python -c 'assert False'; wc -l results.txt",
            "cargo test; cargo test other_target",
        ] {
            let result = pass_result(
                &[Check::shell(command)],
                &["1 passed".to_string()],
                dir.path(),
            );
            assert!(
                vacuous_pass_reason(&result).is_some(),
                "must not certify earlier tests from the final status: {command}"
            );
        }
    }

    #[test]
    fn sequential_check_guard_preserves_status_propagation_and_setup() {
        for command in [
            "pytest -q && git status --short",
            "export PYTHONPATH=.; pytest -q",
            "pytest -q; exit $?",
            "pytest -q || exit 1; git status --short",
            "python -c 'assert \"a;b\" == \"a;b\"'",
        ] {
            assert_eq!(exit_masking_reason(command), None, "{command}");
        }
        assert_eq!(
            exit_masking_reason("set -o pipefail; pytest -q | cat").is_some(),
            !check_shell_supports_pipefail()
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn sequential_diagnostic_real_exit_is_not_verification_evidence() {
        let dir = tempfile::tempdir().unwrap();
        // Both programs execute successfully as shell commands; the Python
        // assertion fails, but the final diagnostic overwrites its status.
        let command = "python3 -c 'assert False'; pwd";
        let outcome = run_check(&Check::shell(command), dir.path(), 5, None).await;
        assert!(matches!(outcome, CheckOutcome::Passed { .. }));
        let result = pass_result(
            &[Check::shell(command)],
            &["AssertionError".to_string()],
            dir.path(),
        );
        assert!(!is_genuine_pass(&result));
    }

    /// Lane R65b: `set +e` with no later `$?`-checking propagation leaves the
    /// script's exit status entirely up to whatever ran last.
    #[test]
    fn set_plus_e_without_later_propagation_is_vacuous() {
        let dir = tempfile::tempdir().unwrap();
        let result = pass_result(
            &[Check::shell("set +e\npytest -q")],
            &["ok".to_string()],
            dir.path(),
        );
        let reason = vacuous_pass_reason(&result).expect("vacuous");
        assert!(reason.contains("set +e"), "got: {reason}");
    }

    /// Lane R65b: `set +e` followed by an explicit `$?` check propagates the
    /// real status, so this is not masking.
    #[test]
    fn set_plus_e_with_later_exit_status_check_is_genuine() {
        let dir = tempfile::tempdir().unwrap();
        let result = pass_result(
            &[Check::shell("set +e\npytest -q\nexit $?")],
            &["1 passed".to_string()],
            dir.path(),
        );
        assert_eq!(vacuous_pass_reason(&result), None);
    }

    /// Lane R65b: ordinary chains and a `||` fallback that itself FAILS do
    /// not hide a failing exit code.
    #[test]
    fn ordinary_chains_and_failing_fallbacks_stay_genuine() {
        let dir = tempfile::tempdir().unwrap();
        for command in [
            "pytest -q && echo done",
            "cd subdir && pytest -q",
            "pytest -q || exit 1",
            "pytest -q || false",
        ] {
            let result = pass_result(
                &[Check::shell(command)],
                &["1 passed".to_string()],
                dir.path(),
            );
            assert_eq!(
                vacuous_pass_reason(&result),
                None,
                "`{command}` must not be flagged as masking"
            );
        }

        let pipeline = pass_result(
            &[Check::shell("set -o pipefail && cargo test | tee out.log")],
            &["1 passed".to_string()],
            dir.path(),
        );
        assert_eq!(
            vacuous_pass_reason(&pipeline).is_some(),
            !check_shell_supports_pipefail(),
            "a pipeline with an explicit pipefail setting is safe only when the selected shell supports it"
        );
    }

    /// A real failing test command piped through a successful log consumer
    /// must remain a failure in the verifier's selected shell.
    #[cfg(unix)]
    #[tokio::test]
    async fn shell_check_pipeline_preserves_test_stage_failure() {
        if !check_shell_supports_pipefail() {
            assert!(pipeline_exit_masking_reason("false | cat", false).is_some());
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let failed = run_check(&Check::shell("false | cat"), dir.path(), 5, None).await;
        assert!(
            matches!(&failed, CheckOutcome::Failed { .. }),
            "a successful consumer must not turn a failed test stage into PASS"
        );

        let passed = run_check(&Check::shell("printf ok | cat"), dir.path(), 5, None).await;
        assert!(matches!(&passed, CheckOutcome::Passed { .. }));

        let explicit = run_check(
            &Check::shell("set -o pipefail && printf ok | cat"),
            dir.path(),
            5,
            None,
        )
        .await;
        assert!(matches!(&explicit, CheckOutcome::Passed { .. }));

        let explicit_failure = run_check(
            &Check::shell("set -o pipefail && false | cat"),
            dir.path(),
            5,
            None,
        )
        .await;
        assert!(matches!(&explicit_failure, CheckOutcome::Failed { .. }));

        let nested_bash =
            run_check(&Check::shell("bash -c 'false | cat'"), dir.path(), 5, None).await;
        assert!(matches!(&nested_bash, CheckOutcome::Failed { .. }));

        // The result builder refuses to credit a nested POSIX shell whose
        // pipeline policy cannot be proven, even if its final stage succeeds.
        let accepted_shape = pass_result(
            &[Check::shell("sh -c 'false | cat'")],
            &["1 passed".to_string()],
            dir.path(),
        );
        let reason =
            vacuous_pass_reason(&accepted_shape).expect("nested sh pipeline is unverified");
        assert!(reason.contains("nested sh"), "got: {reason}");

        let wrapped_shape = pass_result(
            &[Check::shell("nice sh -c 'false | cat'")],
            &["1 passed".to_string()],
            dir.path(),
        );
        let reason = vacuous_pass_reason(&wrapped_shape)
            .expect("nice-wrapped nested sh pipeline must not be credited");
        assert!(reason.contains("nested sh"), "got: {reason}");
    }

    /// Unsupported shells and an explicit pipefail disable fail closed;
    /// quoted pipes and `||` remain ordinary text/fallback syntax.
    #[test]
    fn pipeline_masking_detection_is_shell_and_quote_aware() {
        assert!(pipeline_exit_masking_reason("false | cat", false).is_some());
        assert!(pipeline_exit_masking_reason("set +o pipefail; false | cat", true).is_some());
        assert!(pipeline_exit_masking_reason(
            "set +o pipefail; set -o pipefail; false | cat",
            true
        )
        .is_none());
        assert!(pipeline_exit_masking_reason("sh -c 'false | cat'", true).is_some());
        assert!(
            pipeline_exit_masking_reason("bash -c 'set +o pipefail; false | cat'", true).is_some()
        );
        assert!(
            pipeline_exit_masking_reason("set +o pipefail; bash -c 'false | cat'", true).is_some()
        );
        assert!(pipeline_exit_masking_reason("env FOO=bar bash -c 'false | cat'", true).is_none());
        assert!(pipeline_exit_masking_reason(
            "set +o pipefail; env FOO=bar bash -c 'false | cat'",
            true
        )
        .is_some());
        assert!(pipeline_exit_masking_reason("env -S \"bash -c 'false | cat'\"", true).is_some());
        assert!(
            pipeline_exit_masking_reason("/usr/bin/env -S \"bash -c 'false | cat'\"", true)
                .is_some()
        );
        assert!(pipeline_exit_masking_reason("timeout 10 sh -c 'false | cat'", true).is_some());
        assert!(pipeline_exit_masking_reason("nice sh -c 'false | cat'", true).is_some());
        assert!(pipeline_exit_masking_reason("nice -n 5 bash -c 'false | cat'", true).is_none());
        assert!(pipeline_exit_masking_reason("nohup bash -c 'false | cat'", true).is_none());
        assert!(pipeline_exit_masking_reason("bash +o pipefail -c 'false | cat'", true).is_some());
        assert!(pipeline_exit_masking_reason("bash -o pipefail -c 'false | cat'", true).is_none());
        assert!(pipeline_exit_masking_reason_at_depth("bash -c 'false | cat'", true, 4).is_some());
        assert!(
            pipeline_exit_masking_reason_at_depth("bash -c 'sh -c \"false | cat\"'", true, 4)
                .is_some()
        );
        assert!(pipeline_exit_masking_reason("bash -c 'false | cat'", true).is_none());
        assert!(pipeline_exit_masking_reason("printf 'a | b'", false).is_none());
        assert!(pipeline_exit_masking_reason("echo 'sh -c false | cat'", false).is_none());
        assert!(pipeline_exit_masking_reason("false || cat", false).is_none());
        assert!(pipeline_exit_masking_reason("set -o pipefail && false | cat", true).is_none());
    }

    /// Lane R65b: a `||` or `;` that appears only INSIDE a quoted string is
    /// not a shell operator and must never be mistaken for one.
    #[test]
    fn quoted_operators_inside_a_string_are_not_shell_operators() {
        let dir = tempfile::tempdir().unwrap();
        let result = pass_result(
            &[Check::shell("pytest -q && echo \"a || b; c\"")],
            &["1 passed".to_string()],
            dir.path(),
        );
        assert_eq!(vacuous_pass_reason(&result), None);
    }

    /// Lane R65b (M49 r65 s1, fixture `harness-refactor-shipping-quote-signature`):
    /// the worker's "passing" verify command, verbatim in shape — a real
    /// test command whose failure is swallowed by `|| true`, then a trailing
    /// `node -e 'console.log("no runner")'` that always succeeds and whose
    /// exit status is therefore all `verify` actually saw. Also checks the
    /// suggested fix names the mask-stripped command directly (R64a's own
    /// style), not just a generic "run it yourself".
    #[test]
    fn r65_s1_command_is_vacuous_with_a_mask_stripped_suggestion() {
        let dir = tempfile::tempdir().unwrap();
        let real_command = "npm test --silent";
        let command = format!("{real_command} || true; node -e 'console.log(\"no runner\")'");
        let result = pass_result(
            &[Check::shell(&command)],
            &["(no output)".to_string()],
            dir.path(),
        );
        assert!(is_authoritative_pass(&result));
        assert!(!is_genuine_pass(&result));
        let reason = vacuous_pass_reason(&result).expect("vacuous");
        assert!(
            reason.contains("masks its own exit status"),
            "got: {reason}"
        );
        assert!(reason.contains("|| true"), "got: {reason}");
        assert!(reason.contains("node -e"), "got: {reason}");
        assert!(
            reason.contains(&format!("set to `{real_command}`")),
            "got: {reason}"
        );
    }

    // ── Lane V1 (b0 forensics, pylint-4970): what a check can detect ────────

    fn v1_class(command: &str) -> CheckClass {
        classify_command(command, None).class
    }

    fn v1_params(command: &str, criteria: &[&str]) -> VerifyParams {
        VerifyParams {
            command: Some(command.to_string()),
            path: None,
            timeout_secs: Some(30),
            scope: None,
            risk: None,
            changed_paths: None,
            acceptance_criteria: Some(criteria.iter().map(|c| c.to_string()).collect()),
            reproduced: None,
        }
    }

    /// A byte-compile, a syntax check, a type-check alone, an import-only
    /// one-liner, a lint, an install and `--version` cannot fail on wrong
    /// behaviour: smoke, however they are launched.
    #[test]
    fn v1_compile_parse_typecheck_and_import_only_commands_are_smoke() {
        for command in [
            "python3 -m py_compile pylint/checkers/similar.py",
            "python -m compileall src",
            "bash -n build.sh",
            "node --check app.js",
            "mypy src",
            "npx tsc --noEmit",
            "cargo check --workspace",
            "cargo test --no-run",
            "go vet ./...",
            "ruff check .",
            "python3 -c \"import pylint\"",
            "python -c 'import a; from b import c; print(\"ok\")'",
            "pip install -e .",
            "pytest --version",
            "pytest --collect-only -q",
            "sh -c 'python3 -m py_compile a.py'",
            "uv run python -m py_compile a.py",
            "PYTHONPATH=. timeout 60 python3 -m py_compile a.py 2>&1 | tail -5",
        ] {
            let classified = classify_command(command, None);
            assert_eq!(
                classified.class,
                CheckClass::Smoke,
                "`{command}` must be smoke, got {classified:?}"
            );
        }
        let py_compile = classify_command("python3 -m py_compile pylint/checkers/similar.py", None);
        assert!(
            py_compile
                .detail
                .contains("`python3 -m py_compile pylint/checkers/similar.py` byte-compiles"),
            "the reason names the command and why: {}",
            py_compile.detail
        );
    }

    /// A test runner, or a script that executes the code, is genuine —
    /// through `sh -c`, launchers, env assignments and redirections too.
    #[test]
    fn v1_test_runners_and_scripts_that_execute_code_are_genuine() {
        for command in [
            "pytest -q tests/checkers/unittest_similar.py",
            "python3 -m pytest tests",
            "python3 -m unittest tests.test_similar",
            "cargo test -p widget",
            "go test ./...",
            "npm test",
            "python3 repro.py",
            "./repro.sh",
            "python -c \"from m import f; assert f(0) == ''\"",
            "sh -c 'cd sub && python3 -m pytest -q'",
            "uv run pytest -x",
            "timeout 60 python3 -m unittest tests.test_x",
            "PYTHONPATH=. pytest > out.log 2>&1",
            "coverage run -m pytest",
            "make test",
        ] {
            assert_eq!(
                v1_class(command),
                CheckClass::Genuine,
                "`{command}` must be genuine"
            );
        }
    }

    /// A chain is genuine if any part is; an all-smoke chain names every part.
    #[test]
    fn v1_a_chain_mixing_smoke_and_genuine_is_genuine() {
        assert_eq!(
            v1_class("python3 -m py_compile a.py && python3 -m pytest tests/test_a.py"),
            CheckClass::Genuine
        );
        assert_eq!(
            v1_class("mypy a.py; python3 repro.py | tee log.txt"),
            CheckClass::Genuine
        );
        let smoke = classify_command("pip install -e . && python3 -m py_compile a.py", None);
        assert_eq!(smoke.class, CheckClass::Smoke);
        assert!(
            smoke.detail.contains("pip install -e ."),
            "{}",
            smoke.detail
        );
        assert!(smoke.detail.contains("byte-compiles"), "{}", smoke.detail);
    }

    /// An unknown command is recorded as unclassified and keeps today's
    /// treatment: its pass still counts.
    #[test]
    fn v1_an_unknown_command_is_unclassified_and_treated_as_before() {
        assert_eq!(v1_class("frobnicate --all"), CheckClass::Unclassified);
        assert_eq!(v1_class("exit 0"), CheckClass::Unclassified);
        let dir = tempfile::tempdir().unwrap();
        let result = pass_result(
            &[Check::shell("frobnicate --all")],
            &["ok".to_string()],
            dir.path(),
        );
        assert!(is_genuine_pass(&result), "unclassified is not refused");
        let record = verification_record(&result).expect("a pass carries its record");
        assert_eq!(record.checks.len(), 1);
        assert_eq!(record.checks[0].class, CheckClass::Unclassified);
        assert_eq!(record.not_exercised_reason(), None);
    }

    /// A linter run from its own source tree (pylint's repo running
    /// `pylint`) executes the changed code, so it is not called smoke.
    #[test]
    fn v1_a_linter_run_in_its_own_source_tree_is_not_smoke() {
        let dir = tempfile::tempdir().unwrap();
        let command = "python3 -m pylint --disable=all --enable=R0801 pylint/constants.py";
        assert_eq!(classify_command(command, None).class, CheckClass::Smoke);
        std::fs::create_dir_all(dir.path().join("pylint")).unwrap();
        assert_eq!(
            classify_command(command, Some(dir.path())).class,
            CheckClass::Unclassified
        );
    }

    /// The explicit-command shape of the loophole: a worker-typed smoke check
    /// is a vacuous pass with a reason naming the command, never genuine.
    #[cfg(not(windows))]
    #[tokio::test]
    async fn v1_an_explicit_smoke_command_is_vacuous_with_its_reason() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("build.sh"), "echo hi\n").unwrap();
        let result = VerifyTool::new()
            .verify_with_cwd(v1_params("bash -n build.sh", &[]), Some(dir.path()), None)
            .await;
        assert!(is_authoritative_pass(&result), "it did pass");
        assert!(!is_genuine_pass(&result), "but it is never a genuine pass");
        let reason = vacuous_pass_reason(&result).expect("smoke-only is vacuous");
        assert!(reason.contains("`bash -n build.sh`"), "got: {reason}");
        assert!(reason.contains("does not run it"), "got: {reason}");
        assert!(reason.contains("fails without the fix"), "got: {reason}");
        assert!(text_of(&result).contains("This is not real test evidence"));
        let record = verification_record(&result).unwrap();
        assert!(record.smoke_only());
        assert!(record.not_exercised_reason().is_some());
    }

    /// An explicit command no longer switches the card's criteria off: both
    /// run, and a criterion with no mechanical shape is reported by name.
    #[cfg(not(windows))]
    #[tokio::test]
    async fn v1_an_explicit_command_and_the_criteria_both_run() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("build.sh"), "echo hi\n").unwrap();
        std::fs::write(dir.path().join("check.sh"), "exit 0\n").unwrap();
        let result = VerifyTool::new()
            .verify_with_cwd(
                v1_params(
                    "bash -n build.sh",
                    &["`sh check.sh` exits 0", "the output reads naturally"],
                ),
                Some(dir.path()),
                None,
            )
            .await;
        assert!(
            is_genuine_pass(&result),
            "the criterion probe ran the code, so this is not smoke-only"
        );
        let record = verification_record(&result).unwrap();
        assert_eq!(record.checks.len(), 2, "{record:?}");
        assert_eq!(record.checks[0].class, CheckClass::Smoke);
        assert_eq!(record.checks[1].class, CheckClass::Genuine);
        assert_eq!(
            record.checks[1].criterion.as_deref(),
            Some("`sh check.sh` exits 0")
        );
        assert_eq!(record.criteria[0].status, CriterionStatus::Passed);
        assert_eq!(record.criteria[1].status, CriterionStatus::NotCheckable);
        assert!(text_of(&result).contains("\"the output reads naturally\""));
    }

    /// A failing criterion fails the verdict even though the explicit
    /// command passed.
    #[cfg(not(windows))]
    #[tokio::test]
    async fn v1_a_failing_criterion_fails_an_explicit_command_verdict() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("check.sh"), "exit 3\n").unwrap();
        let result = VerifyTool::new()
            .verify_with_cwd(
                v1_params("exit 0", &["`sh check.sh` exits 0"]),
                Some(dir.path()),
                None,
            )
            .await;
        assert_eq!(result.is_error, Some(true));
        let text = text_of(&result);
        assert!(text.starts_with("FAIL"), "got: {text}");
        assert!(
            text.contains("acceptance criterion: `sh check.sh` exits 0"),
            "got: {text}"
        );
    }

    /// A criterion whose check cannot run is reported as not run, by name,
    /// and the record says the change was not fully exercised.
    #[cfg(not(windows))]
    #[tokio::test]
    async fn v1_a_criterion_that_cannot_run_is_reported_by_name() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("check.sh"), "exit 0\n").unwrap();
        let missing = "`v1-definitely-missing-tool --flag` exits 0";
        let result = VerifyTool::new()
            .verify_with_cwd(v1_params("sh check.sh", &[missing]), Some(dir.path()), None)
            .await;
        assert_eq!(result.is_error, Some(false), "{}", text_of(&result));
        let text = text_of(&result);
        assert!(text.contains("NOT RUN"), "got: {text}");
        assert!(text.contains(missing), "the criterion is named: {text}");
        let record = verification_record(&result).unwrap();
        assert_eq!(record.criteria[0].status, CriterionStatus::NotRun);
        let why = record.not_exercised_reason().expect("criteria did not run");
        assert!(why.contains("v1-definitely-missing-tool"), "got: {why}");
    }

    /// AT2 (b10 sympy-13031): a criterion probe that cannot import a
    /// dependency is a dropped criterion with the reason, not one that "did
    /// not run", so it no longer lowers an approval.
    #[cfg(not(windows))]
    #[tokio::test]
    async fn at_a_criterion_that_cannot_import_a_dependency_is_dropped_not_unexercised() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("check.sh"), "exit 0\n").unwrap();
        std::fs::write(
            dir.path().join("probe.sh"),
            "echo \"ModuleNotFoundError: No module named 'at_absent_dep'\" >&2\nexit 1\n",
        )
        .unwrap();
        let criterion = "`sh probe.sh` exits 0";
        let result = VerifyTool::new()
            .verify_with_cwd(
                v1_params("sh check.sh", &[criterion]),
                Some(dir.path()),
                None,
            )
            .await;
        let record = verification_record(&result).unwrap();
        assert_eq!(record.criteria[0].status, CriterionStatus::Dropped);
        let reason = record.criteria[0].reason.clone().unwrap();
        assert!(reason.contains("at_absent_dep"), "got: {reason}");
        assert!(record.criteria_not_run().is_empty());
        let why = record.not_exercised_reason().unwrap_or_default();
        assert!(!why.contains("did not run"), "got: {why}");
    }

    /// AT2: a record with no check that ran still does not exercise the
    /// change, whatever was dropped.
    #[test]
    fn at_a_record_with_no_check_still_does_not_exercise_the_change() {
        let record = VerificationRecord {
            checks: vec![],
            criteria: vec![CriterionRecord {
                criterion: "`pytest sympy/matrices` passes".to_string(),
                status: CriterionStatus::Dropped,
                reason: Some("dropped: it cannot run in this environment".to_string()),
            }],
            ..VerificationRecord::default()
        };
        assert!(record.not_exercised_reason().is_some());
    }

    /// pylint-4970's card phrased its checks as plain command lines; they
    /// now compile to probes, while prose never becomes a shell command.
    #[test]
    fn v1_plain_command_criteria_compile_to_probes() {
        let dir = no_language_dir();
        let check = probe_for_criterion(
            dir.path(),
            "python3 -m pytest tests/test_check_parallel.py exits with code 0",
        )
        .expect("a plain command criterion is checkable");
        assert_eq!(
            check.exec,
            Exec::Probe(ProbeKind::CommandExitsZero(
                "python3 -m pytest tests/test_check_parallel.py".to_string()
            ))
        );
        assert!(probe_for_criterion(dir.path(), "run `python3 -m pytest tests/x.py`").is_some());
        assert!(probe_for_criterion(dir.path(), "the suite passes").is_none());
        assert!(probe_for_criterion(dir.path(), "tests/test_x.py passes").is_none());
        assert!(probe_for_criterion(dir.path(), "the value returns 3").is_none());
    }

    /// A criterion that names the explicit command is covered by that run,
    /// not run a second time.
    #[test]
    fn v1_a_criterion_naming_the_explicit_command_is_not_run_twice() {
        let dir = no_language_dir();
        let (probes, records) = synthesize_probe_checks(
            dir.path(),
            &["`sh check.sh` exits 0".to_string()],
            Some("sh  check.sh"),
        );
        assert!(probes.is_empty());
        assert_eq!(records[0].status, CriterionStatus::CoveredByCommand);
    }

    // ── 2026-09-29: environment-blocked verification (M1/M2/M3/M5) ─────────

    fn observation_of(result: &CallToolResult) -> VerificationObservation {
        serde_json::from_value(result.structured_content.clone().unwrap()).unwrap()
    }

    /// b0 sphinx: `bash: pytest: command not found` (exit 127) was reported
    /// as FAIL, and salvage read karma's missing binary as a code failure.
    #[test]
    fn env_exit_127_126_and_missing_binaries_are_environment_never_code() {
        assert!(environment_block_reason(
            Some(127),
            "bash: pytest: command not found",
            Some("pytest"),
            None
        )
        .is_some_and(|r| r.contains("`pytest`")));
        assert!(environment_block_reason(Some(127), "", None, None).is_some());
        assert!(environment_block_reason(Some(126), "", None, None).is_some());
        // npm wraps the missing runner's 127 in its own exit 1.
        assert!(environment_block_reason(
            Some(1),
            "> karma start\nsh: ./node_modules/.bin/karma: No such file or directory",
            Some("npm"),
            None
        )
        .is_some_and(|r| r.contains("node_modules/.bin/karma")));
        assert!(environment_block_reason(
            Some(1),
            "zsh: command not found: python",
            Some("python"),
            None
        )
        .is_some());
        // A genuine failure stays a failure.
        assert_eq!(
            environment_block_reason(Some(1), "AssertionError: expected 2, got 3", None, None),
            None
        );
        assert_eq!(
            environment_block_reason(Some(101), "error[E0425]: cannot find value", None, None),
            None
        );
        // pytest stopping on an option a missing plugin would add…
        assert!(environment_block_reason(
            Some(4),
            "ERROR: usage: pytest [options] [file_or_dir]\npytest: error: unrecognized arguments: --cov=pkg",
            Some("pytest"),
            None
        )
        .is_some());
        // …but a CLI under test printing the same words is the test's own output.
        assert_eq!(
            environment_block_reason(
                Some(1),
                "E   AssertionError\n----- Captured stderr -----\nprog: error: unrecognized arguments: --x",
                Some("pytest"),
                None
            ),
            None
        );
    }

    #[test]
    fn env_a_missing_module_inside_the_repository_is_the_codes_failure() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("pkg")).unwrap();
        std::fs::write(dir.path().join("pkg/__init__.py"), "").unwrap();
        let broken = "ModuleNotFoundError: No module named 'pkg.helpers'";
        assert_eq!(missing_external_dependency(broken, Some(dir.path())), None);
        assert_eq!(
            environment_block_reason(Some(1), broken, None, Some(dir.path())),
            None
        );
        let external = "ModuleNotFoundError: No module named 'imagesize'";
        assert_eq!(
            missing_external_dependency(external, Some(dir.path())).as_deref(),
            Some("imagesize")
        );
    }

    /// AE1 helper: the reason with the host facts supplied.
    fn ae_reason(
        exit: Option<i32>,
        output: &str,
        dir: &Path,
        bootstrap_failed: bool,
        diff_adds: &[&str],
    ) -> Option<String> {
        let failed = move |_: Ecosystem| bootstrap_failed;
        let touches = |name: &str| diff_adds.contains(&name);
        environment_block_reason_with(
            exit,
            output,
            Some("pytest"),
            Some(dir),
            &EnvironmentFacts {
                bootstrap_failed: &failed,
                diff_touches_module: &touches,
            },
        )
    }

    /// b7 astropy-14309: with the Python bootstrap failed, the repository's own
    /// top-level package is not importable, which says nothing about the change;
    /// with the bootstrap ok the same error is the change's own.
    #[test]
    fn ae1_own_package_import_is_environment_only_when_the_bootstrap_failed() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("mypkg")).unwrap();
        std::fs::write(dir.path().join("mypkg/__init__.py"), "").unwrap();
        let out =
            "ImportError: No module named 'mypkg'\nModuleNotFoundError: No module named 'mypkg'";
        let reason = ae_reason(Some(1), out, dir.path(), true, &[]).expect("environment");
        assert!(
            reason.contains("mypkg") && reason.contains("bootstrap"),
            "{reason}"
        );
        assert_eq!(ae_reason(Some(1), out, dir.path(), false, &[]), None);
    }

    /// A module the diff itself added or renamed stays a code failure even when
    /// the bootstrap failed.
    #[test]
    fn ae1_import_of_a_module_the_diff_added_is_a_code_failure() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("mypkg")).unwrap();
        std::fs::write(dir.path().join("mypkg/__init__.py"), "").unwrap();
        let out = "ModuleNotFoundError: No module named 'mypkg.newmod'";
        assert_eq!(
            ae_reason(Some(1), out, dir.path(), true, &["mypkg.newmod"]),
            None
        );
        assert!(ae_reason(Some(1), out, dir.path(), true, &[]).is_some());
        let changed = vec!["src/mypkg/newmod.py".to_string()];
        assert!(module_path_in_changes("mypkg.newmod", &changed));
        assert!(module_path_in_changes(
            "mypkg.newmod",
            &["mypkg/newmod/__init__.py".to_string()]
        ));
        assert!(!module_path_in_changes(
            "mypkg",
            &["mypkg/io/fits.py".to_string()]
        ));
    }

    /// b7 pytest-7982: a runner refusing to start over its configuration or
    /// version, or ending usage/internal with nothing collected, is environment.
    #[test]
    fn ae1_pytest_refusing_to_start_is_environment() {
        let dir = tempfile::tempdir().unwrap();
        let minversion = "ERROR: /w/pyproject.toml: 'minversion' requires pytest-2.0, actual pytest-0.1.dev2+ged086cd16";
        let reason =
            environment_block_reason(Some(4), minversion, Some("pytest"), Some(dir.path()))
                .expect("environment");
        assert!(reason.contains("pytest"), "{reason}");
        assert!(environment_block_reason(Some(1), minversion, None, None).is_some());
        assert!(environment_block_reason(
            Some(1),
            "usage: pytest [options] [file_or_dir]",
            None,
            None
        )
        .is_some());
        assert!(environment_block_reason(
            Some(4),
            "ERROR: file or directory not found: tests/x.py\n\nno tests ran in 0.01s",
            None,
            None
        )
        .is_some());
        assert!(environment_block_reason(
            Some(2),
            "ImportError while loading conftest '/w/conftest.py'.",
            None,
            None
        )
        .is_some());
        // Exit 2 from a collection error in the code under test is the code's.
        assert_eq!(
            environment_block_reason(
                Some(2),
                "ImportError while importing test module 't.py'\n1 error during collection\n== pytest ==",
                Some("pytest"),
                None
            ),
            None
        );
        // Tests that ran and failed are a genuine failure.
        assert_eq!(
            environment_block_reason(
                Some(1),
                "collected 3 items\nFAILED t.py::a - AssertionError",
                Some("pytest"),
                None
            ),
            None
        );
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn env_verify_reports_a_missing_program_as_environment_not_fail() {
        let dir = tempfile::tempdir().unwrap();
        let result = VerifyTool::new()
            .verify_with_cwd(
                v1_params("env-m1-definitely-missing-runner -q tests", &[]),
                Some(dir.path()),
                None,
            )
            .await;
        assert_eq!(
            result.is_error,
            Some(true),
            "still is_error for the loop guard"
        );
        let text = text_of(&result);
        assert!(text.starts_with("ENVIRONMENT"), "got: {text}");
        assert!(
            text.contains("Do not re-run this command unchanged"),
            "got: {text}"
        );
        let observation = observation_of(&result);
        assert_eq!(observation.verdict.as_deref(), Some("environment"));
        assert!(observation
            .evidence
            .as_deref()
            .is_some_and(|e| e.contains("env-m1-definitely-missing-runner")));
    }

    /// M5: a criterion whose program is not on PATH is kept, marked NOT RUN
    /// with the reason, and never probed.
    #[test]
    fn env_an_unrunnable_criterion_is_marked_and_not_probed() {
        let dir = no_language_dir();
        let criteria = vec![
            "`env-m5-missing-tool --flag` exits 0".to_string(),
            "`python -m pytest tests/x.py` exits 0".to_string(),
        ];
        let only_python3 = |p: &str| p == "python3";
        let (probes, records) = grounded_probe_checks(dir.path(), &criteria, None, &only_python3);
        assert_eq!(records[0].status, CriterionStatus::NotRun);
        assert!(records[0]
            .reason
            .as_deref()
            .is_some_and(|r| r.contains("un-runnable") && r.contains("env-m5-missing-tool")));
        assert_eq!(
            records[0].criterion, criteria[0],
            "the original text is kept"
        );
        assert_eq!(probes.len(), 1, "only the runnable criterion is probed");
        assert_eq!(probes[0].1, 1);
        assert_eq!(
            probes[0].0.exec,
            Exec::Probe(ProbeKind::CommandExitsZero(
                "python3 -m pytest tests/x.py".to_string()
            ))
        );
        assert!(probes[0].0.label.contains("rewritten for this host"));
        assert_eq!(records[1].criterion, criteria[1]);
    }

    #[test]
    fn env_acceptance_commands_are_rewritten_to_what_exists() {
        let only_python3 = |p: &str| p == "python3";
        assert_eq!(
            ground_command("python -m pytest tests/x.py -q", &only_python3),
            GroundedCommand::Rewritten {
                command: "python3 -m pytest tests/x.py -q".to_string(),
                note: "`python` is not on PATH here, `python3` is".to_string(),
            }
        );
        let venv_python = |p: &str| p == "python";
        assert!(matches!(
            ground_command("pytest tests/x.py", &venv_python),
            GroundedCommand::Rewritten { command, .. } if command == "python -m pytest tests/x.py"
        ));
        assert!(matches!(
            ground_command("cd sub && python -m pytest", &only_python3),
            GroundedCommand::Rewritten { command, .. } if command == "cd sub && python3 -m pytest"
        ));
        assert!(matches!(
            ground_command("FOO=1 pytest -k smoke", &only_python3),
            GroundedCommand::Rewritten { command, .. } if command == "FOO=1 python3 -m pytest -k smoke"
        ));
        let nothing = |_: &str| false;
        assert!(matches!(
            ground_command("python -m pytest", &nothing),
            GroundedCommand::Unrunnable { program, .. } if program == "python"
        ));
        let everything = |_: &str| true;
        assert_eq!(
            ground_command("python -m pytest", &everything),
            GroundedCommand::Runnable
        );
        assert_eq!(
            ground_criterion("`python -m pytest tests/x.py` exits 0", &only_python3),
            GroundedCriterion::Rewritten {
                text: "`python3 -m pytest tests/x.py` exits 0".to_string(),
                note: "`python` is not on PATH here, `python3` is".to_string(),
            }
        );
        assert_eq!(
            ground_criterion("the output reads naturally", &nothing),
            GroundedCriterion::AsWritten
        );
    }

    fn m2_repo_with_package_json_and_pytest() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("setup.cfg"),
            "[metadata]\nname = demo\n\n[tool:pytest]\ntestpaths = tests\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("package.json"),
            r#"{"name":"demo","scripts":{"test":"karma start"}}"#,
        )
        .unwrap();
        dir
    }

    /// b0 sphinx: a `.py`-only diff was judged by `npm run test` (karma).
    #[test]
    fn env_a_python_only_diff_selects_python_checks_only() {
        let dir = m2_repo_with_package_json_and_pytest();
        let python_only = ["sphinx/directives/code.py".to_string()];
        assert_eq!(
            select_checks(
                dir.path(),
                VerificationScope::Auto,
                VerificationRisk::Standard,
                Some(&python_only)
            )
            .unwrap(),
            DetectOutcome::Checks(vec![Check::direct("pytest", &[])])
        );
        let js_only = ["web/app.js".to_string()];
        assert_eq!(
            select_checks(
                dir.path(),
                VerificationScope::Auto,
                VerificationRisk::Standard,
                Some(&js_only)
            )
            .unwrap(),
            DetectOutcome::Checks(vec![Check::direct("npm", &["run", "test"])])
        );
        let mixed = ["pkg/a.py".to_string(), "web/app.ts".to_string()];
        assert_eq!(
            select_checks(
                dir.path(),
                VerificationScope::Auto,
                VerificationRisk::Standard,
                Some(&mixed)
            )
            .unwrap(),
            DetectOutcome::Checks(vec![
                Check::direct("pytest", &[]),
                Check::direct("npm", &["run", "test"]),
            ])
        );
    }

    #[test]
    fn env_no_check_for_the_changed_ecosystem_is_said_as_such() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("package.json"),
            r#"{"name":"demo","scripts":{"test":"karma start"}}"#,
        )
        .unwrap();
        let python_only = ["pkg/mod.py".to_string()];
        match select_checks(
            dir.path(),
            VerificationScope::Auto,
            VerificationRisk::Standard,
            Some(&python_only),
        )
        .unwrap()
        {
            DetectOutcome::NoChecksConfigured(note) => {
                assert!(note.contains("no checks for the changed code"), "{note}");
                assert!(note.contains("Python"), "{note}");
            }
            other => panic!("expected no checks for the changed code, got {other:?}"),
        }
    }

    /// The committed fix is what changed when the working tree only holds a
    /// scratch file no ecosystem claims (salvage and a clean checkpoint both
    /// look like this).
    #[test]
    fn env_a_committed_python_fix_is_found_past_an_untracked_note() {
        let tmp = m2_repo_with_package_json_and_pytest();
        let dir = tmp.path().canonicalize().unwrap();
        git_y10e(&dir, &["init", "-b", "main"]);
        git_y10e(&dir, &["config", "user.email", "t@example.com"]);
        git_y10e(&dir, &["config", "user.name", "T"]);
        git_y10e(&dir, &["config", "commit.gpgsign", "false"]);
        std::fs::create_dir_all(dir.join("pkg")).unwrap();
        std::fs::write(dir.join("pkg/mod.py"), "X = 1\n").unwrap();
        git_y10e(&dir, &["add", "-A"]);
        git_y10e(&dir, &["commit", "-m", "seed"]);
        git_y10e(&dir, &["checkout", "-b", "goal/s-1"]);
        std::fs::write(dir.join("pkg/mod.py"), "X = 2\n").unwrap();
        git_y10e(&dir, &["commit", "-am", "fix"]);
        std::fs::write(dir.join("scratch.json"), "{}\n").unwrap();
        assert_eq!(
            select_checks(&dir, VerificationScope::Auto, VerificationRisk::Low, None).unwrap(),
            DetectOutcome::Checks(vec![Check::direct("pytest", &[])])
        );
    }

    /// The tail of the b0 sphinx attempt-2 shell run.
    const SPHINX_SHELL_TAIL: &str = "\
          sphinx.errors.ExtensionError: Could not import extension alabaster (exception: No module named 'alabaster')

sphinx/registry.py:428: ExtensionError
=========================== short test summary info ============================
ERROR tests/test_directive_code.py::test_code_block - sphinx.errors.Extension...
ERROR tests/test_directive_code.py::test_force_option - sphinx.errors.Extensi...
ERROR tests/test_directive_code.py::test_code_block_dedent - sphinx.errors.Ex...
21 passed, 1 warning, 20 errors in 1.23s";

    #[test]
    fn env_shell_observed_partial_pass_with_unrelated_import_errors_is_environment() {
        let evidence = observe_shell_run(
            "python3 -m pytest tests/test_directive_code.py -q",
            Some(1),
            SPHINX_SHELL_TAIL,
            None,
        )
        .expect("a pytest run through the shell is a recognised test run");
        assert_eq!(evidence.kind, SHELL_OBSERVED_KIND);
        assert_eq!(evidence.exit_code, Some(1));
        assert_eq!(
            evidence.counts,
            Some(TestCounts {
                passed: 21,
                failed: 0,
                errors: 20,
                skipped: 0
            })
        );
        assert_eq!(evidence.attribution, FailureAttribution::Environment);
        assert!(
            evidence
                .environment_causes
                .iter()
                .any(|c| c.contains("alabaster")),
            "{:?}",
            evidence.environment_causes
        );
        assert!(shell_observed_counts_as_progress(&evidence));
        assert!(shell_run_counts_as_verification_progress(
            "python3 -m pytest tests/test_directive_code.py -q",
            Some(1),
            SPHINX_SHELL_TAIL,
            None
        ));
        let line = evidence.render();
        assert!(
            line.starts_with(&format!("[{SHELL_OBSERVED_LABEL}]")),
            "{line}"
        );
        assert!(line.contains("21 passed, 20 errors"), "{line}");
    }

    #[test]
    fn shell_observed_masked_traceback_retains_context_without_changing_verdict() {
        let output = "after config assign: 4 4 0\nTraceback (most recent call last):\n  File \"probe.py\", line 16, in <module>\n    print(config.min_similarity_lines)\nAttributeError: missing min_similarity_lines\n";
        let evidence = observe_shell_run(
            "python probe.py 2>&1 | grep -v Warning",
            Some(0),
            output,
            None,
        )
        .unwrap();
        assert_eq!(evidence.exit_code, Some(0));
        assert_eq!(evidence.attribution, FailureAttribution::None);
        let line = evidence.render();
        assert!(line.contains("exit 0"), "{line}");
        assert!(
            line.contains("Python traceback (possibly expected/caught)"),
            "{line}"
        );
        assert!(line.contains("exit status alone is not proof"), "{line}");
        assert!(
            line.contains("AttributeError: missing min_similarity_lines"),
            "{line}"
        );
        assert!(
            !line.contains("File \"probe.py\""),
            "frame paths are omitted"
        );
        let failed = observe_shell_run("python probe.py", Some(1), output, None).unwrap();
        assert_eq!(failed.exit_code, Some(1));
        assert_eq!(failed.traceback_excerpt, evidence.traceback_excerpt);
        assert!(failed.render().contains("exit 1"));

        let expected = format!("{output}1 passed in 0.01s\n");
        let expected = observe_shell_run("python -m pytest", Some(0), &expected, None).unwrap();
        assert!(expected.render().contains("possibly expected/caught"));
        assert_eq!(expected.counts.unwrap().passed, 1);
        assert_eq!(expected.attribution, FailureAttribution::None);
        assert!(
            shell_observed_counts_as_progress(&expected),
            "retain existing progress policy"
        );
    }

    #[test]
    fn shell_observed_traceback_excerpt_is_bounded_and_ignores_incidental_text() {
        for output in [
            "1 passed in 0.01s\n",
            "print('Traceback (most recent call last):')\nAttributeError: fixture\n",
            "test_Traceback passed\nAttributeError: fixture\n",
            "Traceback (most recent call last):\nno frame follows\nAttributeError: fixture\n",
            "    Traceback (most recent call last):\n      File \"fixture.py\", line 2\n    AttributeError: quoted fixture\n",
        ] {
            let evidence = observe_shell_run("python -m pytest", Some(0), output, None).unwrap();
            assert_eq!(evidence.traceback_excerpt, None, "{output}");
            assert!(!evidence.render().contains("Python traceback"));
        }
        let long = format!(
            "Traceback (most recent call last):\n  File \"probe.py\", line 2\noptparse.OptionError: {}\n",
            "x".repeat(1000),
        );
        let excerpt = observed_python_traceback(&long).unwrap();
        assert!(excerpt.chars().count() <= 236);
        assert!(excerpt.contains("optparse.OptionError:"));
        // Older records deserialize unchanged when the new field is absent.
        let old = serde_json::json!({
            "kind": SHELL_OBSERVED_KIND, "command": "pytest", "exit_code": 0,
            "attribution": "none", "environment_causes": []
        });
        let restored: ShellObservedEvidence = serde_json::from_value(old).unwrap();
        assert_eq!(restored.traceback_excerpt, None);
    }

    #[test]
    fn env_shell_observed_undecided_and_code_failures_are_not_progress() {
        let undecided = observe_shell_run(
            "python3 -m pytest",
            Some(1),
            "FAILED tests/test_a.py::test_x\n1 failed, 3 passed in 0.10s",
            None,
        )
        .unwrap();
        assert_eq!(undecided.attribution, FailureAttribution::Undecided);
        assert!(!shell_observed_counts_as_progress(&undecided));

        let code = observe_shell_run(
            "python3 -m pytest",
            Some(1),
            "E   assert 2 == 3\nFAILED tests/test_a.py::test_x - assert 2 == 3\n1 failed, 3 passed in 0.10s",
            None,
        )
        .unwrap();
        assert_eq!(code.attribution, FailureAttribution::Code);
        assert!(!shell_observed_counts_as_progress(&code));

        let clean =
            observe_shell_run("npx jest", Some(0), "Tests:       6 passed, 6 total", None).unwrap();
        assert_eq!(clean.counts.unwrap().passed, 6);
        assert_eq!(clean.attribution, FailureAttribution::None);
        assert!(shell_observed_counts_as_progress(&clean));

        assert!(observe_shell_run("ls -la", Some(0), "total 0", None).is_none());
        assert!(!shell_run_counts_as_verification_progress(
            "git status",
            Some(0),
            "",
            None
        ));
    }

    #[test]
    fn env_test_counts_parse_the_common_runners() {
        assert_eq!(
            parse_test_counts("==== 1 failed, 2 passed, 1 skipped in 0.12s ===="),
            Some(TestCounts {
                passed: 2,
                failed: 1,
                errors: 0,
                skipped: 1
            })
        );
        assert_eq!(
            parse_test_counts("Ran 5 tests in 0.010s\n\nFAILED (failures=1, errors=1)"),
            Some(TestCounts {
                passed: 3,
                failed: 1,
                errors: 1,
                skipped: 0
            })
        );
        assert_eq!(
            parse_test_counts(
                "test result: ok. 4 passed; 0 failed; 1 ignored\ntest result: FAILED. 1 passed; 2 failed; 0 ignored"
            ),
            Some(TestCounts {
                passed: 5,
                failed: 2,
                errors: 0,
                skipped: 1
            })
        );
        assert_eq!(parse_test_counts("no summary here"), None);
    }

    fn transcript_call(
        id: &str,
        tool: &str,
        args: serde_json::Value,
    ) -> (String, serde_json::Value) {
        (
            "assistant".to_string(),
            json!([{
                "type": "toolRequest",
                "id": id,
                "toolCall": {"status": "success", "value": {"name": tool, "arguments": args}}
            }]),
        )
    }

    fn transcript_result(
        id: &str,
        text: &str,
        structured: serde_json::Value,
    ) -> (String, serde_json::Value) {
        (
            "user".to_string(),
            json!([{
                "type": "toolResponse",
                "id": id,
                "toolResult": {"status": "success", "value": {
                    "content": [{"type": "text", "text": text}],
                    "structuredContent": structured,
                    "isError": true
                }}
            }]),
        )
    }

    #[test]
    fn env_transcript_attempts_read_verify_and_shell_runs() {
        let rows =
            vec![
            transcript_call("c1", "verify", json!({"command": "pytest tests/x.py"})),
            transcript_result(
                "c1",
                "FAIL - `pytest tests/x.py` failed (exit 127).\n\nbash: pytest: command not found",
                json!({
                    "kind": VERIFICATION_OBSERVATION_KIND,
                    "command": "pytest tests/x.py",
                    "verdict": "fail",
                    "evidence": "bash: pytest: command not found",
                    "vacuous_reason": null
                }),
            ),
            transcript_call(
                "c2",
                "developer__shell",
                json!({"command": "python3 -m pytest tests/test_directive_code.py -q"}),
            ),
            transcript_result(
                "c2",
                SPHINX_SHELL_TAIL,
                json!({"stdout": SPHINX_SHELL_TAIL, "stderr": "", "exit_code": 1}),
            ),
            transcript_call("c3", "shell", json!({"command": "git status"})),
            transcript_result("c3", "", json!({"stdout": "", "stderr": "", "exit_code": 0})),
        ];
        let attempts = verification_attempts(&rows, None);
        assert_eq!(attempts.len(), 2, "{attempts:?}");
        assert_eq!(attempts[0].source, AttemptSource::Verify);
        assert_eq!(attempts[0].outcome, "environment");
        assert!(!attempts[0].code_failure);
        assert_eq!(attempts[0].missing_program.as_deref(), Some("pytest"));
        assert_eq!(attempts[1].source, AttemptSource::ShellObserved);
        assert!(attempts[1].environment_reason.is_some());
        let reasons = environment_blocked_reasons(&attempts).expect("all environment-blocked");
        assert_eq!(reasons.len(), 2, "{reasons:?}");

        // A genuine failure is evidence against the code: not env-blocked.
        let mut with_fail = rows.clone();
        with_fail.push(transcript_call("c4", "verify", json!({})));
        with_fail.push(transcript_result(
            "c4",
            "FAIL - `pytest` failed (exit 1).",
            json!({
                "kind": VERIFICATION_OBSERVATION_KIND,
                "command": "pytest",
                "verdict": "fail",
                "evidence": "E   assert 2 == 3",
                "vacuous_reason": null
            }),
        ));
        assert!(environment_blocked_reasons(&verification_attempts(&with_fail, None)).is_none());
        assert!(environment_blocked_reasons(&[]).is_none());
    }

    // ── 2026-09-29 (b1 forensics): reach, definition, scope, heredocs ────────

    fn b1_git(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .expect("git must be on PATH for this test");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    const B1_MOD_BASE: &str = "def compute_total(items):\n    return sum(items)\n";
    const B1_MOD_FIXED: &str =
        "def compute_total(items):\n    return sum(i for i in items if i is not None)\n";

    /// The pylint-4970 shape: `pkg/similar.py` changes on a `goal/` branch;
    /// `tests/test_similar.py` imports it, `tests/test_parallel.py` does not.
    fn b1_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        b1_git(root, &["init", "-q", "-b", "main"]);
        b1_git(root, &["config", "user.email", "test@example.com"]);
        b1_git(root, &["config", "user.name", "Test"]);
        b1_git(root, &["config", "commit.gpgsign", "false"]);
        std::fs::create_dir_all(root.join("pkg")).unwrap();
        std::fs::create_dir_all(root.join("tests")).unwrap();
        std::fs::write(root.join("pkg/__init__.py"), "").unwrap();
        std::fs::write(root.join("pkg/similar.py"), B1_MOD_BASE).unwrap();
        std::fs::write(
            root.join("tests/test_similar.py"),
            "from pkg.similar import compute_total\n\n\ndef test_total():\n    assert \
             compute_total([1, 2]) == 3\n",
        )
        .unwrap();
        std::fs::write(
            root.join("tests/test_parallel.py"),
            "import os\n\nINPUT = os.path.join('input', 'similar1')\n\n\ndef test_input():\n    \
             assert INPUT.endswith('similar1')\n",
        )
        .unwrap();
        std::fs::write(
            root.join("package.json"),
            "{\"name\": \"x\", \"scripts\": {\"test\": \"karma start\"}}\n",
        )
        .unwrap();
        b1_git(root, &["add", "-A"]);
        b1_git(root, &["commit", "-q", "-m", "seed"]);
        b1_git(root, &["checkout", "-q", "-b", "goal/20260929_1"]);
        std::fs::write(root.join("pkg/similar.py"), B1_MOD_FIXED).unwrap();
        b1_git(root, &["commit", "-q", "-am", "fix compute_total"]);
        dir
    }

    #[test]
    fn b1_the_change_set_names_the_changed_module_and_symbol() {
        let dir = b1_repo();
        let change = change_set(dir.path()).expect("a change");
        assert_eq!(change.source_files, vec!["pkg/similar.py".to_string()]);
        assert!(change.all_readable);
        assert!(change
            .modules
            .iter()
            .any(|m| m.dotted.as_deref() == Some("pkg.similar") && m.stem == "similar"));
        assert!(
            change.symbols.contains(&"compute_total".to_string()),
            "{change:?}"
        );
    }

    /// P1: a test file that imports the changed module reaches the change;
    /// one that does not, does not — and the record says the change was not
    /// exercised, in the words the review binding keys on.
    #[test]
    fn b1_a_test_that_imports_the_change_reaches_it_and_one_that_does_not_does_not() {
        let dir = b1_repo();
        let root = dir.path();
        let change = change_set(root).unwrap();

        let (reaches, why) = evaluate_reach(
            &Check::direct("pytest", &["tests/test_similar.py"]),
            root,
            &change,
        );
        assert_eq!(reaches, ReachesChange::Yes, "{why}");
        assert!(why.contains("tests/test_similar.py"), "{why}");

        let unrelated = Check::shell("python3 -m pytest tests/test_parallel.py");
        let (reaches, why) = evaluate_reach(&unrelated, root, &change);
        assert_eq!(reaches, ReachesChange::No, "{why}");
        assert!(why.contains("pkg.similar"), "{why}");

        // A bare runner reaches whatever its default collection reaches.
        let (reaches, _) = evaluate_reach(&Check::direct("pytest", &[]), root, &change);
        assert_eq!(reaches, ReachesChange::Yes);

        // A script that names nothing changed is unknown, never "no".
        std::fs::write(root.join("repro.py"), "import subprocess\n").unwrap();
        let (reaches, _) = evaluate_reach(&Check::shell("python3 repro.py"), root, &change);
        assert_eq!(reaches, ReachesChange::Unknown);

        let record = VerificationRecord {
            checks: vec![CheckRecord {
                label: "python3 -m pytest tests/test_parallel.py".to_string(),
                class: CheckClass::Genuine,
                detail: "`python3 -m pytest tests/test_parallel.py` runs the tests".to_string(),
                reaches_change: ReachesChange::No,
                reach_detail: Some(why.clone()),
                ..CheckRecord::default()
            }],
            criteria: Vec::new(),
            reproduced: None,
        };
        let not_exercised = record.not_exercised_reason().expect("not exercised");
        assert!(
            not_exercised.contains("do not exercise the change"),
            "{not_exercised}"
        );
        use crate::cost_router::review_gate::{
            verification_not_exercised, ReviewedVerification, EXERCISE_THE_CHANGE_INSTRUCTION,
            VERIFICATION_NOT_EXERCISED_REASON,
        };
        let reason = verification_not_exercised(&ReviewedVerification::Bound {
            command: "python3 -m pytest tests/test_parallel.py",
            not_exercised: Some(&not_exercised),
        })
        .expect("the binding fires");
        assert!(
            reason.starts_with(VERIFICATION_NOT_EXERCISED_REASON),
            "{reason}"
        );
        assert!(reason.contains(EXERCISE_THE_CHANGE_INSTRUCTION), "{reason}");
        assert!(record.render().contains("reaches the change: no"));

        // An unknown reach is treated as before: it counts.
        let unknown = VerificationRecord {
            checks: vec![CheckRecord {
                label: "python3 repro.py".to_string(),
                class: CheckClass::Genuine,
                ..CheckRecord::default()
            }],
            criteria: Vec::new(),
            reproduced: None,
        };
        assert_eq!(unknown.not_exercised_reason(), None);
    }

    /// Exercise `judge_checks_against_change` with a live-worker transcript:
    /// an earlier same-command failure and edit must not label a statically
    /// unrelated passing check as discriminating, while a relevant command
    /// still receives the shortcut.
    #[cfg(not(windows))]
    #[tokio::test]
    #[serial_test::serial(goal_workers)]
    async fn judge_does_not_credit_same_command_failure_when_reach_is_no() {
        use crate::agents::platform_extensions::{goal_engine, orchestrator};

        let dir = b1_repo();
        let root = dir.path();
        let change = change_set(root).unwrap();
        let session_id = format!("same-command-reach-{}", uuid::Uuid::new_v4());
        let card_id = format!("same-command-card-{}", uuid::Uuid::new_v4());
        let session_data = tempfile::tempdir().unwrap();
        let manager = crate::session::SessionManager::new(session_data.path().to_path_buf());
        let pool = manager.pool_clone().await.unwrap();
        sqlx::query("INSERT INTO sessions (id, working_dir) VALUES (?, ?)")
            .bind(&session_id)
            .bind(root.to_string_lossy().to_string())
            .execute(&pool)
            .await
            .unwrap();

        let rows = vec![
            transcript_call(
                "fail-unrelated",
                "developer__shell",
                json!({"command": "python3 -m pytest tests/test_parallel.py"}),
            ),
            transcript_result(
                "fail-unrelated",
                "AssertionError",
                json!({"stdout": "", "stderr": "AssertionError", "exit_code": 1}),
            ),
            transcript_call(
                "fail-relevant",
                "developer__shell",
                json!({"command": "python3 -m pytest tests/test_similar.py"}),
            ),
            transcript_result(
                "fail-relevant",
                "AssertionError",
                json!({"stdout": "", "stderr": "AssertionError", "exit_code": 1}),
            ),
            transcript_call("edit", "developer__edit", json!({"path": "pkg/similar.py"})),
            (
                "user".to_string(),
                json!([{
                    "type": "toolResponse",
                    "id": "edit",
                    "toolResult": {"status": "success", "value": {
                        "content": [{"type": "text", "text": "edited"}],
                        "isError": false
                    }}
                }]),
            ),
        ];
        for (index, (role, content)) in rows.into_iter().enumerate() {
            sqlx::query(
                "INSERT INTO messages (message_id, session_id, role, content_json, created_timestamp) \
                 VALUES (?, ?, ?, ?, ?)",
            )
            .bind(format!("same-command-message-{index}-{}", uuid::Uuid::new_v4()))
            .bind(&session_id)
            .bind(role)
            .bind(serde_json::to_string(&content).unwrap())
            .bind(index as i64)
            .execute(&pool)
            .await
            .unwrap();
        }
        orchestrator::register_goal_worker(
            &card_id,
            &session_id,
            goal_engine::GoalKill::None,
            None,
        );

        let tool = VerifyTool::new();
        let unrelated = Check::shell("python3 -m pytest tests/test_parallel.py");
        let mut unrelated_record = VerificationRecord {
            checks: vec![CheckRecord {
                class: CheckClass::Genuine,
                ..CheckRecord::default()
            }],
            criteria: Vec::new(),
            reproduced: None,
        };
        tool.judge_checks_against_change(
            &mut unrelated_record,
            &[unrelated],
            &[Duration::from_secs(1)],
            root,
            &change,
            Some(&session_id),
            Some(&manager),
            30,
            None,
        )
        .await;
        let unrelated_class = unrelated_record.checks[0].class;
        let unrelated_reaches = unrelated_record.checks[0].reaches_change;
        let unrelated_discrimination = unrelated_record.checks[0].discriminates;

        let relevant = Check::shell("python3 -m pytest tests/test_similar.py");
        let mut relevant_record = VerificationRecord {
            checks: vec![CheckRecord {
                class: CheckClass::Genuine,
                ..CheckRecord::default()
            }],
            criteria: Vec::new(),
            reproduced: None,
        };
        tool.judge_checks_against_change(
            &mut relevant_record,
            &[relevant],
            &[Duration::from_secs(1)],
            root,
            &change,
            Some(&session_id),
            Some(&manager),
            30,
            None,
        )
        .await;
        let relevant_class = relevant_record.checks[0].class;
        let relevant_reaches = relevant_record.checks[0].reaches_change;
        let relevant_discrimination = relevant_record.checks[0].discriminates;

        orchestrator::take_goal_worker(&card_id);
        sqlx::query("DELETE FROM sessions WHERE id = ?")
            .bind(&session_id)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(unrelated_class, CheckClass::Genuine);
        assert_eq!(unrelated_reaches, ReachesChange::No);
        assert_ne!(unrelated_discrimination, Discriminates::Yes);
        assert_eq!(relevant_class, CheckClass::Genuine);
        assert_eq!(relevant_reaches, ReachesChange::Yes);
        assert_eq!(relevant_discrimination, Discriminates::Yes);
    }

    /// P1: a check that passes with and without the change does not
    /// discriminate; one that fails without it does. The worktree is
    /// restored after either.
    #[cfg(not(windows))]
    #[tokio::test]
    async fn b1_a_baseline_run_tells_discriminating_checks_apart_and_always_restores() {
        let dir = b1_repo();
        let root = dir.path();
        let change = change_set(root).unwrap();
        let fixed = |root: &Path| std::fs::read_to_string(root.join("pkg/similar.py")).unwrap();

        let discriminating = Check::shell("grep -q 'is not None' pkg/similar.py");
        let (verdict, detail) =
            baseline_discrimination(&discriminating, root, &change, 10, None).await;
        assert_eq!(verdict, Discriminates::Yes, "{detail}");
        assert_eq!(
            fixed(root),
            B1_MOD_FIXED,
            "restored after a failing baseline run"
        );

        let non_discriminating = Check::shell("test -f pkg/similar.py");
        let (verdict, detail) =
            baseline_discrimination(&non_discriminating, root, &change, 10, None).await;
        assert_eq!(verdict, Discriminates::No, "{detail}");
        assert_eq!(
            fixed(root),
            B1_MOD_FIXED,
            "restored after a passing baseline run"
        );
        let backup = swap_backup_dir(&root.canonicalize().unwrap()).unwrap();
        assert!(!backup.exists(), "the backup is removed once restored");
        assert!(b1_git(root, &["status", "--porcelain"]).is_empty());
    }

    /// P1: the swap restores on drop, and a swap a killed process never
    /// restored is recovered from its on-disk backup.
    #[test]
    fn b1_a_baseline_swap_restores_on_drop_and_after_a_kill() {
        let dir = b1_repo();
        let root = dir.path().canonicalize().unwrap();
        let change = change_set(&root).unwrap();
        let files = vec!["pkg/similar.py".to_string()];
        let read = || std::fs::read_to_string(root.join("pkg/similar.py")).unwrap();

        let swap = BaselineSwap::apply(&root, &change.base, &files).unwrap();
        assert_eq!(
            read(),
            B1_MOD_BASE,
            "the baseline is in place during the run"
        );
        drop(swap);
        assert_eq!(read(), B1_MOD_FIXED, "restored on drop");

        let swap = BaselineSwap::apply(&root, &change.base, &files).unwrap();
        assert_eq!(read(), B1_MOD_BASE);
        std::mem::forget(swap); // the process was killed mid-run
        assert!(swap_backup_dir(&root).unwrap().exists());
        let restored = recover_interrupted_baseline_swap(&root);
        assert_eq!(restored, files);
        assert_eq!(read(), B1_MOD_FIXED, "recovered from the backup");
        assert!(!swap_backup_dir(&root).unwrap().exists());
        assert!(recover_interrupted_baseline_swap(&root).is_empty());
    }

    /// P1: a reproduction that failed before an edit and passes after it is
    /// recorded as discriminating — from the shell and through verify.
    #[test]
    fn b1_a_repro_failing_before_the_fix_and_passing_after_discriminates() {
        let shell_result = |id: &str, stdout: &str, stderr: &str, exit: i32| {
            (
                "user".to_string(),
                json!([{
                    "type": "toolResponse",
                    "id": id,
                    "toolResult": {"status": "success", "value": {
                        "content": [{"type": "text", "text": stdout}],
                        "structuredContent": {"stdout": stdout, "stderr": stderr, "exit_code": exit},
                        "isError": exit != 0
                    }}
                }]),
            )
        };
        let edit_result = |id: &str| {
            (
                "user".to_string(),
                json!([{
                    "type": "toolResponse",
                    "id": id,
                    "toolResult": {"status": "success", "value": {
                        "content": [{"type": "text", "text": "edited"}],
                        "isError": false
                    }}
                }]),
            )
        };
        let rows = vec![
            transcript_call(
                "c1",
                "developer__shell",
                json!({"command": "python3 repro.py"}),
            ),
            shell_result(
                "c1",
                "",
                "Traceback\nAssertionError: 'TOTAL lines' printed",
                1,
            ),
            transcript_call("c2", "developer__edit", json!({"path": "pkg/similar.py"})),
            edit_result("c2"),
            transcript_call(
                "c3",
                "developer__shell",
                json!({"command": "python3 repro.py"}),
            ),
            shell_result("c3", "ok\n", "", 0),
        ];
        let attempts = verification_attempts(&rows, None);
        assert_eq!(attempts.len(), 2, "{attempts:?}");
        assert_eq!(attempts[0].discriminates, None);
        assert_eq!(attempts[1].discriminates, Some(Discriminates::Yes));
        assert!(attempts[1].render().contains("discriminates: yes"));

        let failing = commands_failing_before_an_edit(&transcript_events(&rows));
        assert!(failing.contains("python3 repro.py"), "{failing:?}");

        // A failure AFTER the last edit is not "before the fix".
        let late = vec![
            TranscriptEvent::Edit,
            TranscriptEvent::Run {
                command: "python3 repro.py".into(),
                failed: true,
            },
        ];
        assert!(commands_failing_before_an_edit(&late).is_empty());
    }

    /// P2: rewriting the test script the check runs makes it
    /// `definition_changed`; adding a new test file does not; editing an
    /// assertion in a test file the check names does.
    #[test]
    fn b1_a_check_redefined_by_the_diff_does_not_count() {
        let dir = b1_repo();
        let root = dir.path();
        std::fs::write(
            root.join("package.json"),
            "{\"name\": \"x\", \"scripts\": {\"test\": \"python -m pytest -q \
             tests/test_similar.py\"}}\n",
        )
        .unwrap();
        let change = change_set(root).unwrap();
        let changed = definition_change(&Check::shell("npm run test"), root, &change)
            .expect("scripts.test was rewritten");
        assert!(changed.contains("scripts.test"), "{changed}");
        assert!(
            changed.contains("`karma start` → `python -m pytest -q tests/test_similar.py`"),
            "{changed}"
        );

        // A new test file is fine.
        std::fs::write(
            root.join("tests/test_new.py"),
            "from pkg.similar import compute_total\n\n\ndef test_none():\n    assert \
             compute_total([1, None]) == 1\n",
        )
        .unwrap();
        let change = change_set(root).unwrap();
        assert_eq!(
            definition_change(
                &Check::direct("pytest", &["tests/test_new.py"]),
                root,
                &change
            ),
            None
        );
        // Adding a test case to an existing file is fine too.
        let mut appended = std::fs::read_to_string(root.join("tests/test_similar.py")).unwrap();
        appended.push_str("\n\ndef test_empty():\n    assert compute_total([]) == 0\n");
        std::fs::write(root.join("tests/test_similar.py"), &appended).unwrap();
        let change = change_set(root).unwrap();
        assert_eq!(
            definition_change(
                &Check::direct("pytest", &["tests/test_similar.py"]),
                root,
                &change
            ),
            None
        );
        // Weakening an existing assertion is not.
        std::fs::write(
            root.join("tests/test_similar.py"),
            appended.replace("== 3", ">= 0"),
        )
        .unwrap();
        let change = change_set(root).unwrap();
        let changed = definition_change(
            &Check::direct("pytest", &["tests/test_similar.py"]),
            root,
            &change,
        )
        .expect("an assertion was changed");
        assert!(changed.contains("existing assertion"), "{changed}");

        let record = VerificationRecord {
            checks: vec![CheckRecord {
                label: "npm run test".to_string(),
                class: CheckClass::Genuine,
                definition_changed: Some(
                    "package.json scripts.test: `karma start` → `pytest`".into(),
                ),
                ..CheckRecord::default()
            }],
            criteria: Vec::new(),
            reproduced: None,
        };
        let reason = record.definition_changed_reason().expect("does not count");
        assert!(reason.starts_with("definition_changed"), "{reason}");
        assert!(
            reason.contains("unmodified check or a separate reproduction script"),
            "{reason}"
        );
        assert!(record.not_exercised_reason().is_some());
    }

    /// P3: a bare `pytest` is scoped to the tests that reference the change.
    #[test]
    fn b1_a_bare_criterion_is_scoped_to_the_tests_that_reference_the_change() {
        let dir = b1_repo();
        let root = dir.path();
        let change = change_set(root).unwrap();
        let (scoped, note) =
            scope_bare_check(&Check::direct("pytest", &[]), root, &change).expect("scoped");
        assert_eq!(scoped.label, "pytest tests/test_similar.py");
        assert!(note.starts_with("scoped from `pytest`"), "{note}");

        let (scoped, _) =
            scope_bare_check(&Check::shell("python3 -m pytest -q"), root, &change).expect("scoped");
        assert_eq!(
            scoped.exec,
            Exec::Shell("python3 -m pytest -q 'tests/test_similar.py'".to_string())
        );
        // A command that already names its tests is left alone.
        assert!(scope_bare_check(
            &Check::direct("pytest", &["tests/test_parallel.py"]),
            root,
            &change
        )
        .is_none());
    }

    /// P3: a check cut off by its time box is NOT RUN (`timed_out`), never a
    /// failure.
    #[cfg(not(windows))]
    #[tokio::test]
    async fn b1_a_time_boxed_check_is_timed_out_not_a_failure() {
        let dir = tempfile::tempdir().unwrap();
        let mut params = v1_params("sleep 5", &[]);
        params.timeout_secs = Some(1);
        let result = VerifyTool::new()
            .verify_with_cwd(params, Some(dir.path()), None)
            .await;
        assert_ne!(result.is_error, Some(true), "a timeout is not a failure");
        assert!(!is_authoritative_pass(&result));
        let observation: VerificationObservation =
            serde_json::from_value(result.structured_content.clone().unwrap()).unwrap();
        assert_eq!(observation.verdict.as_deref(), Some(TIMED_OUT_VERDICT));
        assert!(
            text_of(&result).contains("NOT RUN (timed_out)"),
            "{}",
            text_of(&result)
        );
    }

    /// P6: heredoc scripts execute code and are genuine; an import-only
    /// heredoc or `node -e` is smoke.
    #[test]
    fn b1_heredoc_scripts_are_classified_like_inline_code() {
        for command in [
            "python - <<'PY'\nfrom pkg.similar import compute_total\nassert compute_total([1, None]) == 1\nPY",
            "python3 - <<PY\nimport subprocess, sys\nr = subprocess.run([sys.executable, '-m', 'pytest', 't.py'])\nassert r.returncode == 0\nPY",
            "cd /tmp && python3 <<\"EOF\"\nprint(sum([1, 2]))\nEOF",
            "node - <<'JS'\nconst m = require('./m');\nif (m.f() !== 2) process.exit(1);\nJS",
            "bash <<'SH'\npython3 -m pytest -q tests/test_x.py\nSH",
            "bash -c 'python3 repro.py'",
        ] {
            let classified = classify_command(command, None);
            assert_eq!(
                classified.class,
                CheckClass::Genuine,
                "`{command}` must be genuine: {classified:?}"
            );
        }
        let inline = classify_command("python - <<'PY'\nassert 1 + 1 == 2\nPY", None);
        assert!(
            inline.detail.contains("runs inline Python code"),
            "{}",
            inline.detail
        );
        for command in [
            "python3 - <<'PY'\nimport pkg\nPY",
            "node -e \"require('./lib')\"",
            "node -e 'console.log(1)'",
        ] {
            assert_eq!(
                v1_class(command),
                CheckClass::Smoke,
                "`{command}` must be smoke"
            );
        }
        // `<<` inside quoted code is not a heredoc.
        let (stripped, bodies) = extract_heredocs("python3 -c \"y = 2; x = 1 <<y; assert x == 4\"");
        assert!(bodies.is_empty());
        assert_eq!(stripped, "python3 -c \"y = 2; x = 1 <<y; assert x == 4\"");
        assert_eq!(
            v1_class("python3 -c \"y = 2; x = 1 <<y; assert x == 4\""),
            CheckClass::Genuine
        );
        // A heredoc body's last line is not the shell's exit status.
        let dir = tempfile::tempdir().unwrap();
        let result = pass_result(
            &[Check::shell(
                "python3 - <<'PY'\nassert True\nprint('done')\nPY",
            )],
            &["done".to_string()],
            dir.path(),
        );
        assert!(
            is_genuine_pass(&result),
            "{:?}",
            vacuous_pass_reason(&result)
        );
    }

    /// P4: installs, builds and test runs make side-effect files; writing a
    /// file, copying one, or running a script or generator does not.
    #[test]
    fn b1_install_build_and_test_commands_are_told_apart_from_file_writes() {
        for (command, kind) in [
            ("npm install", "install"),
            ("cd web && npm ci", "install"),
            ("yarn", "install"),
            ("pip install -e .", "install"),
            ("python3 -m pip install -r requirements.txt", "install"),
            ("npm run build", "build"),
            ("npx vite build", "build"),
            ("make", "build"),
            ("cargo build", "build"),
            ("python setup.py develop", "build"),
            ("npm test", "test"),
            ("python3 -m pytest -q tests", "test"),
            ("sh -c 'cargo test -p x'", "test"),
        ] {
            assert_eq!(
                install_build_or_test_kind(command),
                Some(kind),
                "`{command}`"
            );
        }
        for command in [
            "cat > src/new.py <<'EOF'\nx = 1\nEOF",
            "cp fixtures/a.json tests/fixtures/b.json",
            "mv old.py new.py",
            "touch src/__init__.py",
            "echo hi | tee notes.txt",
            "python3 scripts/generate.py",
            "node gen.js",
            "frobnicate --all",
        ] {
            assert_eq!(install_build_or_test_kind(command), None, "`{command}`");
        }
    }

    // ── S1/S2 (2026-09-29, b2 forensics) ────────────────────────────────────

    fn s1_check(discriminates: Discriminates) -> CheckRecord {
        CheckRecord {
            label: "python3 -m pytest tests/test_similar.py".to_string(),
            class: CheckClass::Genuine,
            detail: "runs the tests".to_string(),
            discriminates,
            ..CheckRecord::default()
        }
    }

    /// S1a: a check the host showed passes without the change too does not
    /// count as exercising it; discriminating and not-tested keep today's
    /// behaviour.
    #[test]
    fn s1_a_non_discriminating_check_does_not_count_as_exercising() {
        assert!(!s1_check(Discriminates::No).counts_as_exercising());
        assert!(s1_check(Discriminates::Yes).counts_as_exercising());
        assert!(s1_check(Discriminates::NotTested).counts_as_exercising());
        assert!(s1_check(Discriminates::No).counts_as_exercising_ignoring_discrimination());
        let record = VerificationRecord {
            checks: vec![s1_check(Discriminates::No)],
            ..VerificationRecord::default()
        };
        let why = record.not_exercised_reason().expect("does not count");
        assert!(why.contains("does not discriminate"), "{why}");
        // The verdict binding sets it aside: the S1c rule handles it.
        assert_eq!(
            record.not_exercised_reason_setting_discrimination_aside(),
            None
        );
        for state in [Discriminates::Yes, Discriminates::NotTested] {
            let record = VerificationRecord {
                checks: vec![s1_check(state)],
                ..VerificationRecord::default()
            };
            assert_eq!(record.not_exercised_reason(), None, "{state:?}");
        }
    }

    /// S1a: the record keeps discriminates, does not discriminate and
    /// unknown apart.
    #[test]
    fn s1_record_discrimination_keeps_three_states_apart() {
        let record = |states: &[Discriminates]| VerificationRecord {
            checks: states.iter().map(|s| s1_check(*s)).collect(),
            ..VerificationRecord::default()
        };
        assert_eq!(
            record(&[Discriminates::NotTested]).discrimination(),
            Discriminates::NotTested
        );
        assert_eq!(
            record(&[Discriminates::No]).discrimination(),
            Discriminates::No
        );
        assert_eq!(
            record(&[Discriminates::No, Discriminates::Yes]).discrimination(),
            Discriminates::Yes
        );
        assert_eq!(
            record(&[Discriminates::No, Discriminates::NotTested]).discrimination(),
            Discriminates::No
        );
        assert_eq!(
            VerificationRecord::default().discrimination(),
            Discriminates::NotTested
        );
        // A smoke check's comparison is not evidence either way.
        let mut smoke = s1_check(Discriminates::No);
        smoke.class = CheckClass::Smoke;
        let with_smoke = VerificationRecord {
            checks: vec![smoke],
            ..VerificationRecord::default()
        };
        assert_eq!(with_smoke.discrimination(), Discriminates::NotTested);
        let mut named = s1_check(Discriminates::No);
        named.discrimination_detail = Some("passed with the changed files restored".to_string());
        let comparison = VerificationRecord {
            checks: vec![named],
            ..VerificationRecord::default()
        }
        .non_discriminating_comparison();
        assert!(
            comparison.contains("passed with the changed files restored"),
            "{comparison}"
        );
    }

    /// S1e: the worker's statement that it could not reproduce the reported
    /// behaviour reaches the reviewer input and the PASS text.
    #[test]
    fn s1_a_not_reproduced_statement_is_shown_to_the_reviewer() {
        let mut record = VerificationRecord {
            checks: vec![s1_check(Discriminates::NotTested)],
            ..VerificationRecord::default()
        };
        assert!(!record.render().contains("reproduc"));
        record.reproduced = Some(false);
        assert!(
            record.render().contains(NOT_REPRODUCED_NOTE),
            "{}",
            record.render()
        );
        assert!(record.reach_note().contains("could NOT reproduce"));
        record.reproduced = Some(true);
        assert!(record.render().contains("it reproduced it"));
        assert!(!record.reach_note().contains("could NOT"));
        let json = serde_json::to_value(VerificationRecord::default()).unwrap();
        assert!(json.get("reproduced").is_none(), "absent when not stated");
    }

    /// S2: a Node command on a Python-only diff is dropped with a reason; a
    /// command whose ecosystem bootstrap failed is dropped; a matching
    /// command with a ready environment is kept.
    #[test]
    fn s2_criteria_are_dropped_unless_runnable_where_the_change_lives() {
        use std::collections::BTreeSet;
        let python_only = BTreeSet::from([Ecosystem::Python]);
        let node_ready = |_: Ecosystem| false;
        let node_failed = |e: Ecosystem| e == Ecosystem::Node;
        let python_failed = |e: Ecosystem| e == Ecosystem::Python;

        let node_criterion = "run `npm run test`";
        let dropped = criterion_drop_reason(node_criterion, &python_only, &node_ready)
            .expect("a Node command on a Python-only diff is dropped");
        assert!(dropped.contains("Node command"), "{dropped}");
        assert!(dropped.contains("Python"), "{dropped}");

        let both = BTreeSet::from([Ecosystem::Python, Ecosystem::Node]);
        let failed = criterion_drop_reason(node_criterion, &both, &node_failed)
            .expect("a failed bootstrap drops it");
        assert!(failed.contains("bootstrap failed"), "{failed}");

        let python_criterion = "`python -m pytest tests/test_similar.py` exits 0";
        assert_eq!(
            criterion_drop_reason(python_criterion, &python_only, &node_failed),
            None,
            "a matching command with a ready environment is kept"
        );
        assert!(criterion_drop_reason(python_criterion, &python_only, &python_failed).is_some());
        // Not known: nothing is dropped on the ecosystem ground.
        assert_eq!(
            criterion_drop_reason(node_criterion, &BTreeSet::new(), &node_ready),
            None
        );
        // No command, or one no ecosystem claims: kept.
        assert_eq!(
            criterion_drop_reason("the output mentions the flag", &python_only, &node_failed),
            None
        );
        assert_eq!(
            criterion_drop_reason("run `make check`", &python_only, &node_failed),
            None
        );
    }

    #[test]
    fn s2_command_ecosystem_reads_the_program() {
        for (command, expected) in [
            ("npm run test", Some(Ecosystem::Node)),
            ("cd web && yarn test", Some(Ecosystem::Node)),
            ("FOO=1 pytest -k x", Some(Ecosystem::Python)),
            ("python3 -m pytest tests", Some(Ecosystem::Python)),
            ("cargo test -p x", Some(Ecosystem::Rust)),
            ("go test ./...", Some(Ecosystem::Go)),
            ("make check", None),
            ("echo hi", None),
        ] {
            assert_eq!(command_ecosystem(command), expected, "`{command}`");
        }
    }

    /// S2: a criterion dropped by the ecosystem rule is `Dropped`, which is
    /// neither NOT RUN nor a reason to lower an approval.
    #[test]
    fn s2_a_dropped_criterion_is_not_unmet() {
        let record = VerificationRecord {
            checks: vec![s1_check(Discriminates::Yes)],
            criteria: vec![CriterionRecord {
                criterion: "run `npm run test`".to_string(),
                status: CriterionStatus::Dropped,
                reason: Some("dropped: `npm run test` is a Node command".to_string()),
            }],
            ..VerificationRecord::default()
        };
        assert!(record.criteria_not_run().is_empty());
        assert_eq!(record.not_exercised_reason(), None);
        assert!(record.render().contains("DROPPED"), "{}", record.render());
    }

    // ── T1/T2 (b3 forensics, sphinx-10323): failures that pre-date the change ─

    fn t2_ids(output: &str) -> Vec<String> {
        failing_test_ids(output).into_iter().collect()
    }

    /// T2: every runner format in [`FAILING_TEST_PATTERNS`] parses to the
    /// identifiers it names, and noise that looks similar does not.
    #[test]
    fn t2_each_runner_summary_parses_to_its_failing_ids() {
        // pytest: a failure, an error, a collection error; a captured log
        // line and a passed line are not failures.
        assert_eq!(
            t2_ids(
                "=== short test summary info ===\n\
                 FAILED tests/test_a.py::test_x - AssertionError: no\n\
                 ERROR tests/test_b.py::test_y\n\
                 ERROR tests/test_c.py - ImportError: nope\n\
                 ERROR    root:mod.py:12 something happened\n\
                 PASSED tests/test_d.py::test_z\n"
            ),
            vec![
                "tests/test_a.py::test_x".to_string(),
                "tests/test_b.py::test_y".to_string(),
                "tests/test_c.py".to_string(),
            ]
        );
        // cargo test.
        assert_eq!(
            t2_ids(
                "test tests::a ... ok\ntest tests::b ... FAILED\n\
                 test result: FAILED. 1 passed; 1 failed; 0 ignored\n"
            ),
            vec!["tests::b".to_string()]
        );
        // jest, with ANSI colour.
        assert_eq!(
            t2_ids(
                "\u{1b}[31mFAIL\u{1b}[39m src/a.test.js\n  \u{2715} adds numbers (5 ms)\n  \
                 \u{2713} subtracts\n"
            ),
            vec!["adds numbers".to_string(), "src/a.test.js".to_string()]
        );
        // vitest.
        assert_eq!(
            t2_ids(" FAIL  tests/a.test.ts > suite > adds\n"),
            vec!["tests/a.test.ts > suite > adds".to_string()]
        );
        // go test: the package line is not a test.
        assert_eq!(
            t2_ids(
                "--- FAIL: TestFoo (0.00s)\n    --- FAIL: TestFoo/sub (0.00s)\nFAIL\n\
                 FAIL\texample.com/pkg\t0.010s\n"
            ),
            vec!["TestFoo".to_string(), "TestFoo/sub".to_string()]
        );
        // unittest: the trailing `FAILED (failures=1)` is not an id.
        assert_eq!(
            t2_ids(
                "FAIL: test_a (tests.test_mod.Case)\nERROR: test_b (tests.test_mod.Case)\n\
                 FAILED (failures=1, errors=1)\n"
            ),
            vec![
                "test_a (tests.test_mod.Case)".to_string(),
                "test_b (tests.test_mod.Case)".to_string()
            ]
        );
        assert!(t2_ids("everything is fine\n").is_empty());
    }

    /// T1: the failure count a summary line states, when there is one.
    #[test]
    fn t2_failure_counts_come_from_the_last_summary_line() {
        assert_eq!(failure_count("=== 2 failed, 5 passed in 1s ==="), Some(2));
        assert_eq!(failure_count("FAILED (failures=2, errors=1)"), Some(3));
        assert_eq!(
            failure_count("test result: FAILED. 3 passed; 1 failed; 0 ignored"),
            Some(1)
        );
        assert_eq!(failure_count("boom\n"), None);
        assert_eq!(failure_count("0 errors found\n"), None);
    }

    fn t1_failed(exit_code: i32, output: &str) -> CheckOutcome {
        CheckOutcome::Failed {
            exit_code: Some(exit_code),
            output: output.to_string(),
        }
    }

    fn ai_change_set() -> ChangeSet {
        ChangeSet {
            root: PathBuf::from("."),
            base: "HEAD".to_string(),
            files: vec!["pkg/mod.py".to_string()],
            source_files: vec!["pkg/mod.py".to_string()],
            source_files_at_base: vec!["pkg/mod.py".to_string()],
            modules: Vec::new(),
            symbols: Vec::new(),
            all_readable: true,
        }
    }

    /// AI1: a failing whole-suite check over the time cap is re-run on the
    /// baseline for its failing ids only, with the same runner.
    #[test]
    fn ai1_a_failing_check_over_the_cap_reruns_only_its_failing_ids() {
        let output = "FAILED tests/test_a.py::test_x - boom\n\
                      FAILED tests/test_b.py::test_y[1] - boom\n";
        let ids = failing_test_ids(output);
        let scoped = scoped_rerun_check(&Check::shell("python -m pytest -q"), &ids)
            .expect("pytest ids are nameable");
        assert_eq!(
            scoped.label,
            "python -m pytest tests/test_a.py::test_x 'tests/test_b.py::test_y[1]'"
        );
        let cargo = failing_test_ids("test a::b::c ... FAILED\n");
        let scoped = scoped_rerun_check(&Check::shell("cargo test -p permagent --lib"), &cargo)
            .expect("cargo names are nameable");
        assert_eq!(
            scoped.label,
            "cargo test -p permagent --lib -- a::b::c --exact"
        );
        let go = failing_test_ids("--- FAIL: TestA/sub (0.00s)\n--- FAIL: TestB (0.00s)\n");
        let scoped = scoped_rerun_check(&Check::shell("go test ./..."), &go).unwrap();
        assert_eq!(scoped.label, "go test ./... -run '^(TestA|TestB)$'");
        // A compound command is never rewritten.
        assert!(scoped_rerun_check(&Check::shell("cd x && pytest"), &ids).is_none());
    }

    /// AI1: the scoped baseline's output names the same ids, so the failures
    /// are recognised as pre-existing; a scoped id that passes on the baseline
    /// stays new.
    #[test]
    fn ai1_the_scoped_baseline_identifies_pre_existing_failures() {
        let with = "FAILED t.py::a - x\nFAILED t.py::b - x\n";
        let base = t1_failed(1, "FAILED t.py::a - x\nFAILED t.py::b - x\n");
        match compare_failures(Some(1), with, &base, None, &|_| false) {
            FailureBaseline::PreExisting(found) => assert_eq!(found.count, 2),
            other => panic!("{other:?}"),
        }
        let base = t1_failed(1, "FAILED t.py::a - x\n");
        match compare_failures(Some(1), with, &base, None, &|_| false) {
            FailureBaseline::Mixed { new, old } => {
                assert_eq!(new, vec!["t.py::b".to_string()]);
                assert_eq!(old, vec!["t.py::a".to_string()]);
            }
            other => panic!("{other:?}"),
        }
    }

    /// AI1: ids that cannot be parsed keep today's "not possible" note.
    #[tokio::test]
    async fn ai1_unparseable_ids_keep_the_not_possible_note() {
        let dir = tempfile::tempdir().unwrap();
        let outcome = failure_baseline(
            &Check::shell("pytest"),
            dir.path(),
            &ai_change_set(),
            Some(1),
            "1 failed in 100s\n",
            Duration::from_secs(100),
            0,
            None,
        )
        .await;
        match outcome {
            FailureBaseline::Unavailable(note) => {
                assert!(
                    note.starts_with("Baseline comparison was not possible"),
                    "{note}"
                )
            }
            other => panic!("{other:?}"),
        }
    }

    /// AI2 helper contract: the phrases a FAIL message carries are the ones
    /// [`unsettled_failure_reason`] reads; a settled or plain failure is not.
    #[test]
    fn ai2_a_fail_with_no_baseline_comparison_is_unsettled() {
        let unsettled = fail_result_against_baseline(
            &Check::shell("pytest"),
            Some(1),
            "FAILED t.py::a\n",
            Some(&FailureBaseline::Unavailable(
                "Baseline comparison was not possible: the check took 125s.".to_string(),
            )),
        );
        let reason = unsettled_failure_reason(&unsettled).expect("unsettled");
        assert!(
            reason.starts_with("Baseline comparison was not possible"),
            "{reason}"
        );
        let settled = fail_result_against_baseline(
            &Check::shell("pytest"),
            Some(1),
            "FAILED t.py::a\n",
            Some(&FailureBaseline::AllNew {
                new: vec!["t.py::a".to_string()],
            }),
        );
        assert!(unsettled_failure_reason(&settled).is_none());
        assert!(
            unsettled_failure_reason(&fail_result(&Check::shell("pytest"), Some(1), "x")).is_none()
        );
    }

    /// AI2: the note compare_failures itself produces is one the reader knows.
    #[test]
    fn ai2_compare_failures_unavailable_note_is_read_as_unsettled() {
        let with = "3 failed in 1s\n";
        let base = t1_failed(1, "2 failed in 1s\n");
        let FailureBaseline::Unavailable(note) =
            compare_failures(Some(1), with, &base, None, &|_| false)
        else {
            panic!("expected unavailable");
        };
        assert!(
            UNSETTLED_BASELINE_PHRASES
                .iter()
                .any(|p| note.starts_with(p)),
            "{note}"
        );
    }

    /// AI3 helper: bare whole-suite detection.
    #[test]
    fn ai3_bare_whole_suite_commands_are_recognised() {
        for bare in [
            "pytest",
            "pytest -x -q",
            "python -m pytest",
            "uv run pytest",
            "cargo test",
            "cargo test --workspace -- --nocapture",
            "npm test",
            "npm run test",
            "go test ./...",
        ] {
            assert!(is_bare_whole_suite_command(bare), "{bare}");
        }
        for scoped in [
            "pytest tests/test_x.py",
            "pytest tests/test_x.py::test_y",
            "pytest -k thing",
            "python -m pytest tests",
            "cargo test -p permagent",
            "cargo test some_name",
            "go test ./pkg/...",
            "cd a && pytest",
            "npm test -- path",
        ] {
            assert!(!is_bare_whole_suite_command(scoped), "{scoped}");
        }
    }

    /// AI3 helper: a scoped command touches the change through a path, a test
    /// file's stem, or a directory.
    #[test]
    fn ai3_a_scoped_command_must_touch_the_changed_files() {
        let changed = vec!["pkg/lint/base.py".to_string()];
        assert!(scoped_command_touches_changes(
            "pytest tests/test_base.py::test_y",
            &changed
        ));
        assert!(scoped_command_touches_changes("pytest pkg/lint", &changed));
        assert!(!scoped_command_touches_changes(
            "pytest tests/test_other.py",
            &changed
        ));
    }

    /// AI4: a bare whole-suite criterion beside a targeted one is dropped with
    /// the reason; alone it stays and is annotated.
    #[test]
    fn ai4_a_bare_whole_suite_criterion_is_dropped_beside_a_targeted_one() {
        let bare = "run `pytest`".to_string();
        let targeted = "run `pytest tests/test_x.py::test_y`".to_string();
        let both = vec![bare.clone(), targeted.clone()];
        let reason = whole_suite_superseded_reason(&bare, &both).expect("dropped");
        assert!(reason.contains(WHOLE_SUITE_SUPERSEDED_REASON), "{reason}");
        assert!(whole_suite_superseded_reason(&targeted, &both).is_none());
        assert!(whole_suite_scope_note(&bare, &both).is_none());
        let alone = vec![bare.clone()];
        assert!(whole_suite_superseded_reason(&bare, &alone).is_none());
        assert_eq!(
            whole_suite_scope_note(&bare, &alone),
            Some(WHOLE_SUITE_SCOPE_NOTE)
        );
    }

    /// T1: the comparison itself, over every outcome of the baseline run.
    #[test]
    fn t1_comparing_failing_ids_with_the_baseline_run() {
        let with = "FAILED t.py::a - x\nFAILED t.py::b - x\n";
        let untouched = |_: &str| false;

        // The same failures on the baseline: pre-existing.
        match compare_failures(Some(1), with, &t1_failed(1, with), None, &untouched) {
            FailureBaseline::PreExisting(found) => {
                assert_eq!(
                    found.ids,
                    vec!["t.py::a".to_string(), "t.py::b".to_string()]
                );
                assert_eq!(found.count, 2);
                assert!(found.fixed_by_change.is_empty());
                assert_eq!(found.discrimination().0, Discriminates::No);
            }
            other => panic!("{other:?}"),
        }

        // A failure only on the baseline was fixed by the change: the check
        // discriminates.
        match compare_failures(
            Some(1),
            with,
            &t1_failed(1, "FAILED t.py::a\nFAILED t.py::b\nFAILED t.py::c\n"),
            None,
            &untouched,
        ) {
            FailureBaseline::PreExisting(found) => {
                assert_eq!(found.fixed_by_change, vec!["t.py::c".to_string()]);
                assert_eq!(found.discrimination().0, Discriminates::Yes);
            }
            other => panic!("{other:?}"),
        }

        // One new, one pre-existing.
        assert_eq!(
            compare_failures(
                Some(1),
                with,
                &t1_failed(1, "FAILED t.py::a\n"),
                None,
                &untouched
            ),
            FailureBaseline::Mixed {
                new: vec!["t.py::b".to_string()],
                old: vec!["t.py::a".to_string()]
            }
        );

        // A failure in a file the diff changed is never pre-existing.
        let in_changed_file = |id: &str| id.starts_with("t.py");
        assert_eq!(
            compare_failures(Some(1), with, &t1_failed(1, with), None, &in_changed_file),
            FailureBaseline::AllNew {
                new: vec!["t.py::a".to_string(), "t.py::b".to_string()]
            }
        );

        // The baseline passes: everything is new.
        assert_eq!(
            compare_failures(
                Some(1),
                with,
                &CheckOutcome::Passed {
                    output: String::new()
                },
                None,
                &untouched
            ),
            FailureBaseline::AllNew {
                new: vec!["t.py::a".to_string(), "t.py::b".to_string()]
            }
        );

        // Ids unreadable, the same failure count and exit status: pre-existing
        // by count. A different exit status, or no count at all: not possible.
        match compare_failures(
            Some(1),
            "2 failed in 1s\n",
            &t1_failed(1, "2 failed in 1s\n"),
            None,
            &untouched,
        ) {
            FailureBaseline::PreExisting(found) => {
                assert!(found.ids.is_empty());
                assert_eq!(found.count, 2);
            }
            other => panic!("{other:?}"),
        }
        for (with_exit, base) in [
            (1, t1_failed(2, "2 failed in 1s\n")),
            (1, t1_failed(1, "boom\n")),
        ] {
            match compare_failures(Some(with_exit), "2 failed in 1s\n", &base, None, &untouched) {
                FailureBaseline::Unavailable(note) => {
                    assert!(note.contains("comparison was not possible"), "{note}")
                }
                other => panic!("{other:?}"),
            }
        }

        // The baseline failed for an environment reason, or never finished.
        for base in [
            t1_failed(127, "sh: pytest: command not found\n"),
            CheckOutcome::TimedOut,
        ] {
            match compare_failures(Some(1), with, &base, None, &untouched) {
                FailureBaseline::Unavailable(note) => {
                    assert!(note.contains("baseline"), "{note}");
                    assert!(note.contains("pre-date"), "{note}");
                }
                other => panic!("{other:?}"),
            }
        }
    }

    /// A repository in the pylint shape ([`b1_repo`]: `pkg/similar.py` fixed
    /// on a goal branch) and a fake `pytest` outside it that prints
    /// `with_change` when the fix is in place and `baseline` (exiting
    /// `baseline_exit`) when it has been restored to the baseline. Returns the
    /// shim directory, the command to verify, and the file that counts runs.
    #[cfg(not(windows))]
    fn t1_shim(
        with_change: &str,
        baseline: &str,
        baseline_exit: i32,
    ) -> (tempfile::TempDir, String, PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let shim = tempfile::tempdir().unwrap();
        let counter = shim.path().join("runs");
        let script = format!(
            "#!/bin/sh\necho run >> {counter}\nif grep -q 'is not None' pkg/similar.py; then\n\
             cat <<'EOF'\n{with_change}\nEOF\nexit 1\nfi\ncat <<'EOF'\n{baseline}\nEOF\n\
             exit {baseline_exit}\n",
            counter = counter.display()
        );
        let path = shim.path().join("pytest");
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        let command = format!(
            "PATH={}:$PATH pytest tests/test_similar.py",
            shim.path().display()
        );
        (shim, command, counter)
    }

    #[cfg(not(windows))]
    fn t1_params(command: String) -> VerifyParams {
        VerifyParams {
            command: Some(command),
            path: None,
            timeout_secs: Some(60),
            scope: None,
            risk: None,
            changed_paths: None,
            acceptance_criteria: Some(Vec::new()),
            reproduced: None,
        }
    }

    #[cfg(not(windows))]
    fn t1_runs(counter: &Path) -> usize {
        std::fs::read_to_string(counter)
            .unwrap_or_default()
            .lines()
            .count()
    }

    /// T1/T3 (sphinx-10323): the failures are the same with the change
    /// restored to the baseline — a pass with pre-existing failures, named,
    /// with no "fix these" tail, a state of its own in the record, and a
    /// check that does not discriminate.
    #[cfg(not(windows))]
    #[tokio::test]
    async fn t1_failures_identical_on_the_baseline_pass_with_pre_existing_failures() {
        let dir = b1_repo();
        let root = dir.path();
        let both = "FAILED tests/test_env.py::test_markup - assert 1 == 2\n\
                    FAILED tests/test_env.py::test_lines - assert 1 == 2\n2 failed in 0.1s";
        let (_shim, command, counter) = t1_shim(both, both, 1);
        let result = VerifyTool::new()
            .verify_with_cwd(t1_params(command), Some(root), None)
            .await;
        let text = text_of(&result).to_string();
        assert_ne!(result.is_error, Some(true), "{text}");
        assert!(
            text.starts_with("PASS with 2 pre-existing failure(s)"),
            "{text}"
        );
        assert!(text.contains("tests/test_env.py::test_markup"), "{text}");
        assert!(text.contains("tests/test_env.py::test_lines"), "{text}");
        assert!(text.contains("not yours to fix"), "{text}");
        assert!(!text.contains("Fix what these errors point to"), "{text}");
        assert!(is_authoritative_pass(&result));
        assert_eq!(
            t1_runs(&counter),
            2,
            "one run with the change, one baseline run"
        );

        let record = verification_record(&result).expect("a record");
        let entry = &record.checks[0];
        let found = entry.pre_existing_failures.as_ref().expect("its own state");
        assert_eq!(found.count, 2);
        assert_eq!(entry.discriminates, Discriminates::No);
        assert!(record.render().contains("pre_existing_failures: 2"));
        assert!(record.not_exercised_reason().is_some());
        assert_eq!(
            std::fs::read_to_string(root.join("pkg/similar.py")).unwrap(),
            B1_MOD_FIXED,
            "the worktree is restored"
        );
        assert!(b1_git(root, &["status", "--porcelain"]).is_empty());
    }

    /// T1: one failure is new with the change and one was already there —
    /// an ordinary FAIL that separates them and asks for the new one only.
    #[cfg(not(windows))]
    #[tokio::test]
    async fn t1_a_new_failure_beside_a_pre_existing_one_fails_and_separates_them() {
        let dir = b1_repo();
        let with = "FAILED tests/test_env.py::test_markup - x\n\
                    FAILED tests/test_similar.py::test_total - x";
        let baseline = "FAILED tests/test_env.py::test_markup - x";
        let (_shim, command, counter) = t1_shim(with, baseline, 1);
        let result = VerifyTool::new()
            .verify_with_cwd(t1_params(command), Some(dir.path()), None)
            .await;
        let text = text_of(&result).to_string();
        assert_eq!(result.is_error, Some(true), "{text}");
        assert!(text.starts_with("FAIL"), "{text}");
        assert!(
            text.contains("new with your change: tests/test_similar.py::test_total"),
            "{text}"
        );
        assert!(
            text.contains("Already failing before your change: tests/test_env.py::test_markup"),
            "{text}"
        );
        assert!(text.contains("only those"), "{text}");
        assert!(!text.contains("Fix what these errors point to"), "{text}");
        assert_eq!(t1_runs(&counter), 2);
    }

    /// Lane V2: a baseline record as the dispatch hook writes it.
    fn v2_record(
        runner: &str,
        status: crate::agents::platform_extensions::baseline_tests::BaselineStatus,
        ids: &[&str],
    ) -> crate::agents::platform_extensions::baseline_tests::BaselineTests {
        use crate::agents::platform_extensions::baseline_tests::{BaselineScope, BaselineTests};
        let mut record = BaselineTests::unverified("");
        record.command = format!("python tests/runtests.py {runner}");
        record.scope = BaselineScope::Related;
        record.runner = runner.to_string();
        record.failing_ids = ids.iter().map(|s| s.to_string()).collect();
        record.status = status;
        record
    }

    /// Lane V2 (b14, django-11790): the detected whole-suite runtests check is
    /// scoped to the related label, and that label is what is reported.
    #[test]
    fn v2_a_detected_runtests_check_is_scoped_to_the_changed_paths_tests() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("tests/forms_tests")).unwrap();
        std::fs::create_dir_all(root.join("tests/auth_tests")).unwrap();
        std::fs::write(root.join("tests/runtests.py"), "").unwrap();
        let check = Check::direct("python", &["tests/runtests.py"]);
        let hint = vec!["django/forms/widgets.py".to_string()];
        let (scoped, note) = scope_detected_runtests(&check, root, &hint).expect("scoped");
        assert_eq!(scoped.label, "python tests/runtests.py forms_tests");
        assert!(note.contains("forms_tests"), "{note}");
        // Nothing related keeps the whole suite; an explicit-shaped check
        // (extra args) and a non-runtests check are left alone.
        let unrelated = vec!["django/zzz/none.py".to_string()];
        assert!(scope_detected_runtests(&check, root, &unrelated).is_none());
        let typed = Check::direct("python", &["tests/runtests.py", "auth_tests"]);
        assert!(scope_detected_runtests(&typed, root, &hint).is_none());
        assert!(scope_detected_runtests(&Check::direct("pytest", &[]), root, &hint).is_none());
    }

    /// Lane V2: failures that are all in the record's set are pre-existing,
    /// and the record is the stated source.
    #[test]
    fn v2_failures_all_in_the_baseline_record_are_pre_existing() {
        use crate::agents::platform_extensions::baseline_tests::BaselineStatus;
        let check = Check::direct("python", &["tests/runtests.py", "forms_tests"]);
        let record = v2_record("runtests", BaselineStatus::Verified, &["test_x (a.B)"]);
        let output = "FAIL: test_x (a.B)\n\nFAILED (failures=1)";
        let found =
            pre_existing_from_baseline_record(&record, &check, output).expect("pre-existing");
        assert_eq!(found.ids, vec!["test_x (a.B)".to_string()]);
        assert_eq!(found.count, 1);
        assert_eq!(found.source.as_deref(), Some("baseline_record"));
        // Another runner's record, or an unverified one, never matches.
        let other = v2_record("pytest", BaselineStatus::Verified, &["test_x (a.B)"]);
        assert!(pre_existing_from_baseline_record(&other, &check, output).is_none());
        let unverified = v2_record("runtests", BaselineStatus::Unverified, &["test_x (a.B)"]);
        assert!(pre_existing_from_baseline_record(&unverified, &check, output).is_none());
    }

    /// Lane V2: one failure outside the record's set keeps the failure (the
    /// caller falls back to the baseline re-run); so does unreadable output.
    #[test]
    fn v2_a_failure_not_in_the_baseline_record_stays_a_failure() {
        use crate::agents::platform_extensions::baseline_tests::BaselineStatus;
        let check = Check::direct("python", &["tests/runtests.py", "forms_tests"]);
        let record = v2_record("runtests", BaselineStatus::Verified, &["test_x (a.B)"]);
        let output = "FAIL: test_x (a.B)\nFAIL: test_y (a.C)\n\nFAILED (failures=2)";
        assert!(pre_existing_from_baseline_record(&record, &check, output).is_none());
        assert!(pre_existing_from_baseline_record(&record, &check, "boom").is_none());
    }

    /// T1: output that names no test and states no count on either run, with
    /// the same exit status: no comparison is possible, and the result is
    /// today's FAIL with a sentence saying so.
    #[cfg(not(windows))]
    #[tokio::test]
    async fn t1_unreadable_output_says_the_comparison_was_not_possible() {
        let dir = b1_repo();
        let (_shim, command, _counter) = t1_shim("boom", "boom", 1);
        let result = VerifyTool::new()
            .verify_with_cwd(t1_params(command), Some(dir.path()), None)
            .await;
        let text = text_of(&result).to_string();
        assert_eq!(result.is_error, Some(true), "{text}");
        assert!(text.contains("comparison was not possible"), "{text}");
        assert!(text.contains("Fix what these errors point to"), "{text}");
    }

    /// T1: the baseline run itself cannot run (exit 127): today's FAIL plus a
    /// line saying the baseline could not be run.
    #[cfg(not(windows))]
    #[tokio::test]
    async fn t1_a_baseline_run_that_hits_exit_127_is_noted_and_the_fail_is_unchanged() {
        let dir = b1_repo();
        let with = "FAILED tests/test_env.py::test_markup - x";
        let (_shim, command, _counter) = t1_shim(with, "", 127);
        let result = VerifyTool::new()
            .verify_with_cwd(t1_params(command), Some(dir.path()), None)
            .await;
        let text = text_of(&result).to_string();
        assert_eq!(result.is_error, Some(true), "{text}");
        assert!(text.contains("The baseline could not be run"), "{text}");
        assert!(text.contains("exit 127"), "{text}");
        assert!(text.contains("Fix what these errors point to"), "{text}");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("pkg/similar.py")).unwrap(),
            B1_MOD_FIXED
        );
    }

    /// T1/T4: with nothing changed in the worktree there is no baseline to
    /// compare with, so the failing check runs once and fails as before.
    #[cfg(not(windows))]
    #[tokio::test]
    async fn t1_no_diff_means_no_baseline_run() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("pkg")).unwrap();
        std::fs::write(dir.path().join("pkg/similar.py"), B1_MOD_FIXED).unwrap();
        let with = "FAILED tests/test_env.py::test_markup - x";
        let (_shim, command, counter) = t1_shim(with, with, 1);
        let result = VerifyTool::new()
            .verify_with_cwd(t1_params(command), Some(dir.path()), None)
            .await;
        let text = text_of(&result).to_string();
        assert_eq!(result.is_error, Some(true), "{text}");
        assert!(text.contains("Fix what these errors point to"), "{text}");
        assert!(!text.contains("Baseline comparison"), "{text}");
        assert_eq!(t1_runs(&counter), 1, "no baseline run without a diff");
    }

    // ── AB1/AB2/AB3 (b5 dschat forensics) ───────────────────────────────────

    /// AB1: every check run gets bytecode isolation: bytecode is never
    /// written, and the cache prefix is a directory created for that run and
    /// removed afterwards.
    #[cfg(not(windows))]
    #[tokio::test]
    async fn ab1_a_check_run_gets_a_fresh_pycache_prefix_that_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let check = Check::shell(
            "printf '%s|%s' \"$PYTHONDONTWRITEBYTECODE\" \"$PYTHONPYCACHEPREFIX\"; \
             test -d \"$PYTHONPYCACHEPREFIX\"",
        );
        let mut prefixes = Vec::new();
        for _ in 0..2 {
            let CheckOutcome::Passed { output } = run_check(&check, dir.path(), 10, None).await
            else {
                panic!("the check must pass: the prefix directory exists while it runs");
            };
            let (flag, prefix) = output.trim().split_once('|').expect("two values");
            assert_eq!(flag, "1", "{output}");
            let prefix = prefix.lines().next().unwrap_or_default().trim();
            assert!(!prefix.is_empty(), "{output}");
            assert!(
                !Path::new(prefix).exists(),
                "the run's cache prefix is removed afterwards: {prefix}"
            );
            prefixes.push(prefix.to_string());
        }
        assert_ne!(prefixes[0], prefixes[1], "a fresh prefix per run");
    }

    /// AB1: a baseline swap and its restore each move the file's mtime at
    /// least two seconds from the file they replaced and drop the `.pyc`
    /// beside it (a same-size rewrite within one second read stale bytecode).
    #[test]
    fn ab1_a_swap_and_a_restore_change_the_mtime_and_remove_the_bytecode() {
        let dir = b1_repo();
        let root = dir.path().canonicalize().unwrap();
        let change = change_set(&root).unwrap();
        let files = vec!["pkg/similar.py".to_string()];
        let target = root.join("pkg/similar.py");
        let cache = root.join("pkg/__pycache__");
        std::fs::create_dir_all(&cache).unwrap();
        let stale = cache.join("similar.cpython-311.pyc");
        let other = cache.join("other.cpython-311.pyc");
        let gap = |a: std::time::SystemTime, b: std::time::SystemTime| {
            a.duration_since(b)
                .or_else(|_| b.duration_since(a))
                .unwrap()
        };
        let mtime = || modified_time(&target).unwrap();

        std::fs::write(&stale, b"stale").unwrap();
        std::fs::write(&other, b"keep").unwrap();
        let before = mtime();
        let mut swap = BaselineSwap::apply(&root, &change.base, &files).unwrap();
        let swapped = mtime();
        assert!(
            gap(swapped, before) >= Duration::from_secs(2),
            "{swapped:?} vs {before:?}"
        );
        assert!(!stale.exists(), "the swapped file's bytecode is removed");
        assert!(other.exists(), "another module's bytecode is left alone");

        std::fs::write(&stale, b"stale").unwrap();
        swap.restore().unwrap();
        let restored = mtime();
        assert!(
            gap(restored, swapped) >= Duration::from_secs(2),
            "{restored:?} vs {swapped:?}"
        );
        assert!(!stale.exists(), "the restored file's bytecode is removed");
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            B1_MOD_FIXED,
            "restored byte for byte"
        );
    }

    /// AB2: an `xfail` on a test the attempt ADDED is not a turned-off test;
    /// an `xfail` added to a test the baseline holds without it still is.
    #[test]
    fn ab2_a_marker_on_a_new_test_is_not_a_definition_change() {
        let dir = b1_repo();
        let root = dir.path();
        let check = Check::direct("pytest", &["tests/test_similar.py"]);
        let mut text = std::fs::read_to_string(root.join("tests/test_similar.py")).unwrap();
        text.push_str(
            "\n\n@pytest.mark.xfail(reason=\"known\")\ndef test_new_case():\n    assert \
             compute_total([]) == 0\n",
        );
        std::fs::write(root.join("tests/test_similar.py"), &text).unwrap();
        let change = change_set(root).unwrap();
        assert_eq!(definition_change(&check, root, &change), None);

        // The same marker on the test the baseline already held.
        let existing = std::fs::read_to_string(root.join("tests/test_similar.py"))
            .unwrap()
            .replace("def test_total():", "@pytest.mark.xfail\ndef test_total():");
        std::fs::write(root.join("tests/test_similar.py"), existing).unwrap();
        let change = change_set(root).unwrap();
        let changed = definition_change(&check, root, &change).expect("an existing test is off");
        assert!(
            changed.contains("an existing test was turned off"),
            "{changed}"
        );
        assert!(changed.contains("@pytest.mark.xfail"), "{changed}");
    }

    /// AB3: a check whose source patches a symbol of a changed file is
    /// mechanism-coupled; the same patch of an unchanged module, and a check
    /// that only compares an observable, are not.
    #[test]
    fn ab3_patching_the_changed_file_couples_a_check_to_its_mechanism() {
        let dir = b1_repo();
        let root = dir.path();
        std::fs::write(
            root.join("tests/test_spy.py"),
            "from unittest import mock\nfrom pkg import similar\n\n\ndef test_spy():\n    with \
             mock.patch.object(similar, \"compute_total\") as spy:\n        \
             similar.compute_total([1])\n    spy.assert_called_once()\n",
        )
        .unwrap();
        std::fs::write(
            root.join("tests/test_other.py"),
            "import os\nfrom unittest import mock\n\n\ndef test_other():\n    with \
             mock.patch.object(os.path, \"exists\", return_value=True):\n        assert \
             os.path.exists(\"x\")\n",
        )
        .unwrap();
        let change = change_set(root).unwrap();
        let coupled = mechanism_coupling(
            &Check::direct("pytest", &["tests/test_spy.py"]),
            root,
            &change,
        )
        .expect("the spy targets the changed module");
        assert!(coupled.contains("mock.patch.object"), "{coupled}");
        assert!(mechanism_coupling(
            &Check::direct("pytest", &["tests/test_other.py"]),
            root,
            &change
        )
        .is_none());
        // Output compared at an entry point: not coupled, as before.
        assert!(mechanism_coupling(
            &Check::direct("pytest", &["tests/test_similar.py"]),
            root,
            &change
        )
        .is_none());
        assert!(mechanism_coupling(
            &Check::shell("python3 -c 'from pkg.similar import compute_total; print(compute_total([1, None]))'"),
            root,
            &change
        )
        .is_none());
        // A shell command that patches the changed module is coupled too.
        assert!(mechanism_coupling(
            &Check::shell("python3 -c 'from unittest import mock; import pkg.similar as s; mock.patch(\"pkg.similar.compute_total\")'"),
            root,
            &change
        )
        .is_some());
    }

    /// AB3: the baseline comparison classes a check that fails on the baseline
    /// only because of a patch as mechanism-coupled, and a plain failing check
    /// still discriminates. The record renders the note for the reviewer.
    #[cfg(not(windows))]
    #[tokio::test]
    async fn ab3_the_baseline_comparison_classes_a_coupled_check_and_the_record_says_so() {
        let dir = b1_repo();
        let root = dir.path();
        let change = change_set(root).unwrap();
        let coupled = Check::shell(
            "grep -q 'is not None' pkg/similar.py # mock.patch.object(similar, \"compute_total\")",
        );
        let (verdict, detail) = baseline_discrimination(&coupled, root, &change, 10, None).await;
        assert_eq!(verdict, Discriminates::MechanismCoupled, "{detail}");
        assert!(detail.contains("mock.patch.object"), "{detail}");
        let plain = Check::shell("grep -q 'is not None' pkg/similar.py");
        let (verdict, detail) = baseline_discrimination(&plain, root, &change, 10, None).await;
        assert_eq!(verdict, Discriminates::Yes, "{detail}");

        let record = VerificationRecord {
            checks: vec![CheckRecord {
                label: "pytest tests/test_spy.py".to_string(),
                class: CheckClass::Genuine,
                discriminates: Discriminates::MechanismCoupled,
                discrimination_detail: Some(detail),
                ..CheckRecord::default()
            }],
            criteria: Vec::new(),
            reproduced: None,
        };
        assert_eq!(record.discrimination(), Discriminates::MechanismCoupled);
        assert!(record
            .render()
            .contains(crate::cost_router::review_gate::MECHANISM_COUPLED_NOTE));
    }

    // ── AG2 (2026-09-30, b7 forensics): the entry-point rule ─────────────────

    fn ag2_observable() -> IssueObservable {
        extract_issue_observable(
            "Reproduce:\n```python\nfrom shapes import render_circle\nprint(render_circle(radius=2))\n```\nIt should print `<circle r=\"2\">`.",
        )
    }

    fn ag2_judge(command: &str, observable: &IssueObservable) -> CheckRecord {
        let dir = tempfile::tempdir().unwrap();
        let mut record = VerificationRecord {
            checks: vec![s1_check(Discriminates::Yes)],
            ..VerificationRecord::default()
        };
        apply_entry_point_rule(
            &mut record,
            &[Check::shell(command)],
            dir.path(),
            observable,
        );
        record.checks.remove(0)
    }

    #[test]
    fn ag2_a_check_that_calls_the_issue_entry_point_stays_discriminating() {
        let check = ag2_judge(
            "python3 - <<'EOF'\nfrom shapes import render_circle\nassert render_circle(2) == 'x'\nEOF",
            &ag2_observable(),
        );
        assert_eq!(check.discriminates, Discriminates::Yes);
        let detail = check.discrimination_detail.unwrap_or_default();
        assert!(detail.contains("`render_circle`"), "{detail}");
    }

    #[test]
    fn ag2_a_check_that_calls_none_of_them_is_off_target() {
        let check = ag2_judge(
            "python3 - <<'EOF'\nfrom shapes import _internal_helper\nassert _internal_helper(2)\nEOF",
            &ag2_observable(),
        );
        assert_eq!(check.discriminates, Discriminates::OffTarget);
        let detail = check.discrimination_detail.clone().unwrap_or_default();
        assert!(
            detail.contains("does not exercise `render_circle`"),
            "{detail}"
        );
        assert!(detail.contains("expected behaviour is"), "{detail}");
        let record = VerificationRecord {
            checks: vec![check],
            ..VerificationRecord::default()
        };
        assert_eq!(record.discrimination(), Discriminates::OffTarget);
        assert_eq!(record.off_target_note().as_deref(), Some(detail.as_str()));
        // A genuinely discriminating check beside it still wins.
        let with_yes = VerificationRecord {
            checks: vec![record.checks[0].clone(), s1_check(Discriminates::Yes)],
            ..VerificationRecord::default()
        };
        assert_eq!(with_yes.discrimination(), Discriminates::Yes);
    }

    #[test]
    fn ag2_an_issue_with_no_entry_point_keeps_todays_rule_and_says_so() {
        let check = ag2_judge(
            "python3 - <<'EOF'\nassert 1\nEOF",
            &extract_issue_observable("Tidy the module layout and rename a few helpers."),
        );
        assert_eq!(check.discriminates, Discriminates::Yes);
        assert!(check
            .discrimination_detail
            .unwrap_or_default()
            .contains(ISSUE_NAMES_NO_ENTRY_POINT));
    }

    #[test]
    fn ag2_a_check_whose_source_cannot_be_read_is_left_as_it_was() {
        let check = ag2_judge("make check", &ag2_observable());
        assert_eq!(check.discriminates, Discriminates::Yes);
        assert!(check
            .discrimination_detail
            .unwrap_or_default()
            .contains("could not be read"));
    }

    // ── 2026-09-30 (AP1-AP3): verification misreadings ─────────────────────

    const AP_TEST_FILE: &str = "def test_a():\n    assert 1 == 2\n\n\n@xfail\ndef test_b():\n    x = 1\n    assert x == 2\n\n\ndef test_c():\n    pass\n";

    /// Lines 1-2 are `test_a`, 5-8 `test_b` (decorator included), 11-12 `test_c`.
    fn ap_diff(hunk_header: &str) -> String {
        format!("diff --git a/t.py b/t.py\n--- a/t.py\n+++ b/t.py\n{hunk_header}\n+x\n")
    }

    #[test]
    fn ap_hunks_map_to_test_functions() {
        // A hunk inside test_c only.
        let diff = ap_diff("@@ -11,0 +12,1 @@");
        assert_eq!(
            test_changed_by_hunks("t.py::test_a", AP_TEST_FILE, &diff),
            Some(false)
        );
        assert_eq!(
            test_changed_by_hunks("t.py::test_b", AP_TEST_FILE, &diff),
            Some(false)
        );
        assert_eq!(
            test_changed_by_hunks("t.py::test_c", AP_TEST_FILE, &diff),
            Some(true)
        );
        // A change to the decorator line belongs to test_b.
        let decorator = ap_diff("@@ -5 +5 @@");
        assert_eq!(
            test_changed_by_hunks("t.py::test_b[p1]", AP_TEST_FILE, &decorator),
            Some(true)
        );
        // Unknown mapping: no `::`, or the def is not in the file.
        assert_eq!(test_changed_by_hunks("t.py", AP_TEST_FILE, &diff), None);
        assert_eq!(
            test_changed_by_hunks("t.py::test_zzz", AP_TEST_FILE, &diff),
            None
        );
    }

    #[test]
    fn ap_touched_file_failure_is_pre_existing_unless_the_diff_modifies_that_test() {
        let with = "FAILED t.py::test_a - assert 1 == 2\nFAILED t.py::test_b - assert 1 == 2\n";
        let base = t1_failed(1, with);
        let touched = |id: &str| id.starts_with("t.py");

        // Hunks touch neither test: both pre-existing, and the rule is recorded.
        match compare_failures_by_hunks(Some(1), with, &base, None, &touched, &|_| Some(false)) {
            FailureBaseline::PreExisting(found) => {
                assert_eq!(found.count, 2);
                assert_eq!(
                    found.rule.as_deref(),
                    Some(RULE_TOUCHED_FILE_TEST_UNCHANGED)
                );
            }
            other => panic!("{other:?}"),
        }
        // The diff modifies test_b: new; test_a stays old.
        let only_b = |id: &str| Some(id.ends_with("test_b"));
        assert_eq!(
            compare_failures_by_hunks(Some(1), with, &base, None, &touched, &only_b),
            FailureBaseline::Mixed {
                new: vec!["t.py::test_b".to_string()],
                old: vec!["t.py::test_a".to_string()]
            }
        );
        // Unknown mapping: today's verdict, new.
        assert_eq!(
            compare_failures_by_hunks(Some(1), with, &base, None, &touched, &|_| None),
            FailureBaseline::AllNew {
                new: vec!["t.py::test_a".to_string(), "t.py::test_b".to_string()]
            }
        );
        // A different failure message on the baseline: new.
        let other_base = t1_failed(
            1,
            "FAILED t.py::test_a - KeyError: 'x'\nFAILED t.py::test_b - assert 1 == 2\n",
        );
        assert_eq!(
            compare_failures_by_hunks(Some(1), with, &other_base, None, &touched, &|_| Some(false)),
            FailureBaseline::Mixed {
                new: vec!["t.py::test_a".to_string()],
                old: vec!["t.py::test_b".to_string()]
            }
        );
        // Fails only with the change: new whatever the hunks say.
        let base_a = t1_failed(1, "FAILED t.py::test_a - assert 1 == 2\n");
        assert_eq!(
            compare_failures_by_hunks(Some(1), with, &base_a, None, &touched, &|_| Some(false)),
            FailureBaseline::Mixed {
                new: vec!["t.py::test_b".to_string()],
                old: vec!["t.py::test_a".to_string()]
            }
        );
    }

    fn ap_shell_rows(commands: &[(&str, &str, i64)]) -> Vec<(String, serde_json::Value)> {
        let mut rows = Vec::new();
        for (n, (command, output, exit)) in commands.iter().enumerate() {
            let id = format!("s{n}");
            rows.push(transcript_call(
                &id,
                "developer__shell",
                json!({"command": command}),
            ));
            rows.push(transcript_result(
                &id,
                output,
                json!({"stdout": output, "stderr": "", "exit_code": exit}),
            ));
        }
        rows
    }

    const AP_FAILING_RUN: &str =
        "AssertionError: assert 1 == 2\n=== 1 failed, 1 passed in 0.10s ===\n";

    #[test]
    fn ap_baseline_proof_run_is_not_a_code_failure() {
        // stash, failing run, pop: the failure is the baseline's.
        let rows = ap_shell_rows(&[
            ("git stash", "Saved working directory", 0),
            ("python3 -m pytest t.py -q", AP_FAILING_RUN, 1),
            ("git stash pop", "", 0),
        ]);
        let attempts = verification_attempts(&rows, None);
        assert_eq!(attempts.len(), 1, "{attempts:?}");
        assert_eq!(
            attempts[0].shell.as_ref().unwrap().attribution,
            FailureAttribution::BaselineProof
        );
        assert!(!attempts[0].code_failure);
        // The salvage veto reads `code_failure`: nothing to veto on.
        assert!(!attempts.iter().any(|a| a.code_failure));

        // Checkout of a rev over the file, run in a compound command, restore.
        let rows = ap_shell_rows(&[
            ("git checkout abc123 -- pkg/add.py", "", 0),
            ("python3 -m pytest t.py -q", AP_FAILING_RUN, 1),
            ("git checkout HEAD -- pkg/add.py", "", 0),
        ]);
        let attempts = verification_attempts(&rows, None);
        assert_eq!(
            attempts[0].shell.as_ref().unwrap().attribution,
            FailureAttribution::BaselineProof
        );
        // All in one command.
        let rows = ap_shell_rows(&[(
            "git stash && python3 -m pytest t.py -q; git stash pop",
            AP_FAILING_RUN,
            1,
        )]);
        assert!(!verification_attempts(&rows, None)[0].code_failure);
    }

    #[test]
    fn ap_plain_failing_run_stays_a_code_failure() {
        let rows = ap_shell_rows(&[("python3 -m pytest t.py -q", AP_FAILING_RUN, 1)]);
        let attempts = verification_attempts(&rows, None);
        assert_eq!(
            attempts[0].shell.as_ref().unwrap().attribution,
            FailureAttribution::Code
        );
        assert!(attempts.iter().any(|a| a.code_failure), "the veto holds");
        // A stash with no restore after the run does not make it a proof.
        let rows = ap_shell_rows(&[
            ("git stash", "", 0),
            ("python3 -m pytest t.py -q", AP_FAILING_RUN, 1),
        ]);
        assert!(verification_attempts(&rows, None)[0].code_failure);
        // Nor does a restore with no baseline action before.
        let rows = ap_shell_rows(&[
            ("python3 -m pytest t.py -q", AP_FAILING_RUN, 1),
            ("git stash pop", "", 0),
        ]);
        assert!(verification_attempts(&rows, None)[0].code_failure);
    }

    /// b19 (sphinx-9320): whether `pid` is still a live process. A zombie that
    /// init has not yet reaped counts as dead for these tests, so poll briefly.
    #[cfg(unix)]
    fn process_is_alive(pid: i32) -> bool {
        for _ in 0..50 {
            if unsafe { libc::kill(pid, 0) } != 0 {
                return false;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        true
    }

    /// b19: a check whose shell backgrounds a grandchild (`pytest` under
    /// `bash -c`) must not leave that grandchild running after the timeout.
    #[cfg(unix)]
    #[tokio::test]
    async fn timed_out_check_kills_its_grandchild_process_group() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("grandchild.pid");
        let check = Check {
            label: "orphan probe".to_string(),
            exec: Exec::Shell(format!(
                "sleep 300 & echo $! > {}; wait",
                pid_file.display()
            )),
            is_smoke: false,
        };
        let outcome = run_check(&check, dir.path(), 1, None).await;
        assert!(
            matches!(outcome, CheckOutcome::TimedOut),
            "got a different outcome"
        );
        let pid: i32 = std::fs::read_to_string(&pid_file)
            .expect("the shell recorded the grandchild pid")
            .trim()
            .parse()
            .unwrap();
        assert!(
            !process_is_alive(pid),
            "grandchild {pid} survived the check's timeout"
        );
    }

    /// b19: a check that prints past the cap ends as a capped failure, quickly,
    /// and its group is dead.
    #[cfg(unix)]
    #[tokio::test]
    async fn output_over_the_cap_fails_the_check_and_kills_the_group() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("writer.pid");
        let cap = 1024 * 1024;
        let mut command = tokio::process::Command::new("sh");
        command
            .arg("-c")
            .arg(format!(
                "sleep 300 & echo $! > {}; yes | head -c {}; wait",
                pid_file.display(),
                cap + 1024 * 1024
            ))
            .current_dir(dir.path())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        lead_own_process_group(&mut command);
        let child = command.spawn().unwrap();
        let started = std::time::Instant::now();
        let run = wait_bounded_in_group(child, 60, cap).await;
        assert!(matches!(run, BoundedRun::OutputCapExceeded));
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "the cap must not hang"
        );
        let pid: i32 = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(
            !process_is_alive(pid),
            "group member {pid} survived the cap kill"
        );
        assert!(output_cap_reason(32 * 1024 * 1024).starts_with("output exceeded 32 MiB"));
    }

    #[test]
    fn node_checks_prefers_typecheck_or_tsc_over_heavy_next_build() {
        // 1. Next.js repo with explicit `typecheck` + `next build` + `test` -> `typecheck` + `test`.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("package.json"),
            r#"{"scripts":{"typecheck":"tsc --noEmit","build":"next build","test":"vitest run"}}"#,
        )
        .unwrap();
        let DetectOutcome::Checks(checks) = node_checks(dir.path()).unwrap() else {
            panic!("expected checks");
        };
        let cmds: Vec<String> = checks.iter().map(|c| c.label.clone()).collect();
        assert_eq!(cmds, vec!["npm run typecheck", "npm run test"]);

        // 2. Next.js repo without `typecheck`, with `tsconfig.json` -> `npx tsc --noEmit` + `test`.
        let dir2 = tempfile::tempdir().unwrap();
        std::fs::write(
            dir2.path().join("package.json"),
            r#"{"scripts":{"build":"node scripts/prep.mjs && next build --webpack","test":"vitest run"}}"#,
        )
        .unwrap();
        std::fs::write(dir2.path().join("tsconfig.json"), "{}").unwrap();
        let DetectOutcome::Checks(checks2) = node_checks(dir2.path()).unwrap() else {
            panic!("expected checks");
        };
        let cmds2: Vec<String> = checks2.iter().map(|c| c.label.clone()).collect();
        assert_eq!(cmds2, vec!["npx tsc --noEmit", "npm run test"]);

        // 3. Regular Vite repo keeps `build` + `test`.
        let dir3 = tempfile::tempdir().unwrap();
        std::fs::write(
            dir3.path().join("package.json"),
            r#"{"scripts":{"build":"vite build","test":"vitest run"}}"#,
        )
        .unwrap();
        let DetectOutcome::Checks(checks3) = node_checks(dir3.path()).unwrap() else {
            panic!("expected checks");
        };
        let cmds3: Vec<String> = checks3.iter().map(|c| c.label.clone()).collect();
        assert_eq!(cmds3, vec!["npm run build", "npm run test"]);
    }

    #[test]
    fn environment_block_classifies_offline_next_fonts_and_missing_prod_env() {
        let facts = EnvironmentFacts {
            bootstrap_failed: &|_| false,
            diff_touches_module: &|_| false,
        };
        let font_err = "next/font/google: Failed to fetch `Inter` from Google Fonts (ENOTFOUND fonts.googleapis.com)";
        assert!(
            environment_block_reason_with(Some(1), font_err, Some("next"), None, &facts).is_some()
        );
        let env_err = "Error: DATABASE_URL is not set";
        assert!(
            environment_block_reason_with(Some(1), env_err, Some("next"), None, &facts).is_some()
        );
    }
}
