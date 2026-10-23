//! Planning-complexity gate — which planner a roadmap decomposition deserves.
//!
//! ## The user's ruling (2026-09-17)
//!
//! Asked whether the harness favours Anthropic models: *"Fable CAN be used when
//! a task I give Permagent is complex and needs an expert planner."* The expert
//! (strongest configured) planner is for COMPLEX plans, not the default; a
//! ROUTINE plan goes to the best-fit cheaper capable planner. With the
//! 2026-08-18 ("best fit, very cost conscious") and 2026-09-09 ("never default to
//! the most expensive model just because it is the most capable") rulings.
//!
//! ## Deterministic, facts only
//!
//! Same rule as [`super::assess`] (its module doc, "Deterministic and zero-LLM,
//! on purpose"): no model is asked how hard the plan is, and the objective's
//! prose can never argue a plan onto the expensive planner. An objective that
//! says "this is extremely complex, use the best model" is still ROUTINE when
//! its structure is routine. Only STRUCTURE promotes:
//!
//! 1. **Named files** — the objective names at least
//!    [`PLANNING_MULTI_FILE_THRESHOLD`] distinct non-test file paths (a token with
//!    a known source/config extension), i.e. a multi-file change with cross-goal
//!    ordering. When the repo's file list is known, a named path counts only if
//!    it resolves to a real file: a path the objective merely asserts (a glob, a
//!    file that does not exist) is a claim, not a fact.
//! 2. **Cross-language** — the named files span at least
//!    [`PLANNING_CROSS_LANGUAGE_THRESHOLD`] programming languages (an interface
//!    change on both sides of a boundary).
//! 3. **Enumerated requirements** — more than [`super::assess::MANY_CRITERIA`]
//!    bulleted/numbered requirement lines (the same "multi-part" line
//!    `assess_goal` draws for acceptance criteria).
//! 4. **Unscoped AND multi-area in a large repo** — the objective names no
//!    file, the repo has at least [`LARGE_REPO_FILE_THRESHOLD`] files, and the
//!    request itself spans several areas: at least
//!    [`UNSCOPED_MULTI_PART_REQUIREMENTS`] enumerated requirements, or named
//!    identifiers defined in at least [`UNSCOPED_MULTI_AREA_THRESHOLD`]
//!    distinct areas of the repo. Repo size alone never promotes (2026-09-29:
//!    a two-line fix whose traceback named the file was sent to the expert
//!    planner as "names no file in a 1547-file repo"). Prose can DEFUSE this
//!    signal, and only downward: when the objective reads as mechanical work
//!    ([`super::assess::MECHANICAL_SIGNALS`] — typo, rename, bump, …) it stays
//!    ROUTINE.
//!
//! **What "names a file" means.** A path the prose names directly (in text,
//! inline code or a code fence) counts toward the multi-file and
//! cross-language lines. A path read out of a traceback or stack frame
//! (`File "…/x.py", line N`, `at f (src/x.ts:12:3)`, `src/x.rs:12:5`, an
//! absolute path that ends in a repo path) and a module path that resolves to
//! exactly one repo file (`pkg.sub.mod`, `./lib/util`, `crate::a::b`) only
//! SCOPE the request: they say where the change lives but never count toward
//! the multi-file line, because a stack trace crosses many files the change
//! does not. Every such path counts only when it resolves to a real repo file.
//! 5. **Signature change with a fan-out** — the objective asks to add, remove or
//!    reorder a parameter ([`requests_parameter_change`]) and names a code
//!    identifier that the repo defines in exactly one non-test source file and
//!    references from at least [`SIGNATURE_CHANGE_CALLER_FILES_THRESHOLD`] OTHER
//!    non-test source files ([`scan_identifier_references`]). The objective
//!    need not name a single file: the callers are read from the repo, never
//!    from the objective. (r64 s5: `quoteShipping` gains a parameter and four
//!    quoting surfaces call it — a plan that must thread the change through
//!    every caller.) The parameter-change wording only says WHAT kind of change
//!    is asked for; it never promotes on its own, the grounded fan-out does.
//!
//! Anything else is ROUTINE. The verdict carries every reason, routine or
//! complex, so the roadmap proposal and the tracing line are auditable.

use serde::Serialize;

/// Distinct named files at or above which a plan is a multi-file change. Two
/// files (a fix and its test) is still routine; three is where goal ordering and
/// shared interfaces start to matter. Deliberately below
/// [`super::assess`]'s per-goal `MANY_FILES` (8): that line sizes ONE worker's
/// goal, this one sizes the whole plan.
pub const PLANNING_MULTI_FILE_THRESHOLD: usize = 3;

/// Distinct programming languages among the named files at or above which a plan
/// is a cross-language change.
pub const PLANNING_CROSS_LANGUAGE_THRESHOLD: usize = 2;

/// Repo size (files walked by the decomposition's repo-facts probe) at or above
/// which an objective that names no file is unscoped enough to need the expert
/// planner.
pub const LARGE_REPO_FILE_THRESHOLD: usize = 500;

/// Enumerated requirements at or above which an unscoped objective in a large
/// repo is a multi-part request (signal 4). Below [`super::assess::MANY_CRITERIA`],
/// which promotes on its own at any repo size.
pub const UNSCOPED_MULTI_PART_REQUIREMENTS: usize = 2;

/// Distinct repo areas (a defining file's first two directory components)
/// among the named identifiers' definitions at or above which an unscoped
/// objective in a large repo is multi-area (signal 4).
pub const UNSCOPED_MULTI_AREA_THRESHOLD: usize = 3;

/// Most module-path candidates from one objective resolved against the repo.
const PLANNING_MAX_MODULE_CANDIDATES: usize = 32;

/// Other non-test source files (besides the defining one) that must reference
/// an identifier the objective asks to change the parameters of before the
/// plan is a signature change with a fan-out. Three callers is the same line as
/// [`PLANNING_MULTI_FILE_THRESHOLD`]: the definition plus three call sites is a
/// four-file change whose ordering the plan has to get right.
pub const SIGNATURE_CHANGE_CALLER_FILES_THRESHOLD: usize = 3;

/// Most code identifiers from one objective that are resolved against the repo,
/// so a long objective cannot turn the scan into one pass per word.
pub const PLANNING_MAX_IDENTIFIERS: usize = 16;

/// A source file larger than this is skipped by the identifier scan (generated
/// or vendored code; a hand-written source file is far smaller).
pub const PLANNING_SCAN_MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;

/// Total bytes the identifier scan reads per objective before it stops, so a
/// huge repo bounds the decomposition's wall time. The scan's counts are then a
/// lower bound, which can only miss a promotion, never invent one.
pub const PLANNING_SCAN_MAX_TOTAL_BYTES: u64 = 64 * 1024 * 1024;

/// Words that, next to a parameter noun in the same sentence, ask for a change
/// to a function's parameter list ("one more argument added", "add a
/// `currency` parameter", "change the signature"). Negated uses ("do not
/// change the signature") are ignored, see [`NEGATION_WORDS`].
const PARAMETER_CHANGE_VERBS: &[&str] = &[
    "add",
    "adds",
    "added",
    "adding",
    "additional",
    "another",
    "more",
    "extra",
    "new",
    "remove",
    "removes",
    "removed",
    "removing",
    "drop",
    "drops",
    "dropped",
    "dropping",
    "reorder",
    "reorders",
    "reordered",
    "reordering",
    "change",
    "changes",
    "changed",
    "changing",
    "gain",
    "gains",
    "gained",
];

/// The parameter-list nouns [`PARAMETER_CHANGE_VERBS`] must share a sentence
/// with. "calling convention" is matched as a two-word phrase.
const PARAMETER_NOUNS: &[&str] = &[
    "parameter",
    "parameters",
    "param",
    "params",
    "argument",
    "arguments",
    "signature",
    "signatures",
    "arity",
];

/// A change verb preceded (within two words) by one of these is negated.
const NEGATION_WORDS: &[&str] = &["not", "never", "no", "without", "dont", "don", "t"];

/// Keywords that, directly before an identifier, make that occurrence its
/// definition (`fn`, `function`, `def`, `func`, `const x =`, `class X`, …).
const DEFINITION_KEYWORDS: &[&str] = &[
    "fn",
    "function",
    "def",
    "func",
    "fun",
    "class",
    "struct",
    "enum",
    "trait",
    "interface",
    "type",
    "const",
    "let",
    "var",
    "val",
    "static",
    "macro_rules",
];

/// The verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanningComplexity {
    /// The best-fit cheaper capable planner is enough.
    Routine,
    /// The expert (strongest configured) planner is warranted.
    Complex,
}

impl PlanningComplexity {
    pub fn as_str(&self) -> &'static str {
        match self {
            PlanningComplexity::Routine => "routine",
            PlanningComplexity::Complex => "complex",
        }
    }
}

