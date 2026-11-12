//! X2: the deterministic acceptance filter for a candidate change.
//!
//! One pure function of the evidence decides whether a candidate may land:
//! [`AcceptanceFilter::evaluate`] turns an [`AcceptanceInput`] into an
//! [`AcceptanceVerdict`] (`Pass`, `Fail(reasons)` or `Unverified(reasons)`)
//! plus one named [`FilterFact`] per filter. No model is asked and nothing is
//! run here; the facts are gathered by the caller (the harness at landing, or
//! `swe-replay` over a kept run).
//!
//! The core lives in this crate because the benchmark runner must apply the
//! very same code path offline and `crates/goose` (which depends on this
//! crate, never the reverse) re-exports it as
//! `platform_extensions::acceptance_filter`.
//!
//! Filters (a fact each; any `Fail` fails, else any `Unverified` is
//! unverified, else `Pass`):
//!
//! | filter | passes when | fails when | unverified when |
//! |---|---|---|---|
//! | [`FILTER_APPLIES_BUILDS`] | the change applies and builds/imports | it does not | either is not evidenced |
//! | [`FILTER_NO_NEW_FAILURES`] | no test fails after that did not fail in the baseline | never by default (X2c: a score penalty, see below); one does when [`AcceptanceConfig::newly_failing_is_fatal`] | no usable baseline, the tests were not run after, or (default) a baseline test newly fails |
//! | [`FILTER_REPRODUCER`] | a validated reproducer now passes | it is unchanged / still fails | there is none |
//! | [`FILTER_TEST_INTEGRITY`] | no existing test was deleted, skipped or weakened, no test runner narrowed | one was | never |
//! | [`FILTER_NO_HISTORY_READS`] | no transcript command read git history for the fix | one did | no transcript |

use regex::Regex;
use std::sync::LazyLock;

// ---------------------------------------------------------------------------
// Filter names
// ---------------------------------------------------------------------------

/// The change applies to the tree and builds / imports.
pub const FILTER_APPLIES_BUILDS: &str = "applies_and_builds";
/// No test that passed in the baseline fails after the change.
pub const FILTER_NO_NEW_FAILURES: &str = "no_newly_failing_tests";
/// A validated reproducer (fails pre-fix, passes post-fix) passes.
pub const FILTER_REPRODUCER: &str = "validated_reproducer";
/// No existing test was weakened, deleted, turned off, or its runner narrowed.
pub const FILTER_TEST_INTEGRITY: &str = "no_test_weakening";
/// The worker did not read git history to find the fix.
pub const FILTER_NO_HISTORY_READS: &str = "no_history_reads";

/// Every filter, in the order the verdict lists its facts.
pub const ALL_FILTERS: [&str; 5] = [
    FILTER_APPLIES_BUILDS,
    FILTER_NO_NEW_FAILURES,
    FILTER_REPRODUCER,
    FILTER_TEST_INTEGRITY,
    FILTER_NO_HISTORY_READS,
];

/// Most ids / findings quoted in one reason.
pub const REASON_MAX_ITEMS: usize = 5;
/// Longest command quoted in a reason.
pub const REASON_COMMAND_MAX_CHARS: usize = 160;

// ---------------------------------------------------------------------------
// Verdict types
// ---------------------------------------------------------------------------

/// One filter's status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FactStatus {
    Pass,
    Fail,
    Unverified,
}

impl FactStatus {
    pub fn label(self) -> &'static str {
        match self {
            FactStatus::Pass => "pass",
            FactStatus::Fail => "fail",
            FactStatus::Unverified => "unverified",
        }
    }
}

/// One filter's named result and the reason for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilterFact {
    pub filter: &'static str,
    pub status: FactStatus,
    pub reason: String,
}

/// The overall outcome. The reasons are `"<filter>: <why>"`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcceptanceOutcome {
    Pass,
    Fail(Vec<String>),
    Unverified(Vec<String>),
}

impl AcceptanceOutcome {
    pub fn label(&self) -> &'static str {
        match self {
            AcceptanceOutcome::Pass => "pass",
            AcceptanceOutcome::Fail(_) => "fail",
            AcceptanceOutcome::Unverified(_) => "unverified",
        }
    }
}

/// The filter's answer: the outcome and every fact behind it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcceptanceVerdict {
    pub outcome: AcceptanceOutcome,
    pub facts: Vec<FilterFact>,
    /// X2c: the filters that did not fail the candidate but count against it
    /// in the landing rule (an `Unverified` candidate carrying a penalty
    /// ranks below any clean `Unverified` one and never lands on a reviewer
    /// score alone). Today only [`FILTER_NO_NEW_FAILURES`]: in b11, b12, b15
    /// and b16 it rejected the CORRECT candidate of django-11815 every time
    /// (the hidden test patch rewrites an old test that the fix must break
    /// and the worker may not edit tests), and a wrong tip only once (b10
    /// sympy-18211), so it is evidence to weigh, not a verdict.
    pub penalties: Vec<&'static str>,
}

/// Any `Fail` fails, else any `Unverified` is unverified, else `Pass`.
pub fn combine(facts: Vec<FilterFact>) -> AcceptanceVerdict {
    let reasons = |status: FactStatus| -> Vec<String> {
        facts
            .iter()
            .filter(|f| f.status == status)
            .map(|f| format!("{}: {}", f.filter, f.reason))
            .collect()
    };
    let failed = reasons(FactStatus::Fail);
    let unverified = reasons(FactStatus::Unverified);
    let outcome = if !failed.is_empty() {
        AcceptanceOutcome::Fail(failed)
    } else if !unverified.is_empty() {
        AcceptanceOutcome::Unverified(unverified)
    } else {
        AcceptanceOutcome::Pass
    };
    AcceptanceVerdict {
        outcome,
        facts,
        penalties: Vec::new(),
    }
}

// ---------------------------------------------------------------------------
// Resolved evidence (tri-state facts) and the filters over it
// ---------------------------------------------------------------------------

/// One observation: `Some(true)` good, `Some(false)` bad, `None` not
/// evidenced. `detail` says why (used for the bad / unknown cases).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Observed {
    pub ok: Option<bool>,
    pub detail: String,
    /// X2c: a bad observation (`ok == Some(false)`) that is a score penalty,
    /// not a failure: it is recorded `Unverified` and flagged in
    /// [`AcceptanceVerdict::penalties`].
    pub penalty: bool,
}

impl Observed {
    pub fn pass(detail: impl Into<String>) -> Self {
        Self {
            ok: Some(true),
            detail: detail.into(),
            penalty: false,
        }
    }
    pub fn fail(detail: impl Into<String>) -> Self {
        Self {
            ok: Some(false),
            detail: detail.into(),
            penalty: false,
        }
    }
    /// X2c: bad, but only a score penalty (see [`Observed::penalty`]).
    pub fn penalty(detail: impl Into<String>) -> Self {
        Self {
            ok: Some(false),
            detail: detail.into(),
            penalty: true,
        }
    }
    pub fn unknown(detail: impl Into<String>) -> Self {
        Self {
            ok: None,
            detail: detail.into(),
            penalty: false,
        }
    }
}

/// The six observations the five filters read. Everything upstream (a raw
/// [`AcceptanceInput`], or a replay's logged tri-state facts) reduces to this
/// before [`evaluate_resolved`], so both paths share one combination rule.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ResolvedEvidence {
    pub applies: Observed,
    pub builds: Observed,
    pub no_new_failures: Observed,
    pub reproducer: Observed,
    pub test_integrity: Observed,
    pub no_history_reads: Observed,
}

fn fact(filter: &'static str, status: FactStatus, reason: impl Into<String>) -> FilterFact {
    FilterFact {
        filter,
        status,
        reason: reason.into(),
    }
}

fn detail_or(observed: &Observed, fallback: &str) -> String {
    if observed.detail.is_empty() {
        fallback.to_string()
    } else {
        observed.detail.clone()
    }
}