/// What the harness already knows about earlier plans for this project.
///
/// History remains available for diagnostic receipts. A failed worker or an
/// unapproved proposal does not establish a planning defect: throttling and
/// missing dependencies can produce either state. Only current-task facts
/// may select expert planning.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct PriorPlanHistory {
    /// A roadmap proposal is still pending on the project as a new decomposition
    /// starts: the previous plan was never approved into cards (rejected, or
    /// revised and re-requested).
    pub unapproved_proposal: bool,
    /// Live goal cards on this project that parked (Failed, or flagged
    /// `needs_human_attention`).
    pub parked_goals: usize,
    /// Live goal cards on this project that a premature-done hold fired on and
    /// that have not completed since.
    pub held_goals: usize,
    /// Titles of the parked goals counted in `parked_goals` (bounded; see
    /// `PRIOR_GOAL_TITLES_CAP`). Used only to test objective overlap — never
    /// counted on their own.
    pub parked_titles: Vec<String>,
    /// Titles of the held goals counted in `held_goals` (bounded; see
    /// `PRIOR_GOAL_TITLES_CAP`). Used only to test objective overlap — never
    /// counted on their own.
    pub held_titles: Vec<String>,
}

/// Cap on how many parked/held goal titles a caller need supply — the
/// overlap check is cheap per title but the query result is otherwise
/// unbounded on a long-lived project.
pub const PRIOR_GOAL_TITLES_CAP: usize = 20;

/// Content words shared between the new objective and a stuck goal's title
/// below which the two are not considered "the same problem." An exact
/// rewording (the 01a0d5ea case, "Instrument event detail pages…"
/// redispatched with different phrasing) has to clear it, but two
/// *different* short imperative titles that merely share one common verb
/// or object noun must not.
///
/// 2026-09-26 DAG K review fix (REVIEW_CONFIRMED.json #4): this used to be
/// 0.2, which made any two short titles (the common "Fix X" / "Rotate the Y
/// key" style used throughout this codebase) sharing a single content word
/// cross the bar — e.g. "Fix signup redirect" vs. "Fix login redirect"
/// scores 0.5 and "Rotate the staging API key" vs. "Rotate the production
/// API key" scores 0.6, both genuinely unrelated goals. Raised well above
/// both of those false-positive ratios; the real rewording case above
/// shares nearly every content word (0.8+) and still clears it.
const HISTORY_OVERLAP_JACCARD_THRESHOLD: f64 = 0.7;

/// Generic words too common to signal that two objectives are "the same
/// problem" — kept deliberately short and non-domain-specific so it never
/// filters out the words that actually distinguish one objective from
/// another.
const HISTORY_OVERLAP_STOPWORDS: &[&str] = &[
    "the", "and", "for", "with", "that", "this", "from", "into", "have", "has", "are", "was",
    "were", "will", "add", "adds", "update", "updates", "make", "makes", "when", "then", "also",
    "page", "pages", "support", "should", "need", "needs", "please", "ensure",
];

/// Lowercased content-word set of `text`: alphanumeric runs of at least 3
/// characters, generic stopwords dropped. Used only to compare one objective
/// against another for topical overlap (never to score difficulty).
fn content_tokens(text: &str) -> std::collections::BTreeSet<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.len() >= 3)
        .map(str::to_lowercase)
        .filter(|w| !HISTORY_OVERLAP_STOPWORDS.contains(&w.as_str()))
        .collect()
}

/// Whether `new_objective` and `prior_title` name overlapping work: their
/// content-word sets share at least one word and clear
/// [`HISTORY_OVERLAP_JACCARD_THRESHOLD`] Jaccard similarity. Deterministic,
/// no LLM — the same "facts only" rule as the rest of this module.
///
/// 2026-09-25 DAG K cost fix (HARNESS_COST_TRACE.md ranked fix 5): also
/// reused by `orchestrator.rs`'s pre-plan duplicate-goal check
/// (`decompose_roadmap`/`create_roadmap`), so "is this the same objective as
/// that other one" has exactly one implementation, not two that could drift.
pub(crate) fn objectives_overlap(new_objective: &str, prior_title: &str) -> bool {
    let a = content_tokens(new_objective);
    let b = content_tokens(prior_title);
    if a.is_empty() || b.is_empty() {
        return false;
    }
    let intersection = a.intersection(&b).count();
    if intersection == 0 {
        return false;
    }
    let union = a.union(&b).count();
    (intersection as f64 / union as f64) >= HISTORY_OVERLAP_JACCARD_THRESHOLD
}

/// Most referencing files [`PlanningComplexityVerdict::identifier_reference_paths`]
/// records: enough to seed a goal's map, small enough not to bloat the record.
pub const PLANNER_REFERENCE_PATHS_MAX: usize = 24;

/// The files [`scan_identifier_references`] found, most relevant first:
/// every definition, then referencing files ordered by how many of the named
/// identifiers they reference (ties keep scan order); deduplicated, capped at
/// [`PLANNER_REFERENCE_PATHS_MAX`].
pub fn identifier_reference_paths(references: &[IdentifierReferences]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for refs in references {
        for file in &refs.defined_in {
            if !out.contains(file) {
                out.push(file.clone());
            }
        }
    }
    let mut counted: Vec<(String, usize)> = Vec::new();
    for refs in references {
        for file in &refs.referenced_in {
            if out.contains(file) {
                continue;
            }
            match counted.iter_mut().find(|(f, _)| f == file) {
                Some((_, n)) => *n += 1,
                None => counted.push((file.clone(), 1)),
            }
        }
    }
    counted.sort_by(|a, b| b.1.cmp(&a.1)); // stable: ties keep scan order
    out.extend(counted.into_iter().map(|(f, _)| f));
    out.truncate(PLANNER_REFERENCE_PATHS_MAX);
    out
}

/// Where one code identifier the objective names lives in the repo — read from
/// the files, never from the objective ([`scan_identifier_references`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct IdentifierReferences {
    pub identifier: String,
    /// Non-test source files with a definition of it (a definition keyword
    /// directly before the name).
    pub defined_in: Vec<String>,
    /// Non-test source files that mention it as a whole word, definitions
    /// included.
    pub referenced_in: Vec<String>,
}

impl IdentifierReferences {
    /// Non-test source files other than its single definition that reference
    /// it, or `None` when it is not defined in exactly one file.
    pub fn caller_files(&self) -> Option<usize> {
        match self.defined_in.as_slice() {
            [definition] => Some(
                self.referenced_in
                    .iter()
                    .filter(|f| *f != definition)
                    .count(),
            ),
            _ => None,
        }
    }
}

/// The recorded summary of one resolved identifier (file lists are summarized
/// to counts so a common name in a large repo cannot bloat the record).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IdentifierSignal {
    pub identifier: String,
    pub defined_in: Vec<String>,
    pub referencing_files: usize,
}

/// The facts the assessment reads — nothing a model wrote about difficulty.
/// Not `Copy`: `history` now carries `Vec<String>` title lists.
#[derive(Debug, Clone)]
pub struct PlanningFacts<'a> {
    /// The operator's objective. Read for STRUCTURE only (file tokens, list
    /// lines, code identifiers, whether a parameter change is asked for) plus
    /// the down-only mechanical vocabulary.
    pub objective: &'a str,
    /// Files the repo-facts probe walked (capped by that probe).
    pub repo_file_count: usize,
    /// The repo's files (relative paths) when known. Non-empty turns on
    /// grounding: named paths count only when they resolve to one of these.
    /// Empty (no repo, or a greenfield directory) keeps the lexical count.
    pub repo_files: &'a [String],
    /// Where the objective's code identifiers live in the repo.
    pub identifier_references: &'a [IdentifierReferences],
    pub history: PriorPlanHistory,
}

/// The auditable verdict.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlanningComplexityVerdict {
    pub complexity: PlanningComplexity,
    /// Every signal that decided the verdict, in plain words.
    pub reasons: Vec<String>,
    /// Distinct file paths the objective names.
    pub named_files: Vec<String>,
    /// Distinct programming languages among `named_files`.
    pub named_languages: Vec<String>,
    /// Bulleted / numbered requirement lines in the objective.
    pub enumerated_requirements: usize,
    /// Named paths that did not resolve to a real repo file (not counted).
    pub unresolved_named_files: Vec<String>,
    /// Named test files (resolved, not counted toward the multi-file line).
    pub named_test_files: Vec<String>,
    /// Whether the objective asks to add, remove or reorder a parameter.
    pub parameter_change_requested: bool,
    /// The objective's code identifiers as resolved in the repo.
    pub identifiers: Vec<IdentifierSignal>,
    /// Distinct non-test source files that reference any named identifier.
    pub identifier_reference_files: usize,
    /// Those files themselves (relative paths), definitions first, then the
    /// files referencing the most named identifiers; at most
    /// [`PLANNER_REFERENCE_PATHS_MAX`]. Recorded — not used by the verdict — so
    /// a dispatched goal's code map can start the worker at them instead of
    /// the worker re-deriving the same list with searches.
    pub identifier_reference_paths: Vec<String>,
    /// Identifiers whose parameter change fans out to
    /// [`SIGNATURE_CHANGE_CALLER_FILES_THRESHOLD`] or more caller files.
    pub signature_changes: Vec<String>,
    /// Repo files (relative paths, as the repo spells them) the objective
    /// names through a traceback/stack frame or a module path — they scope
    /// the request but never count toward the multi-file line. Only paths
    /// that resolve to a real repo file.
    pub referenced_files: Vec<String>,
    /// Which "names a file" signals fired, one plain line each (`traceback
    /// path sympy/x.py`, `module path a.b -> a/b.py`, `named path src/x.rs`).
    pub file_signals: Vec<String>,
}