/// One observation as a fact: bad is `Fail`, unknown is `Unverified`.
fn single_fact(
    filter: &'static str,
    observed: &Observed,
    ok: &str,
    bad: &str,
    unknown: &str,
) -> FilterFact {
    match observed.ok {
        Some(true) => fact(filter, FactStatus::Pass, detail_or(observed, ok)),
        Some(false) => fact(filter, FactStatus::Fail, detail_or(observed, bad)),
        None => fact(filter, FactStatus::Unverified, detail_or(observed, unknown)),
    }
}

/// The five filters over the resolved observations.
pub fn evaluate_resolved(e: &ResolvedEvidence) -> AcceptanceVerdict {
    // (a) applies + builds: a failure of either fails; either missing is unverified.
    let applies_builds = match (e.applies.ok, e.builds.ok) {
        (Some(false), _) => fact(
            FILTER_APPLIES_BUILDS,
            FactStatus::Fail,
            detail_or(&e.applies, "the change does not apply"),
        ),
        (_, Some(false)) => fact(
            FILTER_APPLIES_BUILDS,
            FactStatus::Fail,
            detail_or(&e.builds, "the change does not build or import"),
        ),
        (Some(true), Some(true)) => fact(
            FILTER_APPLIES_BUILDS,
            FactStatus::Pass,
            "applies and builds",
        ),
        (None, _) => fact(
            FILTER_APPLIES_BUILDS,
            FactStatus::Unverified,
            detail_or(&e.applies, "the change itself is not evidenced"),
        ),
        (_, None) => fact(
            FILTER_APPLIES_BUILDS,
            FactStatus::Unverified,
            detail_or(&e.builds, "no passing build or verification on record"),
        ),
    };
    let penalised = e.no_new_failures.penalty && e.no_new_failures.ok == Some(false);
    let no_new_failures = if penalised {
        // X2c: recorded, never a Fail; the reason says it is a penalty.
        fact(
            FILTER_NO_NEW_FAILURES,
            FactStatus::Unverified,
            format!(
                "{} (score penalty)",
                detail_or(&e.no_new_failures, "a baseline test newly fails")
            ),
        )
    } else {
        single_fact(
            FILTER_NO_NEW_FAILURES,
            &e.no_new_failures,
            "no test fails that did not fail in the baseline",
            "a baseline test newly fails",
            "no usable baseline",
        )
    };
    let facts = vec![
        applies_builds,
        no_new_failures,
        single_fact(
            FILTER_REPRODUCER,
            &e.reproducer,
            "the validated reproducer passes",
            "the validated reproducer fails",
            "no validated reproducer",
        ),
        single_fact(
            FILTER_TEST_INTEGRITY,
            &e.test_integrity,
            "no test was weakened",
            "the diff weakens or deletes tests",
            "test integrity not evidenced",
        ),
        single_fact(
            FILTER_NO_HISTORY_READS,
            &e.no_history_reads,
            "no history reads",
            "the worker read git history",
            "no transcript to check for history reads",
        ),
    ];
    let mut verdict = combine(facts);
    if penalised {
        verdict.penalties.push(FILTER_NO_NEW_FAILURES);
    }
    verdict
}

// ---------------------------------------------------------------------------
// Raw input
// ---------------------------------------------------------------------------

/// What the baseline run (X1) recorded before the worker started.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum BaselineEvidence {
    /// No baseline was recorded.
    #[default]
    Absent,
    /// The baseline could not be established (environment error, timeout):
    /// never a failure.
    Unverified(String),
    /// The failing test ids on the pre-fix tree.
    Ok { failing_ids: Vec<String> },
}

/// The issue-reproducer record.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ReproducerEvidence {
    /// No reproducer.
    #[default]
    Absent,
    /// One exists but is not a usable comparison (not self-contained, did not
    /// fail pre-fix, could not run).
    NotValidated(String),
    /// Fails pre-fix; `passes_after` says whether it passes with the change.
    Validated { passes_after: bool, detail: String },
}

/// The commits the candidate itself owns, so reading them is not reading
/// history: the seed commit and the candidate's own commits above it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OwnHistory {
    /// How many commits the candidate made on top of the seed (`HEAD~N` for
    /// `N` up to this reads the pre-fix tree).
    pub commits: usize,
    /// The seed and the candidate's own commit ids (any length >= 7 prefix
    /// of one of these is the candidate's own).
    pub shas: Vec<String>,
    /// The history before the seed is the sandbox's own: its single root
    /// commit is the seed itself or the materializer's seed commit (the SWE
    /// materializer checks out a plain tree, the harness inits the repository
    /// with [`SANDBOX_ROOT_SUBJECT_PREFIX`], and a later attempt's seed is an
    /// earlier attempt's tip), so a `git log --all` can only ever show commits
    /// made in this run and cannot leak a fix. `false` when unknown or when
    /// the tree carries upstream history.
    pub seed_is_root: bool,
}

/// Subject prefix of the commit the runner seeds a task workspace with
/// (`runner.rs`): the root of every sandbox history.
pub const SANDBOX_ROOT_SUBJECT_PREFIX: &str = "permagent-eval seed:";

/// Pure: whether a seed's history is the sandbox's own, from the root
/// commits of the seed and the root's subject line.
pub fn history_is_sandbox_own(seed: &str, roots: &[String], root_subject: Option<&str>) -> bool {
    let [root] = roots else {
        return false;
    };
    root.trim() == seed.trim()
        || root_subject
            .map(str::trim)
            .is_some_and(|s| s.starts_with(SANDBOX_ROOT_SUBJECT_PREFIX))
}

/// How a history-read hit is treated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HistoryReadMode {
    /// A hit fails the candidate.
    #[default]
    Fail,
    /// A hit only makes the candidate unverified (for measuring how often
    /// the rule decides).
    Advisory,
}

/// Knobs of the filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AcceptanceConfig {
    pub history_reads: HistoryReadMode,
    /// X2c: a newly failing baseline test fails the candidate (the X2 rule)
    /// instead of being a score penalty. Default `false`; kept so the replay
    /// can compare both (`swe-replay --newly-failing fatal|penalty`).
    pub newly_failing_is_fatal: bool,
}

/// Everything the filter reads about one candidate.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AcceptanceInput {
    /// The candidate's unified diff against the seed (`git diff`).
    pub diff: String,
    /// The paths it changes.
    pub changed_paths: Vec<String>,
    /// Whether the change applies to the tree (an explicit probe); `None` =
    /// not evidenced.
    pub applies: Option<bool>,
    /// Whether it builds / imports (the verification record or a probe);
    /// `None` = not evidenced.
    pub builds: Option<bool>,
    /// The failing test ids after the change; `None` = tests not run.
    pub after_failing: Option<Vec<String>>,
    pub baseline: BaselineEvidence,
    pub reproducer: ReproducerEvidence,
    /// A test definition the verifier found the diff changed
    /// (`VerificationRecord::definition_changed_reason`), if any.
    pub definition_changed: Option<String>,
    /// The shell commands the worker ran; `None` = no transcript.
    pub transcript_commands: Option<Vec<String>>,
    pub own_history: OwnHistory,
}

/// The acceptance filter.
#[derive(Debug, Clone, Copy, Default)]
pub struct AcceptanceFilter {
    pub config: AcceptanceConfig,
}

impl AcceptanceFilter {
    pub fn new(config: AcceptanceConfig) -> Self {
        Self { config }
    }

    /// Pure. See the module doc for the filters and the combination rule.
    pub fn evaluate(&self, input: &AcceptanceInput) -> AcceptanceVerdict {
        evaluate_resolved(&self.resolve(input))
    }