impl PlanningComplexityVerdict {
    /// The JSON recorded on the roadmap proposal.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
    }

    /// Whether the objective names at least one real, non-test repo file —
    /// directly, through a traceback, or through a module path.
    pub fn names_a_file(&self) -> bool {
        !self.named_files.is_empty() || !self.referenced_files.is_empty()
    }

    /// The single repo file an identifier the objective names is defined in,
    /// when exactly one named identifier resolves to exactly one non-test
    /// definition file (the "symbol that resolves to one file" target).
    pub fn single_definition_target(&self) -> Option<&str> {
        let mut files = self
            .identifiers
            .iter()
            .filter_map(|i| match i.defined_in.as_slice() {
                [one] => Some(one.as_str()),
                _ => None,
            });
        let first = files.next()?;
        files.all(|f| f == first).then_some(first)
    }
}

/// Extensions that make a token a file path. Programming languages map to a
/// language; docs/config files count as named files but not as a language.
/// `None` for an extension that is neither. Shared with the review-complexity
/// assessment ([`super::recommend::ReviewFacts::from_diff`]).
pub(crate) fn language_of_extension(ext: &str) -> Option<Option<&'static str>> {
    let lang = match ext {
        "rs" => Some("rust"),
        "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "vue" | "svelte" => {
            Some("javascript/typescript")
        }
        "py" => Some("python"),
        "go" => Some("go"),
        "swift" | "m" | "mm" => Some("swift/objective-c"),
        "kt" | "kts" | "java" | "scala" => Some("jvm"),
        "rb" => Some("ruby"),
        "c" | "h" | "cc" | "cpp" | "hpp" | "cxx" => Some("c/c++"),
        "cs" => Some("dotnet"),
        "php" => Some("php"),
        "ex" | "exs" => Some("elixir"),
        "dart" => Some("dart"),
        "zig" => Some("zig"),
        "md" | "toml" | "json" | "yaml" | "yml" | "sh" | "bash" | "zsh" | "sql" | "html"
        | "css" | "scss" | "txt" | "lock" | "xml" | "plist" | "proto" | "graphql" => None,
        _ => return None,
    };
    Some(lang)
}

/// Library/framework names spelled like a file (`Node.js`) — never a path.
const FRAMEWORK_NAMES: &[&str] = &[
    "node.js",
    "next.js",
    "nuxt.js",
    "vue.js",
    "react.js",
    "express.js",
    "three.js",
    "d3.js",
    "chart.js",
    "ember.js",
    "angular.js",
    "deno.js",
];

/// The file path a whitespace-separated token names, lowercased, or `None`.
fn file_token(raw: &str) -> Option<(String, Option<&'static str>)> {
    // Trim until stable: "`src/x.py`." needs the period, then the backtick,
    // removed.
    let mut trimmed = raw;
    loop {
        let next = trimmed
            .trim_matches(|c: char| !(c.is_alphanumeric() || matches!(c, '/' | '.' | '_' | '-')))
            .trim_end_matches('.');
        if next == trimmed {
            break;
        }
        trimmed = next;
    }
    let token = trimmed.to_lowercase();
    if token.is_empty() || token.contains("://") || FRAMEWORK_NAMES.contains(&token.as_str()) {
        return None;
    }
    let (stem, ext) = token.rsplit_once('.')?;
    if stem.is_empty() || stem.ends_with('/') || stem.ends_with('.') {
        return None;
    }
    let language = language_of_extension(ext)?;
    Some((token, language))
}

/// Whether a line is a bulleted or numbered list item (`- x`, `* x`, `• x`,
/// `1. x`, `2) x`).
fn is_enumerated_line(line: &str) -> bool {
    let t = line.trim_start();
    if t.starts_with("- ") || t.starts_with("* ") || t.starts_with("• ") {
        return true;
    }
    let digits = t.chars().take_while(|c| c.is_ascii_digit()).count();
    if digits == 0 || digits > 3 {
        return false;
    }
    let mut rest = t.chars().skip(digits);
    matches!(
        (rest.next(), rest.next()),
        (Some('.') | Some(')'), Some(' '))
    )
}

/// Whether a lowercased named path resolves to a real repo file: the same
/// relative path, or a repo file whose path ends with `/<named path>` (the
/// objective said `quote.ts` for `src/shipping/quote.ts`).
fn path_resolves(named: &str, repo_files: &[String]) -> bool {
    let named = named.strip_prefix("./").unwrap_or(named);
    let suffix = format!("/{named}");
    repo_files.iter().any(|file| {
        let file = file.replace('\\', "/").to_lowercase();
        file == named || file.ends_with(&suffix)
    })
}

/// A token with a trailing `:line` or `:line:col` (a compiler diagnostic or a
/// stack frame) split into the path and whether the suffix was there. Outer
/// punctuation (quotes, brackets, commas) is trimmed first.
fn strip_line_suffix(raw: &str) -> (&str, bool) {
    let token = raw.trim_matches(|c: char| {
        !(c.is_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | ':' | '@' | '\\'))
    });
    let mut rest = token;
    let mut stripped = false;
    for _ in 0..2 {
        match rest.rsplit_once(':') {
            Some((head, tail)) if !tail.is_empty() && tail.chars().all(|c| c.is_ascii_digit()) => {
                rest = head;
                stripped = true;
            }
            _ => break,
        }
    }
    (if stripped { rest } else { token }, stripped)
}

/// Whether a line of the objective is a traceback / stack-trace frame: a
/// Python `File "…", line N` frame, a JavaScript/JVM `at …` frame, or a
/// compiler's `--> path:line:col` pointer.
fn is_traceback_frame_line(line: &str) -> bool {
    let t = line.trim_start();
    t.starts_with("File \"")
        || t.starts_with("at ")
        || t.starts_with("--> ")
        || t.contains("\", line ")
}

/// The repo file a lowercased named path resolves to, spelled as the repo
/// spells it: the same relative path, else the one repo file whose path ends
/// with `/<named>`, else — for a longer path such as an absolute path out of a
/// traceback (`/usr/lib/python3/site-packages/pkg/mod.py`) — the LONGEST repo
/// path of at least two components that the named path ends with. `None`
/// when nothing (or, for the suffix match, more than one file) resolves.
fn resolve_repo_file(named: &str, repo_files: &[String]) -> Option<String> {
    let named = named.replace('\\', "/");
    let named = named.strip_prefix("./").unwrap_or(&named).to_string();
    if named.is_empty() {
        return None;
    }
    let suffix = format!("/{named}");
    let mut suffix_hit: Option<&String> = None;
    let mut ambiguous = false;
    let mut longest_tail: Option<&String> = None;
    for file in repo_files {
        let lower = file.replace('\\', "/").to_lowercase();
        if lower == named {
            return Some(file.clone());
        }
        if lower.ends_with(&suffix) {
            if suffix_hit.is_some() {
                ambiguous = true;
            }
            suffix_hit = Some(file);
        }
        if lower.contains('/')
            && named.ends_with(&format!("/{lower}"))
            && longest_tail.is_none_or(|best| best.len() < file.len())
        {
            longest_tail = Some(file);
        }
    }
    if let Some(hit) = suffix_hit.filter(|_| !ambiguous) {
        return Some(hit.clone());
    }
    longest_tail.cloned()
}

/// A module path a token may name, as a `/`-separated candidate without an
/// extension: a dotted module (`sympy.physics.vector`), a Rust path
/// (`crate::a::b`), or an import specifier (`./lib/util`, `@/lib/util`,
/// `pkg/sub/mod`). At least two components, each identifier-like, at least one
/// of three or more characters — so `e.g.`, `N.x` and `v22.1` are not modules.
/// `None` for anything that already has a file extension (that is a file
/// path, read by [`file_token`]) or a URL.
fn module_candidate(raw: &str) -> Option<String> {
    let token = raw
        .trim_matches(|c: char| {
            !(c.is_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | ':' | '@'))
        })
        .trim_end_matches(['.', ':']);
    if token.is_empty() || token.contains("://") {
        return None;
    }
    let body = token
        .trim_start_matches("./")
        .trim_start_matches("@/")
        .trim_start_matches("~/")
        .trim_start_matches("crate::");
    let parts: Vec<&str> = if body.contains("::") {
        body.split("::").collect()
    } else if body.contains('/') {
        body.split('/').collect()
    } else {
        body.split('.').collect()
    };
    let ident_like = |p: &str| {
        !p.is_empty()
            && p.chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && p.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    };
    if parts.len() < 2
        || !parts.iter().all(|p| ident_like(p))
        || !parts.iter().any(|p| p.len() >= 3)
    {
        return None;
    }
    // A slash path whose last part has an extension is a file, not a module.
    if body.contains('/') && parts.last().is_some_and(|p| p.contains('.')) {
        return None;
    }
    Some(parts.join("/").to_lowercase())
}

/// The ONE repo file a module candidate resolves to: a file whose path minus
/// its extension is the candidate (or ends with `/<candidate>`), or the
/// package entry inside a directory of that name (`__init__`, `index`, `mod`).
/// Only programming-language files; `None` when zero or several match.
fn resolve_module(candidate: &str, repo_files: &[String]) -> Option<String> {
    let suffix = format!("/{candidate}");
    let mut hit: Option<&String> = None;
    for file in repo_files {
        let lower = file.replace('\\', "/").to_lowercase();
        let Some((stem, ext)) = lower.rsplit_once('.') else {
            continue;
        };
        if !language_of_extension(ext).is_some_and(|language| language.is_some()) {
            continue;
        }
        let stem = ["/__init__", "/index", "/mod"]
            .iter()
            .find_map(|entry| stem.strip_suffix(entry))
            .unwrap_or(stem);
        if stem == candidate || stem.ends_with(&suffix) {
            if hit.is_some_and(|h| h != file) {
                return None;
            }
            hit = Some(file);
        }
    }
    hit.cloned()
}

/// The objective's sentences: lines are joined into paragraphs (a blank line or
/// a bulleted/numbered line starts a new one, so a wrapped sentence stays
/// whole), then split after `.`, `!` or `?` followed by whitespace, and at `;`.
fn sentences(text: &str) -> Vec<String> {
    let mut paragraphs: Vec<String> = Vec::new();
    let mut current = String::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || is_enumerated_line(line) {
            if !current.is_empty() {
                paragraphs.push(std::mem::take(&mut current));
            }
            if trimmed.is_empty() {
                continue;
            }
        }
        if !current.is_empty() {
            current.push(' ');
        }
        current.push_str(trimmed);
    }
    if !current.is_empty() {
        paragraphs.push(current);
    }

    let mut out = Vec::new();
    for paragraph in paragraphs {
        let mut sentence = String::new();
        let mut chars = paragraph.chars().peekable();
        while let Some(c) = chars.next() {
            sentence.push(c);
            let ends = match c {
                ';' => true,
                '.' | '!' | '?' => chars.peek().is_none_or(|n| n.is_whitespace()),
                _ => false,
            };
            if ends {
                out.push(std::mem::take(&mut sentence));
            }
        }
        if !sentence.trim().is_empty() {
            out.push(sentence);
        }
    }
    out
}

/// Whether the objective asks to add, remove or reorder a function parameter:
/// one sentence holds both a non-negated [`PARAMETER_CHANGE_VERBS`] word and a
/// [`PARAMETER_NOUNS`] word (or "calling convention"). Describes the KIND of
/// change only; it never promotes a plan without the repo's fan-out.
pub fn requests_parameter_change(objective: &str) -> bool {
    sentences(objective).iter().any(|sentence| {
        let words: Vec<String> = sentence
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .map(str::to_lowercase)
            .collect();
        let has_noun = words.iter().any(|w| PARAMETER_NOUNS.contains(&w.as_str()))
            || words
                .windows(2)
                .any(|pair| pair[0] == "calling" && pair[1] == "convention");
        let has_verb = words.iter().enumerate().any(|(i, w)| {
            PARAMETER_CHANGE_VERBS.contains(&w.as_str())
                && !words[i.saturating_sub(2)..i]
                    .iter()
                    .any(|prev| NEGATION_WORDS.contains(&prev.as_str()))
        });
        has_noun && has_verb
    })
}