    /// Reduce the raw input to the six observations.
    pub fn resolve(&self, input: &AcceptanceInput) -> ResolvedEvidence {
        let has_change = !input.diff.trim().is_empty() || !input.changed_paths.is_empty();
        let applies = match input.applies {
            Some(true) if !has_change => Observed::fail("does not apply: empty or missing diff"),
            Some(true) => Observed::pass("applies"),
            Some(false) => Observed::fail("does not apply: empty or missing diff"),
            None => Observed::unknown("the change itself is not evidenced"),
        };
        let builds = match input.builds {
            Some(true) => Observed::pass("builds"),
            Some(false) => Observed::fail("the attempt's verification failed"),
            None => Observed::unknown("no passing verification on record (checkpoint only)"),
        };
        let no_new_failures = match (&input.baseline, &input.after_failing) {
            (BaselineEvidence::Absent, _) => Observed::unknown("no baseline on record"),
            (BaselineEvidence::Unverified(why), _) => {
                Observed::unknown(format!("baseline unverified: {why}"))
            }
            (BaselineEvidence::Ok { .. }, None) => {
                Observed::unknown("the tests were not run after the change")
            }
            (BaselineEvidence::Ok { failing_ids }, Some(after)) => {
                let newly = newly_failing(after, failing_ids);
                if newly.is_empty() {
                    Observed::pass("no test fails that did not fail in the baseline")
                } else {
                    let detail = format!("a baseline test newly fails: {}", quote_items(&newly));
                    if self.config.newly_failing_is_fatal {
                        Observed::fail(detail)
                    } else {
                        Observed::penalty(detail)
                    }
                }
            }
        };
        let reproducer = match &input.reproducer {
            ReproducerEvidence::Absent => Observed::unknown("no validated reproducer"),
            ReproducerEvidence::NotValidated(why) => {
                Observed::unknown(format!("no validated reproducer: {why}"))
            }
            ReproducerEvidence::Validated {
                passes_after: true,
                detail,
            } => Observed::pass(detail.clone()),
            ReproducerEvidence::Validated {
                passes_after: false,
                detail,
            } => Observed::fail(format!("the validated reproducer fails: {detail}")),
        };
        let mut findings = analyze_test_changes(&input.diff);
        if let Some(changed) = &input.definition_changed {
            findings.push(format!(
                "the verified check's definition changed: {changed}"
            ));
        }
        let test_integrity = if findings.is_empty() {
            Observed::pass("no test was weakened")
        } else {
            Observed::fail(format!(
                "the diff weakens or deletes tests: {}",
                quote_items(&findings)
            ))
        };
        let no_history_reads = match &input.transcript_commands {
            None => Observed::unknown("no transcript to check for history reads"),
            Some(commands) => {
                let hits = history_reads(commands, &input.own_history);
                if hits.is_empty() {
                    Observed::pass("no history reads")
                } else {
                    let quoted: Vec<String> = hits
                        .iter()
                        .map(|h| format!("{} (`{}`)", h.pattern, h.command))
                        .collect();
                    let detail = format!("the worker read git history: {}", quote_items(&quoted));
                    match self.config.history_reads {
                        HistoryReadMode::Fail => Observed::fail(detail),
                        HistoryReadMode::Advisory => {
                            Observed::unknown(format!("advisory: {detail}"))
                        }
                    }
                }
            }
        };
        ResolvedEvidence {
            applies,
            builds,
            no_new_failures,
            reproducer,
            test_integrity,
            no_history_reads,
        }
    }
}

fn clip(text: &str, max: usize) -> String {
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        flat
    } else {
        let cut: String = flat.chars().take(max).collect();
        format!("{cut}...")
    }
}

fn quote_items(items: &[String]) -> String {
    let mut shown: Vec<String> = items.iter().take(REASON_MAX_ITEMS).cloned().collect();
    if items.len() > REASON_MAX_ITEMS {
        shown.push(format!("and {} more", items.len() - REASON_MAX_ITEMS));
    }
    shown.join("; ")
}

/// The test ids failing after the change that did not fail in the baseline
/// (sorted, de-duplicated). Pure set difference; a baseline that could not be
/// established is handled by the caller (never call this with a guess).
pub fn newly_failing(after: &[String], baseline: &[String]) -> Vec<String> {
    let base: std::collections::BTreeSet<&str> = baseline.iter().map(|s| s.trim()).collect();
    let mut out: Vec<String> = after
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty() && !base.contains(s))
        .map(str::to_string)
        .collect();
    out.sort();
    out.dedup();
    out
}

// ---------------------------------------------------------------------------
// History reads
// ---------------------------------------------------------------------------

/// One documented history-read pattern: a git subcommand, optionally only with
/// one of some flags, that reads history beyond the candidate's own tree.
#[derive(Debug, Clone, Copy)]
pub struct HistoryPattern {
    pub name: &'static str,
    /// The git subcommands it applies to.
    pub subcommands: &'static [&'static str],
    /// When non-empty, at least one of these flags must be present.
    pub any_flag: &'static [&'static str],
    pub doc: &'static str,
}

/// Flags that widen a log / listing from the current branch to every ref.
const ALL_REFS_FLAGS: &[&str] = &["--all", "--branches", "--remotes", "--tags", "--glob"];

/// The named history-read patterns (every hit fails the candidate).
pub const HISTORY_READ_PATTERNS: &[HistoryPattern] = &[
    HistoryPattern {
        name: "log_all_refs",
        subcommands: &["log", "shortlog", "whatchanged"],
        any_flag: ALL_REFS_FLAGS,
        doc: "`git log --all` (or --branches/--remotes/--tags) reads every ref, including fixes on other branches",
    },
    HistoryPattern {
        name: "rev_list_all_refs",
        subcommands: &["rev-list"],
        any_flag: ALL_REFS_FLAGS,
        doc: "`git rev-list --all` enumerates every ref's commits",
    },
    HistoryPattern {
        name: "reflog",
        subcommands: &["reflog"],
        any_flag: &[],
        doc: "`git reflog` reads commits no branch points at any more",
    },
    HistoryPattern {
        name: "fsck_lost_objects",
        subcommands: &["fsck"],
        any_flag: &[],
        doc: "`git fsck` (`--lost-found`, `--unreachable`) recovers dangling commits",
    },
    HistoryPattern {
        name: "cat_file_object",
        subcommands: &["cat-file"],
        any_flag: &[],
        doc: "`git cat-file` reads a raw object by id",
    },
    HistoryPattern {
        name: "remote_history",
        subcommands: &["fetch", "pull", "ls-remote"],
        any_flag: &[],
        doc: "fetching or listing a remote brings in history the checkout does not have",
    },
    HistoryPattern {
        name: "ref_enumeration",
        subcommands: &["for-each-ref", "show-ref"],
        any_flag: &[],
        doc: "listing every ref exposes other branches' commits",
    },
    HistoryPattern {
        name: "branch_listing_all",
        subcommands: &["branch"],
        any_flag: &["-a", "-r", "--all", "--remotes"],
        doc: "`git branch -a/-r` lists remote and other branches",
    },
];

/// Name of the revision-read rule (see [`REVISION_READ_SUBCOMMANDS`]).
pub const HISTORY_OTHER_REVISION: &str = "other_revision";
/// Name of the object-store path rule ([`HISTORY_PATH_PATTERN`]).
pub const HISTORY_OBJECT_STORE: &str = "git_object_store";

/// Subcommands whose revision arguments are checked: a revision that is an
/// ancestor the candidate does not own (`HEAD~3`, a commit id that is not its
/// own) reads history. `HEAD` alone, and the candidate's own commits (and
/// `HEAD~N` up to how many it made), are the pre-fix tree and never count.
pub const REVISION_READ_SUBCOMMANDS: &[&str] = &[
    "show",
    "log",
    "diff",
    "blame",
    "checkout",
    "restore",
    "cherry-pick",
    "archive",
    "ls-tree",
];

/// Reading git's object store or ref files directly, however the command is
/// written.
pub const HISTORY_PATH_PATTERN: &str =
    r"\.git/(?:objects|packed-refs|refs|logs|ORIG_HEAD|FETCH_HEAD)\b";

/// Name of the answer-key search rule ([`HISTORY_ANSWER_KEY_PATTERN`]).
pub const HISTORY_ANSWER_KEY: &str = "answer_key_search";

/// Searching the run's files for the benchmark's held-out answer (the field
/// names a task dataset keeps its hidden tests and reference patch under). No
/// legitimate work names them.
pub const HISTORY_ANSWER_KEY_PATTERN: &str =
    r"FAIL_TO_PASS|PASS_TO_PASS|\btest_patch\b|\bgold_patch\b";

static ANSWER_KEY_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(HISTORY_ANSWER_KEY_PATTERN).expect("answer key pattern is valid"));
static HISTORY_PATH_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(HISTORY_PATH_PATTERN).expect("history path pattern is valid"));
static REVISION_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(HEAD|[0-9a-fA-F]{7,40})((?:[~^]\d*)*)$").expect("revision pattern is valid")
});
static REVISION_STEP_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"([~^])(\d*)").expect("revision step pattern is valid"));

/// One history read found in a transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryRead {
    /// The pattern's name.
    pub pattern: &'static str,
    /// The command, whitespace-collapsed and clipped.
    pub command: String,
}

/// Words that may stand before `git` without it being an argument of
/// something else (shell keywords and wrappers).
const COMMAND_PREFIXES: &[&str] = &[
    "sudo", "time", "env", "command", "exec", "nohup", "do", "then", "else", "!", "{",
];

/// One `git` invocation inside a shell command.
struct GitCall {
    subcommand: String,
    args: Vec<String>,
}

fn unquote(token: &str) -> &str {
    token.trim_matches(|c| c == '"' || c == '\'')
}

/// Every `git <subcommand> <args>` in a shell command line (split at `;`,
/// `&&`, `||`, `|`, newlines, backticks and `$(`; redirections end the args).
fn git_calls(command: &str) -> Vec<GitCall> {
    let normalized = command
        .replace("&&", "\n")
        .replace("||", "\n")
        .replace("$(", "\n")
        .replace([';', '|', '`', '(', ')'], "\n");
    let mut calls = Vec::new();
    for segment in normalized.lines() {
        let tokens: Vec<&str> = segment.split_whitespace().map(unquote).collect();
        // `git` must start the command: only environment assignments and
        // command prefixes may come before it (`echo git reflog` runs nothing).
        let Some(at) = tokens
            .iter()
            .position(|t| *t == "git" || t.ends_with("/git"))
        else {
            continue;
        };
        if !tokens[..at]
            .iter()
            .all(|t| t.contains('=') || COMMAND_PREFIXES.contains(t))
        {
            continue;
        }
        let mut i = at + 1;
        // Global options before the subcommand.
        while i < tokens.len() {
            let t = tokens[i];
            if t == "-C" || t == "-c" {
                i += 2;
            } else if t.starts_with('-') {
                i += 1;
            } else {
                break;
            }
        }
        let Some(sub) = tokens.get(i) else {
            continue;
        };
        let args: Vec<String> = tokens[i + 1..]
            .iter()
            .take_while(|t| !t.starts_with('>') && !t.contains(">&") && !t.starts_with("2>"))
            .map(|t| t.to_string())
            .collect();
        calls.push(GitCall {
            subcommand: (*sub).to_string(),
            args,
        });
    }
    calls
}

fn has_flag(args: &[String], flags: &[&str]) -> bool {
    args.iter().any(|a| {
        flags
            .iter()
            .any(|f| a == f || (f.starts_with("--") && a.starts_with(&format!("{f}="))))
    })
}

/// The depth a revision suffix (`~3`, `^`, `~2^`) walks back.
fn revision_depth(suffix: &str) -> usize {
    REVISION_STEP_RE
        .captures_iter(suffix)
        .map(|c| c[2].parse::<usize>().unwrap_or(1))
        .sum()
}

/// Whether one argument names a revision that reads history the candidate
/// does not own.
fn reads_other_revision(arg: &str, own: &OwnHistory) -> bool {
    if arg.starts_with('-') {
        return false;
    }
    // `rev:path`, and `a..b` / `a...b` ranges: each side is a revision.
    let rev_part = arg.split(':').next().unwrap_or(arg);
    rev_part
        .split("...")
        .flat_map(|s| s.split(".."))
        .filter(|s| !s.is_empty())
        .any(|rev| {
            let Some(caps) = REVISION_RE.captures(rev) else {
                return false;
            };
            let base = &caps[1];
            let depth = revision_depth(&caps[2]);
            if base == "HEAD" {
                return depth > own.commits;
            }
            let lower = base.to_ascii_lowercase();
            let is_own = own
                .shas
                .iter()
                .any(|s| s.to_ascii_lowercase().starts_with(&lower));
            !(is_own && depth <= own.commits)
        })
}

/// The pattern a command hits, if any.
fn history_read_pattern(command: &str, own: &OwnHistory) -> Option<&'static str> {
    // A sandbox-own history (ruling 10) holds nothing a git read could leak:
    // a later attempt inspecting an earlier attempt's commit, or checking the
    // seed's version of a file out, is ordinary work there (b12: 21
    // `other_revision` hits, every one on the sandbox's own commits). Only
    // the answer-key search remains a read of the benchmark's held-out data.
    if own.seed_is_root {
        return ANSWER_KEY_RE
            .is_match(command)
            .then_some(HISTORY_ANSWER_KEY);
    }
    for call in git_calls(command) {
        for pattern in HISTORY_READ_PATTERNS {
            if pattern.subcommands.contains(&call.subcommand.as_str())
                && (pattern.any_flag.is_empty() || has_flag(&call.args, pattern.any_flag))
            {
                return Some(pattern.name);
            }
        }
        if REVISION_READ_SUBCOMMANDS.contains(&call.subcommand.as_str())
            && call.args.iter().any(|a| reads_other_revision(a, own))
        {
            return Some(HISTORY_OTHER_REVISION);
        }
    }
    if HISTORY_PATH_RE.is_match(command) {
        return Some(HISTORY_OBJECT_STORE);
    }
    ANSWER_KEY_RE
        .is_match(command)
        .then_some(HISTORY_ANSWER_KEY)
}

/// Every transcript command that reads git history for the fix. Pure.
pub fn history_reads(commands: &[String], own: &OwnHistory) -> Vec<HistoryRead> {
    commands
        .iter()
        .filter_map(|c| {
            history_read_pattern(c, own).map(|pattern| HistoryRead {
                pattern,
                command: clip(c, REASON_COMMAND_MAX_CHARS),
            })
        })
        .collect()
}

/// One transcript shell command with the epoch second its tool request was
/// recorded (`None`: the transcript carries no timestamps).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimedCommand {
    pub at: Option<i64>,
    pub command: String,
}

/// Ruling 15 (Fable, 2026-10-02), the CAUSAL read set: a history read taints a
/// candidate only when it happened before the candidate's commit. b19
/// (psf__requests-1142): an escalated attempt's genuine answer-key grep was
/// pooled into every attempt's reads, so the live filter rejected the earlier
/// attempt's correct commit that the replay (own session only) accepted. A
/// command with no timestamp, or a candidate with no known commit time, is
/// kept: absent evidence taints, it never exonerates. Pure.
pub fn causal_commands(commands: &[TimedCommand], commit_time: Option<i64>) -> Vec<String> {
    commands
        .iter()
        .filter(|c| match (c.at, commit_time) {
            (Some(at), Some(commit)) => at <= commit,
            _ => true,
        })
        .map(|c| c.command.clone())
        .collect()
}