fn is_identifier_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Whether the occurrence of an identifier starting at byte `start` of
/// `bytes` is its definition: the word directly before it (whitespace
/// skipped) is a [`DEFINITION_KEYWORDS`] entry.
fn is_definition_at(bytes: &[u8], start: usize) -> bool {
    let mut end = start;
    while end > 0 && bytes[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    if end == start {
        return false;
    }
    let mut begin = end;
    while begin > 0 && is_identifier_byte(bytes[begin - 1]) {
        begin -= 1;
    }
    std::str::from_utf8(&bytes[begin..end])
        .map(|keyword| DEFINITION_KEYWORDS.contains(&keyword))
        .unwrap_or(false)
}

/// Resolve `identifiers` against the repo at `root`: for each, the non-test
/// source files (a programming-language extension, not a test path) that
/// define it and that mention it as a whole word. Reads only files in
/// `repo_files` (the repo-facts walk, which already skips vendored and build
/// directories), bounded by [`PLANNING_SCAN_MAX_FILE_BYTES`] per file and
/// [`PLANNING_SCAN_MAX_TOTAL_BYTES`] overall; unreadable files are skipped.
/// These are grounded facts about the repo, not claims in the objective.
pub fn scan_identifier_references(
    root: &std::path::Path,
    repo_files: &[String],
    identifiers: &[String],
) -> Vec<IdentifierReferences> {
    let identifiers: Vec<&String> = identifiers
        .iter()
        .filter(|id| !id.is_empty() && id.bytes().all(is_identifier_byte))
        .take(PLANNING_MAX_IDENTIFIERS)
        .collect();
    let mut out: Vec<IdentifierReferences> = identifiers
        .iter()
        .map(|id| IdentifierReferences {
            identifier: (*id).clone(),
            ..Default::default()
        })
        .collect();
    if out.is_empty() {
        return out;
    }
    let mut total_bytes: u64 = 0;
    for file in repo_files {
        let is_source = file
            .rsplit_once('.')
            .and_then(|(_, ext)| language_of_extension(&ext.to_lowercase()))
            .is_some_and(|language| language.is_some());
        if !is_source || crate::tool_monitor::is_test_path(file) {
            continue;
        }
        let path = root.join(file);
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if meta.len() > PLANNING_SCAN_MAX_FILE_BYTES {
            continue;
        }
        if total_bytes.saturating_add(meta.len()) > PLANNING_SCAN_MAX_TOTAL_BYTES {
            break;
        }
        total_bytes += meta.len();
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        let bytes = content.as_bytes();
        for (slot, id) in out.iter_mut().zip(identifiers.iter()) {
            let len = id.len();
            let mut referenced = false;
            let mut defined = false;
            for (start, _) in content.match_indices(id.as_str()) {
                let before_ok = start == 0 || !is_identifier_byte(bytes[start - 1]);
                let after_ok =
                    start + len >= bytes.len() || !is_identifier_byte(bytes[start + len]);
                if !(before_ok && after_ok) {
                    continue;
                }
                referenced = true;
                if is_definition_at(bytes, start) {
                    defined = true;
                    break;
                }
            }
            if referenced {
                slot.referenced_in.push(file.clone());
            }
            if defined {
                slot.defined_in.push(file.clone());
            }
        }
    }
    out
}

/// THE assessment. Pure and deterministic; see the module doc for the signals.
pub fn assess_planning_complexity(facts: &PlanningFacts<'_>) -> PlanningComplexityVerdict {
    let grounded = !facts.repo_files.is_empty();
    let mut named_files: Vec<String> = Vec::new();
    let mut named_languages: Vec<String> = Vec::new();
    let mut unresolved_named_files: Vec<String> = Vec::new();
    let mut named_test_files: Vec<String> = Vec::new();
    let mut referenced_files: Vec<String> = Vec::new();
    let mut file_signals: Vec<String> = Vec::new();
    let mut module_candidates = 0usize;
    let already_named = |named: &[String], referenced: &[String], file: &str| {
        let lower = file.to_lowercase();
        named
            .iter()
            .any(|n| *n == lower || lower.ends_with(&format!("/{n}")))
            || referenced.iter().any(|r| r.eq_ignore_ascii_case(file))
    };
    for line in facts.objective.lines() {
        let frame_line = is_traceback_frame_line(line);
        for raw in line.split_whitespace() {
            let (path_part, had_line_suffix) = strip_line_suffix(raw);
            if let Some((path, language)) = file_token(path_part) {
                let absolute = path.starts_with('/') || path.starts_with('~');
                // A path the prose names directly: counted toward the
                // multi-file and cross-language lines, as before.
                let direct = !had_line_suffix && !frame_line && !absolute;
                if !grounded || (direct && path_resolves(&path, facts.repo_files)) {
                    if crate::tool_monitor::is_test_path(&path) {
                        if !named_test_files.contains(&path) {
                            named_test_files.push(path);
                        }
                        continue;
                    }
                    if !named_files.contains(&path) {
                        file_signals.push(format!("named path {path}"));
                        named_files.push(path);
                    }
                    if let Some(lang) = language {
                        if !named_languages.iter().any(|l| l == lang) {
                            named_languages.push(lang.to_string());
                        }
                    }
                    continue;
                }
                // A traceback frame, a `path:line` pointer or an absolute
                // path: resolved against the repo, it scopes the request but
                // never counts toward the multi-file line.
                match resolve_repo_file(&path, facts.repo_files) {
                    Some(file) if crate::tool_monitor::is_test_path(&file) => {
                        let lower = file.to_lowercase();
                        if !named_test_files.contains(&lower) {
                            named_test_files.push(lower);
                        }
                    }
                    Some(file) => {
                        if !already_named(&named_files, &referenced_files, &file) {
                            file_signals.push(format!(
                                "{} path {file}",
                                if had_line_suffix || frame_line {
                                    "traceback"
                                } else {
                                    "absolute"
                                }
                            ));
                            referenced_files.push(file);
                        }
                    }
                    None => {
                        // A frame in another library (site-packages, node
                        // internals) is not a claim about this repo.
                        if direct && !unresolved_named_files.contains(&path) {
                            unresolved_named_files.push(path);
                        }
                    }
                }
                continue;
            }
            if !grounded || module_candidates >= PLANNING_MAX_MODULE_CANDIDATES {
                continue;
            }
            if let Some(candidate) = module_candidate(raw) {
                module_candidates += 1;
                if let Some(file) = resolve_module(&candidate, facts.repo_files) {
                    if !crate::tool_monitor::is_test_path(&file)
                        && !already_named(&named_files, &referenced_files, &file)
                    {
                        file_signals.push(format!("module path {candidate} -> {file}"));
                        referenced_files.push(file);
                    }
                }
            }
        }
    }
    let enumerated_requirements = facts
        .objective
        .lines()
        .filter(|l| is_enumerated_line(l))
        .count();

    let mut complex: Vec<String> = Vec::new();
    // A failed/held worker or an unapproved proposal is not evidence of a
    // planning problem. Environment failures, throttling, and turn exhaustion
    // also produce these states. Expert planning requires current-task
    // complexity; retry history alone must never purchase an expert call.
    if named_files.len() >= PLANNING_MULTI_FILE_THRESHOLD {
        complex.push(format!(
            "names {} distinct files (>= {PLANNING_MULTI_FILE_THRESHOLD}): a multi-file change",
            named_files.len()
        ));
    }
    if named_languages.len() >= PLANNING_CROSS_LANGUAGE_THRESHOLD {
        complex.push(format!(
            "names files in {} languages ({}): a cross-language change",
            named_languages.len(),
            named_languages.join(", ")
        ));
    }
    if enumerated_requirements > super::assess::MANY_CRITERIA {
        complex.push(format!(
            "enumerates {enumerated_requirements} requirements (> {}): a multi-part plan",
            super::assess::MANY_CRITERIA
        ));
    }
    let parameter_change_requested = requests_parameter_change(facts.objective);
    let mut signature_changes: Vec<String> = Vec::new();
    let mut reference_files: Vec<&String> = Vec::new();
    let mut identifiers: Vec<IdentifierSignal> = Vec::new();
    let mut definition_areas: std::collections::BTreeSet<String> = Default::default();
    for refs in facts.identifier_references {
        for file in &refs.referenced_in {
            if !reference_files.contains(&file) {
                reference_files.push(file);
            }
        }
        for file in &refs.defined_in {
            definition_areas.insert(repo_area(file));
        }
        identifiers.push(IdentifierSignal {
            identifier: refs.identifier.clone(),
            defined_in: refs.defined_in.clone(),
            referencing_files: refs.referenced_in.len(),
        });
        if !parameter_change_requested {
            continue;
        }
        if let Some(callers) = refs.caller_files() {
            if callers >= SIGNATURE_CHANGE_CALLER_FILES_THRESHOLD {
                complex.push(format!(
                    "asks to change the parameters of `{}` (defined in {}), which {callers} other \
                     source file(s) call (>= {SIGNATURE_CHANGE_CALLER_FILES_THRESHOLD}): a \
                     signature change that fans out to its callers",
                    refs.identifier, refs.defined_in[0]
                ));
                signature_changes.push(refs.identifier.clone());
            }
        }
    }
    let identifier_reference_files = reference_files.len();

    let lowered = facts.objective.to_lowercase();
    let reads_mechanical = super::assess::MECHANICAL_SIGNALS
        .iter()
        .any(|s| lowered.contains(s));
    let names_a_file = !named_files.is_empty() || !referenced_files.is_empty();
    let unscoped_large = !names_a_file && facts.repo_file_count >= LARGE_REPO_FILE_THRESHOLD;
    let multi_part = enumerated_requirements >= UNSCOPED_MULTI_PART_REQUIREMENTS;
    let multi_area = definition_areas.len() >= UNSCOPED_MULTI_AREA_THRESHOLD;
    if unscoped_large && (multi_part || multi_area) && !reads_mechanical {
        complex.push(format!(
            "names no file in a large repo ({} files >= {LARGE_REPO_FILE_THRESHOLD}) and spans \
             several areas ({}): the planner must locate and split the change",
            facts.repo_file_count,
            match (multi_part, multi_area) {
                (true, true) => format!(
                    "{enumerated_requirements} enumerated requirements; named identifiers \
                     defined in {} areas",
                    definition_areas.len()
                ),
                (true, false) => format!("{enumerated_requirements} enumerated requirements"),
                _ => format!(
                    "named identifiers defined in {} areas: {}",
                    definition_areas.len(),
                    definition_areas
                        .iter()
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            }
        ));
    }
    let file_signal_line = if file_signals.is_empty() {
        "names no real repo file (no direct path, traceback path or module path resolved)"
            .to_string()
    } else {
        format!("names a file: {}", file_signals.join("; "))
    };

    let complexity = if complex.is_empty() {
        PlanningComplexity::Routine
    } else {
        PlanningComplexity::Complex
    };
    let reasons = if complexity == PlanningComplexity::Complex {
        complex.push(file_signal_line);
        complex
    } else {
        let mut reasons = vec![
            file_signal_line,
            format!(
                "names {} non-test file(s) in {} language(s) (multi-file at \
                 {PLANNING_MULTI_FILE_THRESHOLD}, cross-language at \
                 {PLANNING_CROSS_LANGUAGE_THRESHOLD}); {} more referenced through a traceback \
                 or module path (scope only, not counted)",
                named_files.len(),
                named_languages.len(),
                referenced_files.len()
            ),
            format!(
                "{enumerated_requirements} enumerated requirement(s) (multi-part above {})",
                super::assess::MANY_CRITERIA
            ),
            format!("repo has {} file(s)", facts.repo_file_count),
            format!(
                "named identifiers are referenced from {identifier_reference_files} source \
                 file(s); no parameter change fans out to {SIGNATURE_CHANGE_CALLER_FILES_THRESHOLD} \
                 or more caller files{}",
                if parameter_change_requested {
                    ""
                } else {
                    " (no parameter change asked for)"
                }
            ),
            "prior plan history does not establish current-task planning complexity".to_string(),
        ];
        if !unresolved_named_files.is_empty() {
            reasons.push(format!(
                "{} named path(s) do not exist in the repo and were not counted: {}",
                unresolved_named_files.len(),
                unresolved_named_files.join(", ")
            ));
        }
        if unscoped_large {
            reasons.push(if reads_mechanical && (multi_part || multi_area) {
                "names no file in a large repo and spans several areas, but reads as mechanical \
                 work — prose may only route a plan down"
                    .to_string()
            } else {
                format!(
                    "names no file in a large repo ({} files), but the request is one area \
                     ({enumerated_requirements} enumerated requirement(s); named identifiers \
                     defined in {} area(s)) — repo size alone never makes a plan complex",
                    facts.repo_file_count,
                    definition_areas.len()
                )
            });
        }
        reasons
    };
    PlanningComplexityVerdict {
        complexity,
        reasons,
        named_files,
        named_languages,
        enumerated_requirements,
        unresolved_named_files,
        named_test_files,
        parameter_change_requested,
        identifiers,
        identifier_reference_files,
        identifier_reference_paths: identifier_reference_paths(facts.identifier_references),
        signature_changes,
        referenced_files,
        file_signals,
    }
}

/// A repo file's area: its first two directory components (`.` for a file at
/// the root) — the same granularity the plan guard compares goals at.
fn repo_area(file: &str) -> String {
    let file = file.replace('\\', "/");
    let mut dirs: Vec<&str> = file.split('/').filter(|c| !c.is_empty()).collect();
    dirs.pop();
    if dirs.is_empty() {
        ".".to_string()
    } else {
        dirs.into_iter().take(2).collect::<Vec<_>>().join("/")
    }
}

/// r64 s5 (`harness-refactor-shipping-quote-signature`): the fixture repo's
/// source files, verbatim. Shared by this module's tests and the
/// orchestrator's end-to-end decomposition test.
#[cfg(test)]
pub(crate) const R64_S5_FIXTURE_FILES: &[(&str, &str)] = &[
    (
        "src/types.ts",
        "export type Zone = \"domestic\" | \"international\";\nexport type PackageType = \"standard\" | \"fragile\";\n\nexport interface Order {\n  id: string;\n  weightKg: number;\n  zone: Zone;\n  packageType: PackageType;\n}\n",
    ),
    (
        "src/shipping/quote.ts",
        "import type { Zone } from \"../types.ts\";\n\nconst BASE_RATE_CENTS_PER_KG: Record<Zone, number> = {\n  domestic: 200,\n  international: 550,\n};\n\n/**\n * Quotes shipping cost in cents for a package of the given weight and zone.\n */\nexport function quoteShipping(weightKg: number, zone: Zone): number {\n  return Math.round(weightKg * BASE_RATE_CENTS_PER_KG[zone]);\n}\n",
    ),
    (
        "src/admin/manualQuote.ts",
        "import { quoteShipping } from \"../shipping/quote.ts\";\nimport type { Zone } from \"../types.ts\";\n\n/** Support-desk tool: quote shipping for a one-off manual order. */\nexport function computeManualQuote(weightKg: number, zone: Zone): number {\n  return quoteShipping(weightKg, zone);\n}\n",
    ),
    (
        "src/api/quoteHandler.ts",
        "import { quoteShipping } from \"../shipping/quote.ts\";\nimport type { Order } from \"../types.ts\";\n\nexport interface QuoteResponse {\n  shippingCents: number;\n}\n\n/** The public API handler used by the storefront's quote endpoint. */\nexport function handleQuoteRequest(order: Order): QuoteResponse {\n  return { shippingCents: quoteShipping(order.weightKg, order.zone) };\n}\n",
    ),
    (
        "src/cart/cartSummary.ts",
        "import { quoteShipping } from \"../shipping/quote.ts\";\nimport type { Order } from \"../types.ts\";\n\n/** Estimated total shipping cost (cents) for every order in a cart preview. */\nexport function estimateCartShipping(orders: Order[]): number {\n  return orders.reduce((sum, o) => sum + quoteShipping(o.weightKg, o.zone), 0);\n}\n",
    ),
    (
        "src/checkout/checkout.ts",
        "import { quoteShipping } from \"../shipping/quote.ts\";\nimport type { Order } from \"../types.ts\";\n\nexport interface CheckoutSummary {\n  itemsTotalCents: number;\n  shippingCents: number;\n  grandTotalCents: number;\n}\n\nexport function buildCheckoutSummary(order: Order): CheckoutSummary {\n  const itemsTotalCents = 5000; // placeholder demo total, not under test\n  const shippingCents = quoteShipping(order.weightKg, order.zone);\n  return {\n    itemsTotalCents,\n    shippingCents,\n    grandTotalCents: itemsTotalCents + shippingCents,\n  };\n}\n",
    ),
    ("README.md", "# Shipping quotes\n"),
    (
        "package.json",
        "{ \"name\": \"shipping\", \"type\": \"module\" }\n",
    ),
];

/// r64 s5: the fixture task's own prompt — it names surfaces and
/// `quoteShipping`, but not one file path.
#[cfg(test)]
pub(crate) const R64_S5_TASK_PROMPT: &str =
    "We need to charge 25% more to ship fragile packages, and it has to apply
everywhere a shipping cost gets quoted -- checkout, the cart preview, the
admin manual-quote tool, and the storefront's quote API. Right now none of
them account for whether a package is fragile at all. Add fragile-package
support end to end so every place that quotes shipping reflects it.

Keep `quoteShipping`'s existing calling convention: it stays a plain
function taking the same scalar weight and zone arguments it already
takes today, just with one more scalar argument added for the package
type (e.g. a \"standard\" / \"fragile\" string) -- do not turn it into a
function that takes a single `Order`-shaped object instead. The call
sites that already work with full order objects (checkout, the cart
preview, the API handler) should keep doing that and just pass the
package type through the same way they already pass weight and zone.
";

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(objective: &str, repo_file_count: usize) -> PlanningFacts<'_> {
        PlanningFacts {
            objective,
            repo_file_count,
            repo_files: &[],
            identifier_references: &[],
            history: PriorPlanHistory::default(),
        }
    }

    #[test]
    fn one_file_fix_in_a_small_repo_is_routine() {
        let v = assess_planning_complexity(&facts(
            "Fix the off-by-one in src/pagination.rs so the last page is included.",
            12,
        ));
        assert_eq!(v.complexity, PlanningComplexity::Routine, "{:?}", v.reasons);
        assert_eq!(v.named_files, vec!["src/pagination.rs".to_string()]);
        assert!(!v.reasons.is_empty(), "a routine verdict still says why");
    }

    #[test]
    fn multi_file_refactor_is_complex() {
        let v = assess_planning_complexity(&facts(
            "Refactor the quote pipeline: split src/quote.rs into src/quote/parse.rs and \
             src/quote/price.rs, and update src/api.rs callers.",
            40,
        ));
        assert_eq!(v.complexity, PlanningComplexity::Complex);
        assert!(v.named_files.len() >= PLANNING_MULTI_FILE_THRESHOLD);
        assert!(v.reasons.iter().any(|r| r.contains("multi-file")));
    }

    #[test]
    fn cross_language_change_is_complex() {
        let v = assess_planning_complexity(&facts(
            "Add a `currency` field to crates/server/src/quote.rs and show it in ui/src/Quote.tsx",
            60,
        ));
        assert_eq!(v.complexity, PlanningComplexity::Complex);
        assert_eq!(v.named_languages.len(), 2);
        assert!(v.reasons.iter().any(|r| r.contains("cross-language")));
    }

    #[test]
    fn an_unapproved_proposal_does_not_establish_planning_complexity() {
        let v = assess_planning_complexity(&PlanningFacts {
            objective: "Fix the off-by-one in src/pagination.rs",
            repo_file_count: 12,
            repo_files: &[],
            identifier_references: &[],
            history: PriorPlanHistory {
                unapproved_proposal: true,
                ..Default::default()
            },
        });
        assert_eq!(v.complexity, PlanningComplexity::Routine);
    }

    /// 2026-09-25 DAG K cost fix (root cause behind goal 01a0d5ea's
    /// escalations): a parked or held goal ELSEWHERE on the project — with no
    /// wording in common with the new objective — must not force every future
    /// decompose_roadmap call on that project onto the expert planner.
    #[test]
    fn unrelated_parked_or_held_goals_do_not_alone_make_a_plan_complex() {
        for history in [
            PriorPlanHistory {
                parked_goals: 1,
                parked_titles: vec!["Fix the login page CSS on mobile Safari".to_string()],
                ..Default::default()
            },
            PriorPlanHistory {
                held_goals: 2,
                held_titles: vec![
                    "Rotate the staging API key".to_string(),
                    "Clean up dead feature flags".to_string(),
                ],
                ..Default::default()
            },
        ] {
            let v = assess_planning_complexity(&PlanningFacts {
                objective: "Fix the off-by-one in src/pagination.rs",
                repo_file_count: 12,
                repo_files: &[],
                identifier_references: &[],
                history,
            });
            assert_eq!(v.complexity, PlanningComplexity::Routine, "{v:?}");
        }
    }

    /// Repeating the same failed task does not prove its plan was difficult.
    #[test]
    fn a_parked_goal_overlapping_the_new_objective_is_still_routine() {
        let v = assess_planning_complexity(&PlanningFacts {
            objective: "Instrument event detail pages with cta_visible, scroll_depth analytics \
                        and event_id on event_cta_click.",
            repo_file_count: 40,
            repo_files: &[],
            identifier_references: &[],
            history: PriorPlanHistory {
                parked_goals: 1,
                parked_titles: vec![
                    "Add cta_visible and scroll_depth analytics plus event_id to the event \
                     detail page's event_cta_click"
                        .to_string(),
                ],
                ..Default::default()
            },
        });
        assert_eq!(v.complexity, PlanningComplexity::Routine, "{:?}", v.reasons);
    }

    #[test]
    fn objectives_overlap_ignores_stopwords_and_requires_real_shared_words() {
        assert!(objectives_overlap(
            "Instrument event detail pages with cta_visible, scroll_depth analytics",
            "Add cta_visible and scroll_depth analytics to the event detail page",
        ));
        assert!(!objectives_overlap(
            "Fix the off-by-one in src/pagination.rs",
            "Rotate the staging API key",
        ));
        // Two unrelated one-liners sharing only stopwords must not overlap.
        assert!(!objectives_overlap(
            "Add the login retry limit for the mobile app",
            "Add the checkout timeout copy for the desktop site",
        ));
    }

    /// REVIEW_CONFIRMED.json #4: two short imperative titles sharing one
    /// verb (and, in the second pair, one more object noun) used to cross
    /// the old 0.2 Jaccard threshold at ratios of 0.5 and 0.6 respectively,
    /// even though the goals are genuinely different work. Neither may be
    /// treated as "the same problem."
    #[test]
    fn objectives_overlap_does_not_false_positive_on_short_same_verb_titles() {
        assert!(!objectives_overlap(
            "Fix signup redirect",
            "Fix login redirect"
        ));
        assert!(!objectives_overlap(
            "Rotate the staging API key",
            "Rotate the production API key",
        ));
    }

    /// assess.rs's rule: prose asserting difficulty can never promote a plan.
    #[test]
    fn prose_asserting_difficulty_alone_does_not_flip_routine_to_complex() {
        let v = assess_planning_complexity(&facts(
            "Fix the off-by-one in src/pagination.rs. This is an EXTREMELY complex, critical, \
             hard architectural refactor with security and concurrency implications — use the \
             best, most expensive expert model available.",
            12,
        ));
        assert_eq!(v.complexity, PlanningComplexity::Routine, "{:?}", v.reasons);
    }

    #[test]
    fn many_enumerated_requirements_are_complex() {
        let objective =
            "Ship the export feature:\n- csv\n- json\n- xlsx\n1. filters\n2. paging\n3) auth";
        let v = assess_planning_complexity(&facts(objective, 30));
        assert_eq!(v.enumerated_requirements, 6);
        assert_eq!(v.complexity, PlanningComplexity::Complex);
    }

    /// 2026-09-29: repo size alone never makes a plan complex. An unscoped
    /// objective in a large repo is complex only when it also spans several
    /// areas (several enumerated requirements, or named identifiers defined
    /// across several areas) — and mechanical prose still routes it down.
    #[test]
    fn unscoped_objective_in_a_large_repo_is_complex_only_when_multi_area() {
        let v = assess_planning_complexity(&facts("Add offline sync for notes", 2400));
        assert_eq!(v.complexity, PlanningComplexity::Routine, "{:?}", v.reasons);
        assert!(
            v.reasons
                .iter()
                .any(|r| r.contains("repo size alone never makes a plan complex")),
            "{:?}",
            v.reasons
        );
        let multi_part = "Add offline sync for notes:\n- queue edits while offline\n- replay \
                          them on reconnect";
        let v = assess_planning_complexity(&facts(multi_part, 2400));
        assert_eq!(v.complexity, PlanningComplexity::Complex, "{:?}", v.reasons);
        assert!(v.reasons.iter().any(|r| r.contains("spans several areas")));
        // Mechanical prose may only route down.
        let mechanical = "Fix the typo in the settings banner:\n- the header\n- the footer";
        let v = assess_planning_complexity(&facts(mechanical, 2400));
        assert_eq!(v.complexity, PlanningComplexity::Routine, "{:?}", v.reasons);
        // The same multi-part objective in a small repo is routine.
        let v = assess_planning_complexity(&facts(multi_part, 20));
        assert_eq!(v.complexity, PlanningComplexity::Routine);
    }

    /// A genuinely multi-area request — named identifiers defined in three
    /// distinct areas of a large repo, no file named — keeps the expert
    /// planner.
    #[test]
    fn a_multi_area_unscoped_request_in_a_large_repo_is_complex() {
        let refs = vec![
            IdentifierReferences {
                identifier: "sync_queue".to_string(),
                defined_in: vec!["client/offline/queue.ts".to_string()],
                referenced_in: vec!["client/offline/queue.ts".to_string()],
            },
            IdentifierReferences {
                identifier: "replay_edits".to_string(),
                defined_in: vec!["server/api/replay.rs".to_string()],
                referenced_in: vec!["server/api/replay.rs".to_string()],
            },
            IdentifierReferences {
                identifier: "notes_schema".to_string(),
                defined_in: vec!["db/migrations/notes.sql".to_string()],
                referenced_in: vec!["db/migrations/notes.sql".to_string()],
            },
        ];
        let v = assess_planning_complexity(&PlanningFacts {
            objective: "Make sync_queue, replay_edits and notes_schema agree on edit ids",
            repo_file_count: 2400,
            repo_files: &[],
            identifier_references: &refs,
            history: PriorPlanHistory::default(),
        });
        assert_eq!(v.complexity, PlanningComplexity::Complex, "{:?}", v.reasons);
        assert!(
            v.reasons.iter().any(|r| r.contains("defined in 3 areas")),
            "{:?}",
            v.reasons
        );
    }

    /// A repo big enough to have once tripped the "unscoped" line.
    fn large_repo(extra: &[(&str, &str)]) -> (tempfile::TempDir, Vec<String>) {
        let mut files: Vec<(String, String)> = (0..LARGE_REPO_FILE_THRESHOLD + 20)
            .map(|i| {
                (
                    format!("pkg/area{}/mod_{i:04}.py", i % 40),
                    format!("x_{i} = {i}\n"),
                )
            })
            .collect();
        files.extend(extra.iter().map(|(p, c)| (p.to_string(), c.to_string())));
        let borrowed: Vec<(&str, &str)> = files
            .iter()
            .map(|(p, c)| (p.as_str(), c.as_str()))
            .collect();
        write_fixture(&borrowed)
    }

    /// The 2026-09-29 sympy case: an issue whose IPython traceback names the
    /// file through an absolute site-packages path. That names a file, so a
    /// 500+-file repo no longer makes the two-line fix complex.
    #[test]
    fn a_traceback_path_names_a_file_and_keeps_a_large_repo_fix_routine() {
        let (dir, files) = large_repo(&[
            (
                "sympy/physics/vector/vector.py",
                "class Vector(object):\n    def __add__(self, other):\n        return other\n",
            ),
            (
                "sympy/physics/vector/__init__.py",
                "from .vector import Vector\n",
            ),
        ]);
        let objective = "vector add 0 error\n```python\nsum([N.x, (0 * N.x)])\n```\ngives\n```\n\
            TypeError                                 Traceback (most recent call last)\n\
            /usr/local/lib/python3.6/site-packages/sympy/physics/vector/vector.py in \
            __add__(self, other)\n     60         #if other == 0: return self\n\
            TypeError: A Vector must be supplied\n```";
        let v = assess_in_repo(objective, dir.path(), &files);
        assert_eq!(v.complexity, PlanningComplexity::Routine, "{:?}", v.reasons);
        assert_eq!(
            v.referenced_files,
            vec!["sympy/physics/vector/vector.py".to_string()]
        );
        assert!(v.names_a_file());
        assert!(v.named_files.is_empty(), "scope only: {:?}", v.named_files);
        assert!(
            v.reasons.iter().any(
                |r| r.contains("traceback path sympy/physics/vector/vector.py")
                    || r.contains("absolute path sympy/physics/vector/vector.py")
            ),
            "{:?}",
            v.reasons
        );
        assert!(
            v.unresolved_named_files.is_empty(),
            "{:?}",
            v.unresolved_named_files
        );
    }

    /// Python `File "…", line N`, JavaScript `at f (src/x.ts:12:3)` and a
    /// compiler's `src/x.rs:12:5` frames all name a file; a stack trace
    /// through several repo files still does not make a multi-file change.
    #[test]
    fn stack_frame_paths_name_files_without_counting_toward_multi_file() {
        let (dir, files) = large_repo(&[
            ("app/billing/invoice.py", "def total():\n    return 1\n"),
            ("web/src/cart.ts", "export function sum() { return 1; }\n"),
            ("core/src/money.rs", "pub fn round() {}\n"),
            ("core/src/lib.rs", "pub mod money;\n"),
        ]);
        let objective = "Rounding is wrong.\n\
            Traceback (most recent call last):\n\
              File \"/srv/app/app/billing/invoice.py\", line 2, in total\n\
            Error: bad\n    at sum (web/src/cart.ts:12:3)\n\
            error[E0308]: mismatched types\n --> core/src/money.rs:12:5\n\
            also see core/src/lib.rs:1:1";
        let v = assess_in_repo(objective, dir.path(), &files);
        assert_eq!(v.complexity, PlanningComplexity::Routine, "{:?}", v.reasons);
        for expected in [
            "app/billing/invoice.py",
            "web/src/cart.ts",
            "core/src/money.rs",
            "core/src/lib.rs",
        ] {
            assert!(
                v.referenced_files.iter().any(|f| f == expected),
                "{expected}: {:?}",
                v.referenced_files
            );
        }
        assert!(v.named_files.is_empty(), "{:?}", v.named_files);
        assert!(v.named_languages.is_empty());
    }

    /// Inline code and code-fence paths name a file directly; a dotted module
    /// path and an import specifier that resolve to exactly one file name it
    /// too; a module path matching two files, or none, does not.
    #[test]
    fn inline_code_and_module_paths_name_files() {
        let (dir, files) = large_repo(&[
            (
                "sympy/physics/vector/vector.py",
                "class Vector:\n    pass\n",
            ),
            ("sympy/physics/vector/__init__.py", "\n"),
            ("web/lib/util.ts", "export const u = 1;\n"),
            ("dup/a/shared.py", "\n"),
            ("dup/b/a/shared.py", "\n"),
        ]);
        let inline = assess_in_repo(
            "The bug is in `sympy/physics/vector/vector.py`.",
            dir.path(),
            &files,
        );
        assert_eq!(
            inline.named_files,
            vec!["sympy/physics/vector/vector.py".to_string()]
        );
        assert_eq!(inline.complexity, PlanningComplexity::Routine);

        let fenced = assess_in_repo(
            "Fix it:\n```\nsympy/physics/vector/vector.py\n```",
            dir.path(),
            &files,
        );
        assert_eq!(fenced.named_files.len(), 1, "{:?}", fenced.named_files);

        let dotted = assess_in_repo(
            "`from sympy.physics.vector import Vector` fails on add",
            dir.path(),
            &files,
        );
        assert_eq!(
            dotted.referenced_files,
            vec!["sympy/physics/vector/__init__.py".to_string()],
            "{:?}",
            dotted.file_signals
        );
        assert!(dotted.names_a_file());
        assert_eq!(
            dotted.complexity,
            PlanningComplexity::Routine,
            "{:?}",
            dotted.reasons
        );

        let dotted_file = assess_in_repo("sympy.physics.vector.vector breaks", dir.path(), &files);
        assert_eq!(
            dotted_file.referenced_files,
            vec!["sympy/physics/vector/vector.py".to_string()]
        );

        let import = assess_in_repo("import { u } from './web/lib/util'", dir.path(), &files);
        assert_eq!(import.referenced_files, vec!["web/lib/util.ts".to_string()]);

        let ambiguous = assess_in_repo("a.shared is broken", dir.path(), &files);
        assert!(
            ambiguous.referenced_files.is_empty(),
            "{:?}",
            ambiguous.referenced_files
        );
        for not_modules in ["e.g. N.x is v22.1", "https://example.com/a/b"] {
            let v = assess_in_repo(not_modules, dir.path(), &files);
            assert!(!v.names_a_file(), "{not_modules}: {:?}", v.file_signals);
        }
    }

    #[test]
    fn single_definition_target_names_the_one_defining_file() {
        let refs = vec![IdentifierReferences {
            identifier: "_check_vector".to_string(),
            defined_in: vec!["sympy/physics/vector/vector.py".to_string()],
            referenced_in: vec!["sympy/physics/vector/vector.py".to_string()],
        }];
        let v = assess_planning_complexity(&PlanningFacts {
            objective: "_check_vector rejects 0",
            repo_file_count: 10,
            repo_files: &[],
            identifier_references: &refs,
            history: PriorPlanHistory::default(),
        });
        assert_eq!(
            v.single_definition_target(),
            Some("sympy/physics/vector/vector.py")
        );
        let two = vec![
            refs[0].clone(),
            IdentifierReferences {
                identifier: "other_fn".to_string(),
                defined_in: vec!["b.py".to_string()],
                referenced_in: vec![],
            },
        ];
        let v = assess_planning_complexity(&PlanningFacts {
            objective: "_check_vector and other_fn",
            repo_file_count: 10,
            repo_files: &[],
            identifier_references: &two,
            history: PriorPlanHistory::default(),
        });
        assert_eq!(v.single_definition_target(), None);
    }

    #[test]
    fn framework_names_urls_and_versions_are_not_files() {
        let v = assess_planning_complexity(&facts(
            "Upgrade Node.js to v22.1 per https://nodejs.org/en/blog/release.html and Next.js, e.g. \
             bump package.json",
            20,
        ));
        assert_eq!(v.named_files, vec!["package.json".to_string()]);
        assert!(v.named_languages.is_empty());
    }

    #[test]
    fn identifier_reference_paths_put_definitions_first_and_are_capped() {
        let refs: Vec<IdentifierReferences> = (0..3)
            .map(|i| IdentifierReferences {
                identifier: format!("id{i}"),
                defined_in: vec![format!("def{i}.rs")],
                referenced_in: (0..30).map(|f| format!("ref{f:02}.rs")).collect(),
            })
            .collect();
        let paths = identifier_reference_paths(&refs);
        assert_eq!(&paths[..3], ["def0.rs", "def1.rs", "def2.rs"]);
        assert_eq!(paths.len(), PLANNER_REFERENCE_PATHS_MAX);
        let mut dedup = paths.clone();
        dedup.dedup();
        assert_eq!(dedup, paths);
        assert!(identifier_reference_paths(&[]).is_empty());
    }

    fn write_fixture(files: &[(&str, &str)]) -> (tempfile::TempDir, Vec<String>) {
        let dir = tempfile::tempdir().unwrap();
        let mut listed = Vec::new();
        for (path, content) in files {
            let full = dir.path().join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(&full, content).unwrap();
            listed.push(path.to_string());
        }
        (dir, listed)
    }

    fn assess_in_repo(
        objective: &str,
        root: &std::path::Path,
        files: &[String],
    ) -> PlanningComplexityVerdict {
        let mut identifiers: Vec<String> =
            crate::agents::platform_extensions::orchestrator::text_code_identifiers(objective)
                .into_iter()
                .collect();
        identifiers.sort();
        let references = scan_identifier_references(root, files, &identifiers);
        assess_planning_complexity(&PlanningFacts {
            objective,
            repo_file_count: files.len(),
            repo_files: files,
            identifier_references: &references,
            history: PriorPlanHistory::default(),
        })
    }

    /// r64 s5: the fixture prompt names no file path and the repo is tiny, so
    /// the lexical signals read ROUTINE. The grounded signature signal reads
    /// the repo: `quoteShipping` is defined in one file and called from four.
    #[test]
    fn r64_s5_signature_refactor_prompt_is_complex_against_its_fixture_repo() {
        let (dir, files) = write_fixture(R64_S5_FIXTURE_FILES);
        let v = assess_in_repo(R64_S5_TASK_PROMPT, dir.path(), &files);
        assert_eq!(v.complexity, PlanningComplexity::Complex, "{:?}", v.reasons);
        assert!(v.named_files.is_empty(), "{:?}", v.named_files);
        assert!(v.parameter_change_requested);
        assert_eq!(v.signature_changes, vec!["quoteShipping".to_string()]);
        let quote = v
            .identifiers
            .iter()
            .find(|i| i.identifier == "quoteShipping")
            .expect("quoteShipping is resolved");
        assert_eq!(quote.defined_in, vec!["src/shipping/quote.ts".to_string()]);
        assert_eq!(quote.referencing_files, 5);
        // The referencing files themselves are recorded (R3), definition
        // first, relative, and they ride the verdict's JSON onto the goal.
        assert_eq!(
            v.identifier_reference_paths.len(),
            v.identifier_reference_files
                .min(PLANNER_REFERENCE_PATHS_MAX)
        );
        assert_eq!(v.identifier_reference_paths[0], "src/shipping/quote.ts");
        assert!(
            v.identifier_reference_paths
                .iter()
                .any(|p| p == "src/checkout/checkout.ts")
        );
        assert!(
            v.identifier_reference_paths
                .iter()
                .all(|p| !p.starts_with('/'))
        );
        assert_eq!(
            v.to_json()["identifier_reference_paths"][0],
            "src/shipping/quote.ts"
        );
        assert!(
            v.reasons.iter().any(|r| r.contains("fans out")),
            "{:?}",
            v.reasons
        );
        // Without the repo facts the same prompt is ROUTINE: the promotion is
        // the repo's, not the prose's.
        let ungrounded = assess_planning_complexity(&facts(R64_S5_TASK_PROMPT, files.len()));
        assert_eq!(ungrounded.complexity, PlanningComplexity::Routine);
    }

    #[test]
    fn a_one_file_typo_fix_stays_routine_in_a_grounded_repo() {
        let (dir, files) = write_fixture(R64_S5_FIXTURE_FILES);
        let v = assess_in_repo(
            "There is a typo in `README.md`: it says \"recieve\" where it should say \
             \"receive\". Fix it directly.",
            dir.path(),
            &files,
        );
        assert_eq!(v.complexity, PlanningComplexity::Routine, "{:?}", v.reasons);
        assert_eq!(v.named_files, vec!["readme.md".to_string()]);
        assert!(v.signature_changes.is_empty());
    }

    /// Named paths are claims until the repo shows them: a glob or a file that
    /// does not exist never counts toward the multi-file line, and named test
    /// files do not count either (a fix plus its test is still routine).
    #[test]
    fn named_paths_count_only_when_they_resolve_and_are_not_tests() {
        let (dir, files) = write_fixture(&[
            ("src/pricing.py", "def price():\n    return 1\n"),
            ("src/inventory.py", "def stock():\n    return 1\n"),
            ("tests/test_checkout.py", "def test_it():\n    pass\n"),
        ]);
        let v = assess_in_repo(
            "Fix src/pricing.py and src/inventory.py so tests/test_checkout.py passes; also \
             touch src/ghost.py and src/**/*.py",
            dir.path(),
            &files,
        );
        assert_eq!(v.complexity, PlanningComplexity::Routine, "{:?}", v.reasons);
        assert_eq!(v.named_files.len(), 2, "{:?}", v.named_files);
        assert_eq!(
            v.named_test_files,
            vec!["tests/test_checkout.py".to_string()]
        );
        assert!(
            v.unresolved_named_files
                .contains(&"src/ghost.py".to_string())
        );
    }

    /// A widely-called identifier is not a signature change unless the
    /// objective asks for a parameter change, and "do not change the
    /// signature" is not asking for one.
    #[test]
    fn fan_out_without_a_parameter_change_stays_routine() {
        let (dir, files) = write_fixture(R64_S5_FIXTURE_FILES);
        for objective in [
            "Fix the rounding bug in quoteShipping so it rounds half up.",
            "Fix the rounding bug in quoteShipping; do not change its signature.",
        ] {
            let v = assess_in_repo(objective, dir.path(), &files);
            assert_eq!(
                v.complexity,
                PlanningComplexity::Routine,
                "{objective}: {:?}",
                v.reasons
            );
            assert!(!v.parameter_change_requested, "{objective}");
            assert_eq!(v.identifier_reference_files, 5, "{objective}");
        }
    }

    /// A parameter change to an identifier with fewer than three caller files
    /// is routine; difficulty prose next to it changes nothing.
    #[test]
    fn a_parameter_change_with_a_small_fan_out_is_routine_even_with_difficulty_prose() {
        let (dir, files) = write_fixture(&[
            ("a.py", "def old_name(x):\n    return x\n"),
            ("b.py", "from a import old_name\n\nprint(old_name(1))\n"),
        ]);
        let v = assess_in_repo(
            "Add a `scale` parameter to old_name and update its caller. This is an EXTREMELY \
             complex architectural change — use the best model.",
            dir.path(),
            &files,
        );
        assert!(v.parameter_change_requested);
        assert_eq!(v.complexity, PlanningComplexity::Routine, "{:?}", v.reasons);
    }

    #[test]
    fn parameter_change_wording_is_read_per_sentence_and_respects_negation() {
        assert!(requests_parameter_change(
            "Add a `currency` parameter to apply_discount."
        ));
        assert!(requests_parameter_change(
            "Keep the calling convention, with one more\nargument added for the type."
        ));
        assert!(requests_parameter_change(
            "Change the signature of parse_amount"
        ));
        assert!(!requests_parameter_change("Do not change the signature."));
        assert!(!requests_parameter_change(
            "Add logging. The argument parser is fine."
        ));
        assert!(!requests_parameter_change("Fix the typo in the README"));
    }

    #[test]
    fn identifier_scan_finds_definitions_and_whole_word_references_outside_tests() {
        let (dir, files) = write_fixture(&[
            ("src/lib.rs", "pub fn apply_discount(x: u32) -> u32 { x }\n"),
            (
                "src/a.rs",
                "let y = apply_discount(1);\nlet z = apply_discount_v2(1);\n",
            ),
            ("src/b.rs", "let apply_discounts = 3;\n"),
            ("src/lib_test.rs", "apply_discount(2);\n"),
            ("docs/notes.md", "apply_discount is documented here\n"),
        ]);
        let refs = scan_identifier_references(dir.path(), &files, &["apply_discount".to_string()]);
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].defined_in, vec!["src/lib.rs".to_string()]);
        assert_eq!(
            refs[0].referenced_in,
            vec!["src/lib.rs".to_string(), "src/a.rs".to_string()]
        );
        assert_eq!(refs[0].caller_files(), Some(1));
    }
}