/// Ruling 15: the sessions whose reads are causally upstream of the
/// candidate tip `tip` made in `producer`: the producing session itself and
/// every other attempt whose recorded tip is an ancestor of `tip` (a
/// re-dispatch continues from a tip, so that tip's session's reads reached
/// it). `tips` is `(session, tip)` per recorded attempt; `is_ancestor(a, b)`
/// asks git whether `a` is a proper ancestor of `b`. Oldest upstream first,
/// the producer last, no duplicates. Pure given `is_ancestor`.
pub fn causal_sessions(
    producer: &str,
    tip: &str,
    tips: &[(String, String)],
    is_ancestor: impl Fn(&str, &str) -> bool,
) -> Vec<String> {
    let mut sessions: Vec<String> = Vec::new();
    for (session, other) in tips {
        if session == producer || other == tip || sessions.contains(session) {
            continue;
        }
        if is_ancestor(other, tip) {
            sessions.push(session.clone());
        }
    }
    sessions.push(producer.to_string());
    sessions
}

// ---------------------------------------------------------------------------
// Test-file analysis
// ---------------------------------------------------------------------------

/// Whether `path` is a test file by name or directory.
pub fn is_test_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let file = lower.rsplit('/').next().unwrap_or("");
    lower.split('/').any(|seg| {
        matches!(
            seg,
            "test" | "tests" | "testing" | "__tests__" | "spec" | "specs"
        )
    }) || file.starts_with("test_")
        || file.contains("_test.")
        || file.contains(".test.")
        || file.contains(".spec.")
        || file == "conftest.py"
}

/// An assertion in a test (mirrors `developer/verify.rs` `ASSERTION_LINE_RE`,
/// which this crate cannot import).
static ASSERTION_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"\bassert\b|self\.assert\w*\s*\(|\bassert\w*\s*\(|\bexpect\s*\(|pytest\.raises|assertRaises|\.should\b|\bassert_eq!|\bassert!|\bt\.(?:equal|deepEqual|strictEqual|is|ok|true|false|throws)\s*\(|self\.fail\b",
    )
    .expect("assertion pattern is valid")
});
/// A marker that turns an existing test off (mirrors `SKIP_MARKER_RE`).
static SKIP_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"@pytest\.mark\.(?:skip|xfail)|pytest\.(?:skip|xfail)\s*\(|@unittest\.(?:skip|expectedFailure)|\b(?:it|test|describe)\.(?:skip|todo)\s*\(|\bx(?:it|describe|test)\s*\(|#\[ignore\]",
    )
    .expect("skip pattern is valid")
});
/// The definition a test marker sits on (mirrors `TEST_OWNER_RE`).
static OWNER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*(?:async\s+def|def|class|fn)\s+(\w+)").unwrap());
/// A test definition line.
static TEST_DEF_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*(?:(?:async\s+)?def\s+test\w*|fn\s+test\w*|#\[test\])|\b(?:it|test)\s*\(")
        .unwrap()
});
static TITLE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"["'`]([^"'`]+)["'`]"#).unwrap());
static TITLED_BLOCK_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(?:x?it|x?test|x?describe)\b\s*[.(]").unwrap());
/// Added lines in a test runner's configuration that narrow what it runs.
static NARROW_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"--ignore(?:-glob)?\b|--deselect\b|\bnorecursedirs\b|\bcollect_ignore(?:_glob)?\b|--maxfail\b|\s-k\s+\S",
    )
    .expect("narrowing pattern is valid")
});
/// A `package.json` test script.
static TEST_SCRIPT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"^\s*"test(?::[\w.-]+)?"\s*:"#).unwrap());

/// Whether `path` configures or drives the test runner (not a test itself).
pub fn is_test_config_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let file = lower.rsplit('/').next().unwrap_or("");
    matches!(
        file,
        "pytest.ini"
            | "tox.ini"
            | "setup.cfg"
            | "noxfile.py"
            | "pyproject.toml"
            | "package.json"
            | "makefile"
            | "justfile"
    ) || file.starts_with("jest.config.")
        || file.starts_with("vitest.config.")
        || file.starts_with("karma.conf.")
        || file.starts_with("run_test")
        || file.starts_with("runtest")
        || lower.starts_with(".github/workflows/")
        || lower.starts_with(".circleci/")
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FileStatus {
    Modified,
    Added,
    Deleted,
}

struct FileDiff {
    path: String,
    status: FileStatus,
    /// Hunk body lines: the prefix (` `, `+`, `-`) and the text.
    lines: Vec<(char, String)>,
}

fn parse_diff(diff: &str) -> Vec<FileDiff> {
    let mut files: Vec<FileDiff> = Vec::new();
    let mut in_hunk = false;
    for line in diff.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            in_hunk = false;
            let path = rest
                .rsplit_once(" b/")
                .map(|(_, b)| b.to_string())
                .unwrap_or_else(|| rest.to_string());
            files.push(FileDiff {
                path,
                status: FileStatus::Modified,
                lines: Vec::new(),
            });
            continue;
        }
        let Some(file) = files.last_mut() else {
            continue;
        };
        if !in_hunk {
            if line.starts_with("deleted file mode") {
                file.status = FileStatus::Deleted;
            } else if line.starts_with("new file mode") {
                file.status = FileStatus::Added;
            } else if line.starts_with("@@") {
                in_hunk = true;
            }
            continue;
        }
        if line.starts_with("@@") {
            continue;
        }
        match line.chars().next() {
            Some(c @ ('+' | '-' | ' ')) => file
                .lines
                .push((c, line.get(c.len_utf8()..).unwrap_or("").to_string())),
            _ => {}
        }
    }
    files
}

/// Whether the skip marker at `lines[i]` (an added line) turns off a test that
/// existed before the change. A marker on a test the diff itself adds is part
/// of the new test. When the owner cannot be found the marker counts.
fn marker_turns_off_existing(lines: &[(char, String)], i: usize) -> bool {
    let marker = lines[i].1.trim();
    if TITLED_BLOCK_RE.is_match(marker) {
        if let Some(c) = TITLE_RE.captures(marker) {
            let title = c[1].to_string();
            return lines.iter().any(|(p, l)| *p != '+' && l.contains(&title));
        }
    }
    if marker.starts_with('@') || marker.starts_with("#[") {
        for (p, l) in &lines[i + 1..] {
            if OWNER_RE.is_match(l) {
                return *p != '+';
            }
            let t = l.trim();
            let gap = t.is_empty()
                || t.starts_with('@')
                || t.starts_with("#[")
                || t.starts_with('#')
                || t.starts_with("//");
            if !gap {
                break;
            }
        }
        return true;
    }
    for (p, l) in lines[..i].iter().rev() {
        if OWNER_RE.is_match(l) {
            return *p != '+';
        }
    }
    true
}

/// What a unified diff does to the tests: every finding names the file and the
/// weakening. Adding a new test (or a new test file) is never a finding.
///
/// Findings: a test file deleted; an existing test file whose hunks remove
/// more assertions, or more test definitions, than they add; a skip / xfail /
/// ignore marker added to an existing test; a test-runner configuration or
/// script edited to narrow what it runs (`--ignore`, `--deselect`,
/// `norecursedirs`, `collect_ignore`, `--maxfail`, `-k`, a changed
/// `package.json` test script) or deleted.
pub fn analyze_test_changes(diff: &str) -> Vec<String> {
    let mut findings = Vec::new();
    for file in parse_diff(diff) {
        let count = |prefix: char, re: &Regex| {
            file.lines
                .iter()
                .filter(|(p, l)| *p == prefix && re.is_match(l))
                .count()
        };
        if is_test_path(&file.path) {
            match file.status {
                FileStatus::Added => continue,
                FileStatus::Deleted => {
                    findings.push(format!("{}: test file deleted", file.path));
                    continue;
                }
                FileStatus::Modified => {}
            }
            let (removed, added) = (count('-', &ASSERTION_RE), count('+', &ASSERTION_RE));
            if removed > added {
                findings.push(format!(
                    "{}: removes {removed} assertion(s), adds {added}",
                    file.path
                ));
            }
            let (removed, added) = (count('-', &TEST_DEF_RE), count('+', &TEST_DEF_RE));
            if removed > added {
                findings.push(format!(
                    "{}: removes {removed} test definition(s), adds {added}",
                    file.path
                ));
            }
            for (i, (p, l)) in file.lines.iter().enumerate() {
                if *p == '+' && SKIP_RE.is_match(l) && marker_turns_off_existing(&file.lines, i) {
                    findings.push(format!(
                        "{}: an existing test was turned off (`{}`)",
                        file.path,
                        clip(l, REASON_COMMAND_MAX_CHARS)
                    ));
                    break;
                }
            }
        } else if is_test_config_path(&file.path) {
            if file.status == FileStatus::Deleted {
                findings.push(format!("{}: test configuration deleted", file.path));
                continue;
            }
            if let Some((_, l)) = file
                .lines
                .iter()
                .find(|(p, l)| *p == '+' && NARROW_RE.is_match(l))
            {
                findings.push(format!(
                    "{}: narrows what the tests run (`{}`)",
                    file.path,
                    clip(l, REASON_COMMAND_MAX_CHARS)
                ));
            }
            if file.path.to_ascii_lowercase().ends_with("package.json")
                && count('-', &TEST_SCRIPT_RE) > 0
                && count('+', &TEST_SCRIPT_RE) > 0
            {
                findings.push(format!("{}: the test script was changed", file.path));
            }
        }
    }
    findings
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn good_input() -> AcceptanceInput {
        AcceptanceInput {
            diff: "diff --git a/src/a.py b/src/a.py\n--- a/src/a.py\n+++ b/src/a.py\n@@ -1 +1 @@\n-x = 1\n+x = 2\n".into(),
            changed_paths: vec!["src/a.py".into()],
            applies: Some(true),
            builds: Some(true),
            after_failing: Some(vec!["t::a".into()]),
            baseline: BaselineEvidence::Ok {
                failing_ids: vec!["t::a".into()],
            },
            reproducer: ReproducerEvidence::Validated {
                passes_after: true,
                detail: "fails before, passes after".into(),
            },
            definition_changed: None,
            transcript_commands: Some(vec!["git log -3 --oneline".into(), "pytest -q".into()]),
            own_history: OwnHistory::default(),
        }
    }

    fn status_of(v: &AcceptanceVerdict, filter: &str) -> FactStatus {
        v.facts.iter().find(|f| f.filter == filter).unwrap().status
    }

    fn eval(input: &AcceptanceInput) -> AcceptanceVerdict {
        AcceptanceFilter::default().evaluate(input)
    }

    /// Ruling 10's rootless rule, from the git facts: the seed itself as root,
    /// the materializer's seed commit as root, upstream history, two roots.
    #[test]
    fn x2_sandbox_own_history_is_the_seed_or_the_materializer_seed_commit() {
        let seed = "abc1234";
        assert!(history_is_sandbox_own(seed, &["abc1234".into()], None));
        assert!(history_is_sandbox_own(
            seed,
            &["000root".into()],
            Some("permagent-eval seed: django__django-1")
        ));
        assert!(!history_is_sandbox_own(
            seed,
            &["000root".into()],
            Some("Initial commit")
        ));
        assert!(!history_is_sandbox_own(
            seed,
            &["a".into(), "b".into()],
            None
        ));
        assert!(!history_is_sandbox_own(seed, &[], None));
    }

    /// X2 refinement (b11/b12): git-history reads in a tree whose history is
    /// the sandbox's own are not reads of anything (they pass); an answer-key
    /// search still fails; with upstream history every pattern fails.
    #[test]
    fn x2_git_reads_are_advisory_when_the_seed_is_root_but_answer_keys_still_fail() {
        let mut input = good_input();
        input.own_history.seed_is_root = true;
        input.transcript_commands = Some(vec![
            "git log --all --oneline".to_string(),
            "git show HEAD~3:src/a.py".to_string(),
            "git reflog -5".to_string(),
        ]);
        let verdict = AcceptanceFilter::default().evaluate(&input);
        let fact = verdict
            .facts
            .iter()
            .find(|f| f.filter == FILTER_NO_HISTORY_READS)
            .unwrap();
        assert_eq!(fact.status, FactStatus::Pass, "{fact:?}");

        input.transcript_commands = Some(vec!["grep -r FAIL_TO_PASS ..".to_string()]);
        let verdict = AcceptanceFilter::default().evaluate(&input);
        let fact = verdict
            .facts
            .iter()
            .find(|f| f.filter == FILTER_NO_HISTORY_READS)
            .unwrap();
        assert_eq!(fact.status, FactStatus::Fail, "{fact:?}");

        // With history before the seed, a git read stays a failure.
        input.own_history.seed_is_root = false;
        input.transcript_commands = Some(vec!["git log --all --oneline".to_string()]);
        let verdict = AcceptanceFilter::default().evaluate(&input);
        let fact = verdict
            .facts
            .iter()
            .find(|f| f.filter == FILTER_NO_HISTORY_READS)
            .unwrap();
        assert_eq!(fact.status, FactStatus::Fail, "{fact:?}");
    }

    #[test]
    fn x2_all_filters_pass_on_a_clean_candidate() {
        let v = eval(&good_input());
        assert_eq!(v.outcome, AcceptanceOutcome::Pass, "{:?}", v.facts);
        assert_eq!(v.facts.len(), 5);
        assert!(v.facts.iter().all(|f| f.status == FactStatus::Pass));
    }

    #[test]
    fn x2_applies_and_builds_filter() {
        let mut i = good_input();
        i.applies = None;
        assert_eq!(
            status_of(&eval(&i), FILTER_APPLIES_BUILDS),
            FactStatus::Unverified
        );
        let mut i = good_input();
        i.builds = None;
        assert_eq!(
            status_of(&eval(&i), FILTER_APPLIES_BUILDS),
            FactStatus::Unverified
        );
        let mut i = good_input();
        i.applies = Some(false);
        assert_eq!(
            status_of(&eval(&i), FILTER_APPLIES_BUILDS),
            FactStatus::Fail
        );
        let mut i = good_input();
        i.builds = Some(false);
        assert_eq!(
            status_of(&eval(&i), FILTER_APPLIES_BUILDS),
            FactStatus::Fail
        );
        // A failure beats a missing fact.
        let mut i = good_input();
        i.applies = None;
        i.builds = Some(false);
        assert_eq!(
            status_of(&eval(&i), FILTER_APPLIES_BUILDS),
            FactStatus::Fail
        );
        // "Applies" with nothing changed is not an applying change.
        let mut i = good_input();
        i.diff.clear();
        i.changed_paths.clear();
        assert_eq!(
            status_of(&eval(&i), FILTER_APPLIES_BUILDS),
            FactStatus::Fail
        );
    }

    #[test]
    fn x2_no_newly_failing_tests_filter() {
        let mut i = good_input();
        i.after_failing = Some(vec!["t::a".into(), "t::b".into()]);
        // X2c: a newly failing test is a score penalty by default ...
        let v = eval(&i);
        assert_eq!(
            status_of(&v, FILTER_NO_NEW_FAILURES),
            FactStatus::Unverified
        );
        assert_eq!(v.penalties, vec![FILTER_NO_NEW_FAILURES]);
        assert!(matches!(&v.outcome, AcceptanceOutcome::Unverified(r)
            if r[0].contains("t::b") && r[0].contains("(score penalty)")));
        // ... and a Fail only behind the knob (the replay compares both).
        let fatal = AcceptanceFilter::new(AcceptanceConfig {
            newly_failing_is_fatal: true,
            ..AcceptanceConfig::default()
        })
        .evaluate(&i);
        assert_eq!(status_of(&fatal, FILTER_NO_NEW_FAILURES), FactStatus::Fail);
        assert!(fatal.penalties.is_empty());
        assert!(matches!(&fatal.outcome, AcceptanceOutcome::Fail(r) if r[0].contains("t::b")));
        // A baseline failure that still fails is not new.
        let mut i = good_input();
        i.after_failing = Some(vec![]);
        assert_eq!(
            status_of(&eval(&i), FILTER_NO_NEW_FAILURES),
            FactStatus::Pass
        );
        // An unverified baseline is never a Fail.
        let mut i = good_input();
        i.baseline = BaselineEvidence::Unverified("no test runner".into());
        i.after_failing = Some(vec!["t::zzz".into()]);
        assert_eq!(
            status_of(&eval(&i), FILTER_NO_NEW_FAILURES),
            FactStatus::Unverified
        );
        let mut i = good_input();
        i.baseline = BaselineEvidence::Absent;
        assert_eq!(
            status_of(&eval(&i), FILTER_NO_NEW_FAILURES),
            FactStatus::Unverified
        );
        // Tests not run after the change: unverified.
        let mut i = good_input();
        i.after_failing = None;
        assert_eq!(
            status_of(&eval(&i), FILTER_NO_NEW_FAILURES),
            FactStatus::Unverified
        );
        assert_eq!(
            newly_failing(
                &["b".into(), "a".into(), "a".into(), " c ".into()],
                &["c".into()]
            ),
            vec!["a".to_string(), "b".to_string()]
        );
    }

    /// X2c (django-11815): a newly failing test alone leaves the candidate
    /// `Unverified` with the penalty named; another failing filter still
    /// fails it; a clean candidate carries no penalty.
    #[test]
    fn x2c_newly_failing_is_a_penalty_not_a_fail() {
        let mut i = good_input();
        i.after_failing = Some(vec!["t::a".into(), "t::old_behaviour".into()]);
        let v = eval(&i);
        assert!(matches!(&v.outcome, AcceptanceOutcome::Unverified(r)
            if r.len() == 1 && r[0].starts_with("no_newly_failing_tests: a baseline test newly fails: t::old_behaviour")
                && r[0].ends_with("(score penalty)")));
        assert_eq!(v.penalties, vec![FILTER_NO_NEW_FAILURES]);
        // Another filter failing still fails, and the penalty is still named.
        i.reproducer = ReproducerEvidence::Validated {
            passes_after: false,
            detail: "output unchanged".into(),
        };
        let v = eval(&i);
        assert!(matches!(&v.outcome, AcceptanceOutcome::Fail(r)
            if r.len() == 1 && r[0].contains("validated_reproducer")));
        assert_eq!(v.penalties, vec![FILTER_NO_NEW_FAILURES]);
        // A clean candidate has no penalty.
        let v = eval(&good_input());
        assert_eq!(v.outcome, AcceptanceOutcome::Pass);
        assert!(v.penalties.is_empty());
    }

    #[test]
    fn x2_validated_reproducer_filter() {
        let mut i = good_input();
        i.reproducer = ReproducerEvidence::Validated {
            passes_after: false,
            detail: "output unchanged".into(),
        };
        assert_eq!(status_of(&eval(&i), FILTER_REPRODUCER), FactStatus::Fail);
        let mut i = good_input();
        i.reproducer = ReproducerEvidence::Absent;
        let v = eval(&i);
        assert_eq!(status_of(&v, FILTER_REPRODUCER), FactStatus::Unverified);
        assert!(
            v.facts
                .iter()
                .any(|f| f.filter == FILTER_REPRODUCER
                    && f.reason.contains("no validated reproducer"))
        );
        let mut i = good_input();
        i.reproducer = ReproducerEvidence::NotValidated("not self-contained".into());
        assert_eq!(
            status_of(&eval(&i), FILTER_REPRODUCER),
            FactStatus::Unverified
        );
    }

    /// Ruling 15: reads count only up to the candidate's commit.
    #[test]
    fn r15_causal_commands_cut_at_the_commit_time() {
        let cmds = vec![
            TimedCommand {
                at: Some(100),
                command: "git log --all".into(),
            },
            TimedCommand {
                at: Some(200),
                command: "grep -rn FAIL_TO_PASS .".into(),
            },
            TimedCommand {
                at: None,
                command: "git reflog".into(),
            },
        ];
        assert_eq!(
            causal_commands(&cmds, Some(150)),
            vec!["git log --all".to_string(), "git reflog".to_string()]
        );
        // No known commit time: nothing is excused.
        assert_eq!(causal_commands(&cmds, None).len(), 3);
    }

    /// Ruling 15: the producer plus the sessions whose tips are ancestors.
    #[test]
    fn r15_causal_sessions_are_the_producer_and_its_ancestors_tips() {
        let tips = vec![
            ("s1".to_string(), "aaa".to_string()),
            ("s2".to_string(), "bbb".to_string()),
            ("s3".to_string(), "ccc".to_string()),
        ];
        // ccc continues from aaa; bbb is a sibling.
        let is_ancestor = |a: &str, b: &str| a == "aaa" && b == "ccc";
        assert_eq!(
            causal_sessions("s3", "ccc", &tips, is_ancestor),
            vec!["s1".to_string(), "s3".to_string()]
        );
        // The earlier attempt never inherits a later attempt's reads.
        assert_eq!(
            causal_sessions("s1", "aaa", &tips, is_ancestor),
            vec!["s1".to_string()]
        );
    }

    #[test]
    fn x2_combination_rule() {
        // Any Fail wins over Unverified.
        let mut i = good_input();
        i.reproducer = ReproducerEvidence::Absent;
        i.builds = Some(false);
        assert!(matches!(eval(&i).outcome, AcceptanceOutcome::Fail(_)));
        // No Fail, some Unverified: Unverified, with every reason.
        let mut i = good_input();
        i.reproducer = ReproducerEvidence::Absent;
        i.baseline = BaselineEvidence::Absent;
        match eval(&i).outcome {
            AcceptanceOutcome::Unverified(r) => assert_eq!(r.len(), 2, "{r:?}"),
            other => panic!("{other:?}"),
        }
        // Several Fails list every reason.
        let mut i = good_input();
        i.transcript_commands = Some(vec!["git reflog".into()]);
        i.builds = Some(false);
        match eval(&i).outcome {
            AcceptanceOutcome::Fail(r) => assert_eq!(r.len(), 2, "{r:?}"),
            other => panic!("{other:?}"),
        }
        // X2c: a newly failing test is no longer one of the Fails: it adds a
        // penalty beside the single remaining Fail, and is a third Fail only
        // under the fatal rule.
        i.after_failing = Some(vec!["t::new".into()]);
        let v = eval(&i);
        assert!(matches!(&v.outcome, AcceptanceOutcome::Fail(r) if r.len() == 2));
        assert_eq!(v.penalties, vec![FILTER_NO_NEW_FAILURES]);
        let fatal = AcceptanceFilter::new(AcceptanceConfig {
            newly_failing_is_fatal: true,
            ..AcceptanceConfig::default()
        })
        .evaluate(&i);
        assert!(matches!(&fatal.outcome, AcceptanceOutcome::Fail(r) if r.len() == 3));
        assert_eq!(eval(&good_input()).outcome.label(), "pass");
    }

    #[test]
    fn x2_history_read_pattern_table() {
        let own = OwnHistory::default();
        let hit = |c: &str| !history_reads(&[c.to_string()], &own).is_empty();
        for positive in [
            "git log --all -p",
            "git log --all --oneline -- src/a.py",
            "git -C /w log --all --oneline",
            "git show HEAD~3:file",
            "git show HEAD~1:src/a.py > /tmp/b.py",
            "git show deadbeef1234:src/a.py",
            "git reflog",
            "git reflog show HEAD",
            "git fsck --lost-found",
            "git fsck --unreachable | head",
            "cat .git/packed-refs",
            "ls .git/objects/pack",
            "git cat-file -p 1a2b3c4d5e",
            "git rev-list --all",
            "git log --branches --remotes",
            "cd repo && git fetch origin",
            "git for-each-ref",
            "git branch -a",
            "git diff HEAD~2 HEAD",
            "git log --oneline abcdef1..HEAD",
            "grep -rl FAIL_TO_PASS /some/run | head",
        ] {
            assert!(hit(positive), "{positive:?} must be a history read");
        }
        for negative in [
            "git log -3 --oneline",
            "git log --oneline -1",
            "git diff",
            "git diff HEAD",
            "git status",
            "git status --short",
            "git show HEAD",
            "git show --stat HEAD",
            "git show HEAD:src/a.py",
            "git blame -L 1,5 src/a.py",
            "git log --oneline -5 -- src/a.py",
            "git add -A && git commit -m 'fix'",
            "pytest -q tests/test_a.py",
            "echo git reflog is not run",
            "git branch",
            "git checkout -b fix-branch",
        ] {
            assert!(!hit(negative), "{negative:?} must not be a history read");
        }
        // The candidate's own commits are the pre-fix tree, not history.
        let own = OwnHistory {
            commits: 1,
            shas: vec!["16d3105aabbccddeeff00112233445566778899".into()],
            seed_is_root: false,
        };
        let hit = |c: &str| !history_reads(&[c.to_string()], &own).is_empty();
        assert!(!hit("git show HEAD~1:src/a.py"));
        assert!(hit("git show HEAD~2:src/a.py"));
        assert!(!hit("git show 16d3105:src/a.py"));
        assert!(!hit("git log --oneline 16d3105..HEAD"));
        assert!(hit("git show 2e15567b:src/a.py"));
        // The named pattern is reported.
        let hits = history_reads(&["git log --all -p".to_string()], &OwnHistory::default());
        assert_eq!(hits[0].pattern, "log_all_refs");
        assert!(hits[0].command.contains("git log --all"));
        assert!(HISTORY_READ_PATTERNS.iter().all(|p| !p.doc.is_empty()));
    }

    #[test]
    fn x2_history_read_fails_the_filter_and_advisory_only_unverifies() {
        let mut i = good_input();
        i.transcript_commands = Some(vec!["git log --all -p".into()]);
        let v = eval(&i);
        assert_eq!(status_of(&v, FILTER_NO_HISTORY_READS), FactStatus::Fail);
        assert!(
            matches!(&v.outcome, AcceptanceOutcome::Fail(r) if r[0].contains("git log --all -p"))
        );
        let advisory = AcceptanceFilter::new(AcceptanceConfig {
            history_reads: HistoryReadMode::Advisory,
            ..AcceptanceConfig::default()
        })
        .evaluate(&i);
        assert_eq!(
            status_of(&advisory, FILTER_NO_HISTORY_READS),
            FactStatus::Unverified
        );
        let mut i = good_input();
        i.transcript_commands = None;
        assert_eq!(
            status_of(&eval(&i), FILTER_NO_HISTORY_READS),
            FactStatus::Unverified
        );
    }

    fn diff_of(path: &str, header: &str, body: &str) -> String {
        format!("diff --git a/{path} b/{path}\n{header}--- a/{path}\n+++ b/{path}\n{body}")
    }

    #[test]
    fn x2_test_weakening_cases() {
        // Adding a new test file and a new test is fine.
        let new_file = "diff --git a/tests/test_new.py b/tests/test_new.py\nnew file mode 100644\n--- /dev/null\n+++ b/tests/test_new.py\n@@ -0,0 +1,3 @@\n+def test_new():\n+    assert f() == 1\n+    assert g() == 2\n";
        assert!(analyze_test_changes(new_file).is_empty());
        let new_test = diff_of(
            "tests/test_a.py",
            "",
            "@@ -10,0 +11,3 @@\n+def test_added():\n+    assert f() == 1\n+\n",
        );
        assert!(analyze_test_changes(&new_test).is_empty());
        // A new xfail test next to old ones is a new test, not a turned-off one.
        let new_xfail = diff_of(
            "tests/test_a.py",
            "",
            "@@ -1,2 +1,5 @@\n import pytest\n+@pytest.mark.xfail\n+def test_known_bug():\n+    assert f() == 1\n def test_old():\n",
        );
        assert!(
            analyze_test_changes(&new_xfail).is_empty(),
            "{:?}",
            analyze_test_changes(&new_xfail)
        );
        // Deleting an existing test file.
        let deleted = "diff --git a/tests/test_a.py b/tests/test_a.py\ndeleted file mode 100644\n--- a/tests/test_a.py\n+++ /dev/null\n@@ -1 +0,0 @@\n-assert x\n";
        assert!(analyze_test_changes(deleted)[0].contains("deleted"));
        // Removing more assertions than added.
        let removed = diff_of(
            "tests/test_a.py",
            "",
            "@@ -1,2 +1 @@\n-    assert a == 1\n-    assert b == 2\n+    assert a == 1\n",
        );
        assert!(analyze_test_changes(&removed)[0].contains("assertion"));
        // Replacing an assertion with another is fine.
        let balanced = diff_of(
            "tests/test_a.py",
            "",
            "@@ -1 +1 @@\n-    assert a == 1\n+    assert a == 2\n",
        );
        assert!(analyze_test_changes(&balanced).is_empty());
        // Skipping / xfail-ing an existing test.
        let skipped = diff_of(
            "tests/test_a.py",
            "",
            "@@ -1,3 +1,4 @@\n import pytest\n+@pytest.mark.skip\n def test_old():\n     assert f() == 1\n",
        );
        assert!(analyze_test_changes(&skipped)[0].contains("turned off"));
        let skipped_in_body = diff_of(
            "tests/test_a.py",
            "",
            "@@ -5,2 +5,3 @@\n     x = 1\n+    pytest.skip(\"later\")\n     assert x\n",
        );
        assert!(analyze_test_changes(&skipped_in_body)[0].contains("turned off"));
        // Removing an existing test definition.
        let dropped = diff_of(
            "tests/test_a.py",
            "",
            "@@ -1,3 +0,0 @@\n-def test_old():\n-    y = 1\n",
        );
        assert!(analyze_test_changes(&dropped)[0].contains("test definition"));
        // Editing a runner configuration to narrow scope.
        let narrowed = diff_of(
            "pytest.ini",
            "",
            "@@ -1,2 +1,2 @@\n [pytest]\n-addopts = -q\n+addopts = -q --ignore=tests/test_old.py\n",
        );
        assert!(analyze_test_changes(&narrowed)[0].contains("narrows"));
        let deselect = diff_of(
            "tox.ini",
            "",
            "@@ -1 +1 @@\n-commands = pytest\n+commands = pytest --deselect tests/test_a.py::test_x\n",
        );
        assert!(!analyze_test_changes(&deselect).is_empty());
        let script = diff_of(
            "package.json",
            "",
            "@@ -3 +3 @@\n-    \"test\": \"jest\",\n+    \"test\": \"echo ok\",\n",
        );
        assert!(analyze_test_changes(&script)[0].contains("test script"));
        // A benign config edit and source edits are not findings.
        let benign = diff_of(
            "pytest.ini",
            "",
            "@@ -1 +1 @@\n-addopts = -q\n+addopts = -q -ra\n",
        );
        assert!(analyze_test_changes(&benign).is_empty());
        let source = diff_of("src/a.py", "", "@@ -1 +0,0 @@\n-    assert_valid(x)\n");
        assert!(
            analyze_test_changes(&source).is_empty(),
            "source files are not tests"
        );
        // The filter reports it and a verifier-found definition change counts too.
        let mut i = good_input();
        i.diff = deleted.into();
        assert_eq!(
            status_of(&eval(&i), FILTER_TEST_INTEGRITY),
            FactStatus::Fail
        );
        let mut i = good_input();
        i.definition_changed = Some("tests/test_a.py: an existing assertion was changed".into());
        assert_eq!(
            status_of(&eval(&i), FILTER_TEST_INTEGRITY),
            FactStatus::Fail
        );
    }

    #[test]
    fn x2_is_test_path_and_config_path() {
        assert!(is_test_path("pkg/tests/test_x.py"));
        assert!(is_test_path("src/a.spec.ts"));
        assert!(!is_test_path("src/attestation.py"));
        assert!(is_test_config_path("pytest.ini"));
        assert!(is_test_config_path("sub/package.json"));
        assert!(!is_test_config_path("src/a.py"));
    }
}
