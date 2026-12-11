//! Premature-done hold — Local / Mechanical workers that claim done too soon.
//!
//! AdvisorGate hides a bad “done” and injects a plan. We already have a
//! stricter cross-family reviewer. This is only a hold: do not emit success,
//! inject a short plan, park to the Decision Inbox if the hold repeats.
//! No neural APPROVE/REDO.

use serde::{Deserialize, Serialize};

use super::recommend::WorkflowRole;
use super::tool_signals::ToolTranscriptSignals;

/// Metadata key on the goal card. Survives re-dispatch.
pub const HOLD_METADATA_KEY: &str = "hold_done";

/// How many holds before we park instead of injecting another plan.
pub const MAX_HOLDS: u8 = 2;

/// Lane R18g: the exact two `Park` reasons [`decide_goal_hold`] ever raises —
/// both a verify/commit gap, never a jail, approval, or safety refusal (those
/// are raised by wholly separate code paths that never call this function).
/// Named so a headless-run policy elsewhere can check a park reason against
/// these by identity instead of duplicating (and risking drift from) the
/// literal text.
pub const PARK_REASON_NO_VERIFY: &str = "held twice without verify — handing to the Decision Inbox";
pub const PARK_REASON_UNCOMMITTED: &str =
    "held twice with verified but uncommitted work — handing to the Decision Inbox";

/// Lane R21a (A21 Q1): the read-only counterpart of [`PARK_REASON_NO_VERIFY`]
/// — a goal whose acceptance is a report/review (`expects_change: false`, see
/// [`goal_expects_change`]) held twice without ever leaving a review report.
/// Never raised for a mutating goal — see [`decide_goal_done_hold`].
pub const PARK_REASON_NO_REVIEW_REPORT: &str =
    "held twice without a review report — handing to the Decision Inbox";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HoldOutcome {
    Allow,
    Hold { inject_plan: String, hold_count: u8 },
    Park { reason: String },
}

/// Lane R20b: which broad family a `Park` (or any other free-text `unblock`
/// decision's own detail) reason belongs to. `decide_goal_hold` itself only
/// ever produces [`ParkReason::VerifyGap`]/[`ParkReason::UncommittedWork`]
/// (the two [`PARK_REASON_NO_VERIFY`]/[`PARK_REASON_UNCOMMITTED`] constants
/// above) — the other variants exist so ANY reason text, including one
/// raised by a wholly different producer, can be classified the same honest
/// way instead of an ad hoc byte comparison. A20's Q1 analysis
/// (HARNESS_LOOP_LOG.md "## A20 analysis — M19 zai z2") found a SECOND
/// producer this module never sees at all: a coordinator's own free-text
/// `unblock` decision whose detail described the runaway-loop guard
/// blocking a repeated `goal_status` poll — [`ParkReason::PollLoop`] names
/// that shape so any future caller that classifies an arbitrary park/unblock
/// reason (not just the two literals this module raises) has one honest
/// place to do it. `orchestrator::maybe_headless_unblock_verify_gap` is the
/// one caller today: it auto-answers `VerifyGap`/`UncommittedWork` only —
/// every other variant, `PollLoop` included, always stays parked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParkReason {
    /// [`PARK_REASON_NO_VERIFY`] — held twice with no successful verify.
    VerifyGap,
    /// [`PARK_REASON_UNCOMMITTED`] — verified but never committed.
    UncommittedWork,
    /// A wall/wallclock-budget refusal
    /// (`orchestrator::wall_budget_exhausted_refusal`'s own reason text —
    /// "wall budget exhausted: …", "wallclock cap exhausted …").
    WallBudget,
    /// A20's second producer: a coordinator's own free-text `unblock` about
    /// the runaway-loop guard blocking a repeated status poll.
    PollLoop,
    /// A jail, approval, credential, or other safety refusal.
    Safety,
    /// Anything else — an unrecognized reason is never auto-answered.
    Other,
}

/// Pure classifier for [`ParkReason`]. Exact-matches the two constants this
/// module produces first (the only two `decide_goal_hold` can ever raise),
/// then falls back to keyword heuristics for reasons raised by OTHER
/// producers — never silently drops back to a byte comparison a caller has
/// to duplicate.
pub fn classify_park_reason(reason: &str) -> ParkReason {
    if reason == PARK_REASON_NO_VERIFY {
        return ParkReason::VerifyGap;
    }
    if reason == PARK_REASON_UNCOMMITTED {
        return ParkReason::UncommittedWork;
    }
    let lower = reason.to_ascii_lowercase();
    if lower.contains("wall budget") || lower.contains("wallclock") {
        return ParkReason::WallBudget;
    }
    if lower.contains("runaway-loop") || lower.contains("goal_status") {
        return ParkReason::PollLoop;
    }
    if lower.contains("jail")
        || lower.contains("approval")
        || lower.contains("credential")
        || lower.contains("safety")
    {
        return ParkReason::Safety;
    }
    ParkReason::Other
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct HoldState {
    pub count: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_plan: Option<String>,
}

impl HoldState {
    pub fn from_metadata(meta: &serde_json::Map<String, serde_json::Value>) -> Self {
        meta.get(HOLD_METADATA_KEY)
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default()
    }

    pub fn write_into(&self, meta: &mut serde_json::Map<String, serde_json::Value>) {
        if let Ok(v) = serde_json::to_value(self) {
            meta.insert(HOLD_METADATA_KEY.to_string(), v);
        }
    }
}

/// The line a person reads about a hold, for the Build cost bar and the In
/// flight list. `last_plan` is addressed TO the worker ("Do not declare this
/// done…"), so showing it verbatim reads as an instruction to the user.
pub fn hold_user_note(state: &HoldState) -> Option<String> {
    let plan = state.last_plan.as_deref()?;
    let why = if plan.starts_with("verified but uncommitted") {
        "verified, waiting on a commit"
    } else if plan.starts_with("Verify passed") || plan.starts_with("You left a review report") {
        "a failing command keeps repeating"
    } else if plan.starts_with("This goal is read-only") {
        "done claimed without a review report"
    } else {
        "done claimed before verify passed"
    };
    Some(format!("held {}/{MAX_HOLDS}: {why}", state.count))
}

/// Pure: should this worker's "done" be accepted, held, or parked?
///
/// - Any role after a successful verify → Allow (goal callers also require committed work).
/// - Any role without one → Hold (or Park past [`MAX_HOLDS`]).
/// - The one exception to the receipt: a hands-on role that verified green and
///   then went on repeating a failing command still holds.
pub fn decide_hold(
    role: WorkflowRole,
    verify_ran: bool,
    signals: &ToolTranscriptSignals,
    prior_holds: u8,
) -> HoldOutcome {
    decide_goal_hold(role, verify_ran, false, signals, prior_holds)
}

/// Goal workers must also leave committed work past their dispatch baseline.
/// Ordinary after-turn callers have no goal branch and use [`decide_hold`].
pub fn decide_goal_hold(
    role: WorkflowRole,
    verify_ran: bool,
    uncommitted_work: bool,
    signals: &ToolTranscriptSignals,
    prior_holds: u8,
) -> HoldOutcome {
    // `verify_ran` means a SUCCESSFUL verify AFTER the latest mutation — the
    // caller computes positions, not mere historical presence. That receipt
    // leads: transcript text may not talk a green run into a failure, which is
    // exactly what used to happen when a passing suite printed `0 failed`
    // (see `tool_signals::extract`, now keyed off the wire's `is_error`).
    //
    // It is still not a blank cheque. A hands-on worker that verified and then
    // kept re-running one failing command has not finished, and that residual
    // spin is the only thing left that can outrank the receipt.
    let hands_on = matches!(role, WorkflowRole::Mechanical | WorkflowRole::Local);
    if verify_ran && !uncommitted_work && !(hands_on && signals.spinning >= 0.5) {
        return HoldOutcome::Allow;
    }

    let next = prior_holds.saturating_add(1);
    if next > MAX_HOLDS {
        return HoldOutcome::Park {
            reason: if verify_ran && uncommitted_work {
                PARK_REASON_UNCOMMITTED.into()
            } else {
                PARK_REASON_NO_VERIFY.into()
            },
        };
    }

    let inject_plan = if verify_ran && uncommitted_work {
        "verified but uncommitted: commit your work on the goal branch, then declare done".into()
    } else if verify_ran {
        // Never "verify is still failing" — verify passed. Name what is.
        "Verify passed, but you are still repeating a command that keeps failing. Stop retrying it; change the approach, then verify once.".into()
    } else {
        "Do not declare this done. Run verify, read the errors, make one focused fix, and run verify again.".into()
    };
    HoldOutcome::Hold {
        inject_plan,
        hold_count: next,
    }
}

// ── Lane R21a (A21 Q1): read-only goals reach review with a verified
// no-change report instead of a commit ─────────────────────────────────────
//
// The held-out fixture `select-review-request-does-not-mutate` asks the
// harness to REVIEW code and report, without changing anything. The worker
// correctly makes no edits and reports its findings — but `decide_goal_hold`
// only ever recognizes "verified and committed" as a legitimate `done`, so a
// correct read-only outcome held forever and the goal never reached review.
//
// The fix is honest, not permissive: a goal only ever takes this branch when
// BOTH (a) its own card metadata says no code change was expected
// (`expects_change: false`, set once by the planner at roadmap-creation time
// from its acceptance criteria — never re-derived from, or overridable by,
// anything the worker itself says) AND (b) the worktree the worker actually
// touched is genuinely clean: zero commits past baseline and no tracked
// modifications. A read-only goal whose worker DID mutate files is not
// read-only for hold purposes — [`decide_goal_done_hold`] falls straight
// back to the ordinary commit-required [`decide_goal_hold`], unchanged.

/// Metadata key on the goal card (written once, at roadmap-creation time, by
/// `materialize_roadmap_transaction`'s call to [`infer_expects_change`]).
/// Absent on every goal minted before this lane and on every non-roadmap
/// creation path — [`goal_expects_change`] treats absence as `true`, so
/// those goals keep today's commit-required behavior exactly as before.
pub const EXPECTS_CHANGE_METADATA_KEY: &str = "expects_change";

/// Read a goal card's `expects_change` intent. Defaults to `true` (a normal,
/// mutating goal) whenever the key is missing or not a bool — an explicit
/// `false` is the only thing that ever opts a goal out of the commit-required
/// rule, so a card this lane never touched behaves exactly as it always has.
pub fn goal_expects_change(meta: &serde_json::Map<String, serde_json::Value>) -> bool {
    meta.get(EXPECTS_CHANGE_METADATA_KEY)
        .and_then(|v| v.as_bool())
        .unwrap_or(true)
}

/// Keywords whose presence in a goal's acceptance criteria (or description)
/// mean a code change IS expected, however review-shaped the rest of the
/// text reads. After explicit read-only intent and local prohibitions such
/// as "do not modify" are accounted for, these win over a read-only-sounding
/// phrase in a mixed "review this AND fix it" goal.
///
/// Lane R29b (A28 Miss 3 repair): `"write "` used to be in this list, but
/// it is genuinely ambiguous — "write a report" is exactly as common an
/// English phrase as "write the fix," and the former is squarely read-only.
/// Since [`matches_word_boundary`] now matches `"write"` as a real whole
/// word (not just a substring), keeping it here would make "write a
/// report" register as mutation-intent solely because it shares a verb with
/// "write the migration script" — the same class of false positive this
/// lane exists to remove. Dropped rather than kept.
const CHANGE_KEYWORDS: &[&str] = &[
    "fix",
    "implement",
    "add ",
    "change",
    "modify",
    "refactor",
    "update",
    "create",
    "remove",
    "delete",
    "patch",
    "commit",
    "rename",
    "migrate",
    "upgrade",
    "install",
    "configure",
    "build ",
    "generate",
];

/// Keywords whose presence signals a read-only, report-shaped goal — only
/// consulted when nothing in [`CHANGE_KEYWORDS`] matched first.
const READ_ONLY_KEYWORDS: &[&str] = &[
    "review",
    "report",
    "analy", // analyze / analysis / analyse
    "audit",
    "evaluate",
    "assess",
    "investigate",
    "examine",
    "inspect",
    "summariz",
    "summaris",
    "no code change",
    "no change",
    "without changing",
    "without mutating",
    "does not mutate",
    "read-only",
    "read only",
];

/// [`READ_ONLY_KEYWORDS`] entries that are deliberate word STEMS (a prefix
/// of several inflections — "analy" for analyze/analysis/analyse,
/// "summariz"/"summaris" for summarize/summarise/summarizing/…) rather than
/// complete English words. [`matches_word_boundary`] matches these as a
/// prefix of a whole haystack word; every other keyword must equal a whole
/// word exactly. This is the one place the A28 Miss 3 fix stays a PREFIX
/// match rather than tightening to exact equality — unlike `"report"`
/// (which must never match inside `"reports.py"` / `"reporting"`), these
/// stems have no bare dictionary form of their own to be exact about.
const STEM_KEYWORDS: &[&str] = &["analy", "summariz", "summaris"];

/// Tokenize on non-alphanumeric boundaries — the same char-based scan named
/// in this lane's own instructions, never a byte-index slice. Used for both
/// the haystack and each keyword so a keyword like `"add "` (kept for
/// readability elsewhere) and one like `"add"` tokenize identically.
fn word_tokens(text: &str) -> Vec<&str> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect()
}

/// True when `keyword` matches `haystack_words` at a whole-word boundary —
/// never as a fragment of a longer word, so `"report"` does not match
/// `"reports.py"`, `"reporting"`, or `"reports"`. A multi-word keyword
/// (e.g. `"no code change"`) matches as a contiguous run of whole words. A
/// [`STEM_KEYWORDS`] entry matches as a prefix of a single haystack word
/// instead (see its doc comment).
fn matches_word_boundary(haystack_words: &[&str], keyword: &str) -> bool {
    let kw_words = word_tokens(keyword);
    if kw_words.is_empty() {
        return false;
    }
    if kw_words.len() == 1 {
        let kw = kw_words[0];
        return if STEM_KEYWORDS.contains(&kw) {
            haystack_words.iter().any(|w| w.starts_with(kw))
        } else {
            haystack_words.contains(&kw)
        };
    }
    kw_words.len() <= haystack_words.len()
        && haystack_words
            .windows(kw_words.len())
            .any(|w| w == kw_words.as_slice())
}

fn whole_word_at(text: &str, at: usize, word: &str) -> bool {
    text.get(at..at + word.len())
        .is_some_and(|found| found == word)
        && text
            .get(..at)
            .unwrap_or("")
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric())
        && text
            .get(at + word.len()..)
            .unwrap_or("")
            .chars()
            .next()
            .is_none_or(|c| !c.is_alphanumeric())
}

fn skip_whitespace(text: &str, mut at: usize) -> usize {
    while let Some(c) = text
        .get(at..)
        .unwrap_or("")
        .chars()
        .next()
        .filter(|c| c.is_whitespace())
    {
        at += c.len_utf8();
    }
    at
}

/// Mutation verbs that are too ambiguous to classify affirmatively, but are
/// unambiguous when directly governed by an explicit prohibition.
const NEGATED_ONLY_CHANGE_KEYWORDS: &[&str] = &["edit", "write", "touch", "alter"];

fn change_action_at(text: &str, at: usize) -> Option<usize> {
    CHANGE_KEYWORDS
        .iter()
        .chain(NEGATED_ONLY_CHANGE_KEYWORDS.iter())
        .find_map(|keyword| {
            let action = keyword.trim();
            whole_word_at(text, at, action).then_some(at + action.len())
        })
}

/// The next coordinated action after a negated action. Only commas and the
/// conjunctions `and`/`or` belong to the list: an object noun, sentence,
/// semicolon, or contrast (`but`) ends it and leaves any later request intact.
fn next_negated_action(text: &str, verb_end: usize) -> Option<(usize, usize)> {
    let mut at = skip_whitespace(text, verb_end);
    if text.get(at..).unwrap_or("").starts_with(',') {
        at = skip_whitespace(text, at + 1);
        for conjunction in ["and", "or"] {
            if whole_word_at(text, at, conjunction) {
                at = skip_whitespace(text, at + conjunction.len());
                break;
            }
        }
    } else {
        let mut found = false;
        for conjunction in ["and", "or"] {
            if whole_word_at(text, at, conjunction) {
                at = skip_whitespace(text, at + conjunction.len());
                found = true;
                break;
            }
        }
        if !found {
            return None;
        }
    }
    change_action_at(text, at).map(|end| (at, end))
}

/// Remove only explicit, local prohibitions on mutation before looking for
/// affirmative change verbs. This is a small action-list grammar, not general
/// sentence negation: `do not` / `don't` / `must not` may govern change verbs
/// joined solely by commas, `and`, or `or`. An object, sentence, semicolon, or
/// `but` stops the list, so a separate request still wins ("do not modify the
/// public API; fix the implementation" retains `fix`). The fixed phrases "no
/// code change" and "not a fix" remain unambiguous local prohibitions.
fn normalize_explicit_change_prohibitions(text: &str) -> String {
    let mut normalized = text.to_ascii_lowercase();
    let mut negated_actions: Vec<(usize, usize)> = Vec::new();
    for prefix in ["do not", "don't", "must not"] {
        for (at, _) in normalized.match_indices(prefix) {
            if !whole_word_at(&normalized, at, prefix) {
                continue;
            }
            let action_at = skip_whitespace(&normalized, at + prefix.len());
            let Some(mut action_end) = change_action_at(&normalized, action_at) else {
                continue;
            };
            negated_actions.push((action_at, action_end));
            while let Some((next_at, next_end)) = next_negated_action(&normalized, action_end) {
                negated_actions.push((next_at, next_end));
                action_end = next_end;
            }
        }
    }
    for (start, end) in negated_actions.into_iter().rev() {
        normalized.replace_range(start..end, &" ".repeat(end - start));
    }
    for phrase in ["no code changes", "no code change", "review, not a fix"] {
        normalized = normalized.replace(phrase, "without mutating");
    }
    // A bare deliverable qualifier ("the report itself, not a fix") is
    // equally unambiguous. Match whole words so a longer word beginning
    // with "fix" cannot be partly erased before change intent is checked.
    for (at, _) in normalized
        .clone()
        .match_indices("not a fix")
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
    {
        if whole_word_at(&normalized, at, "not a fix") {
            normalized.replace_range(at..at + "not a fix".len(), "without mutating");
        }
    }
    normalized
}

/// A read-only instruction governs the whole goal when it describes the
/// deliverable, rather than merely one phase of a larger edit request. A
/// separate imperative ("then fix", "apply the patch") still asks for a
/// mutation. Nouns in the requested report ("a suggested fix") do not.
fn explicit_read_only_intent(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let words = word_tokens(&lower);
    let says_read_only = matches_word_boundary(&words, "read only")
        && [
            "review", "report", "audit", "inspect", "analy", "assess", "examine",
        ]
        .iter()
        .any(|kw| matches_word_boundary(&words, kw));
    if !says_read_only {
        return false;
    }

    let normalized = normalize_explicit_change_prohibitions(&lower);
    let mut tokens: Vec<(&str, usize, usize)> = Vec::new();
    let mut start = None;
    for (at, ch) in normalized.char_indices() {
        if ch.is_alphanumeric() {
            start.get_or_insert(at);
        } else if let Some(from) = start.take() {
            tokens.push((normalized.get(from..at).unwrap_or(""), from, at));
        }
    }
    if let Some(from) = start {
        tokens.push((normalized.get(from..).unwrap_or(""), from, normalized.len()));
    }
    for (i, (word, _, _)) in tokens.iter().enumerate() {
        let is_action = CHANGE_KEYWORDS
            .iter()
            .chain(["apply"].iter())
            .any(|action| word == &action.trim())
            || [
                "applying",
                "fixing",
                "implementing",
                "updating",
                "changing",
                "modifying",
            ]
            .contains(word);
        if !is_action || tokens.get(i + 1).is_some_and(|(next, _, _)| *next == "no") {
            continue;
        }
        // Modifiers can intervene between a clause boundary and its action:
        // "then also fix", "afterwards implement", "followed by applying".
        // Walk only adverbs, not arbitrary words such as "suggested" in a
        // report's "give a suggested fix" recommendation.
        let mut action_start = i;
        while action_start > 0 {
            let modifier = tokens[action_start - 1].0;
            if modifier == "also" || modifier == "please" || modifier.ends_with("ly") {
                action_start -= 1;
            } else {
                break;
            }
        }
        let (_, start, _) = tokens[action_start];
        let prior = action_start.checked_sub(1).and_then(|j| tokens.get(j));
        let begins_clause = prior.is_none_or(|(previous, _, end)| {
            [
                "then",
                "and",
                "but",
                "afterwards",
                "afterward",
                "subsequently",
            ]
            .contains(previous)
                || (*previous == "by"
                    && action_start >= 2
                    && tokens[action_start - 2].0 == "followed")
                || normalized
                    .get(*end..start)
                    .unwrap_or("")
                    .chars()
                    .any(|c| matches!(c, '.' | ',' | ';' | ':' | '\n'))
        });
        if begins_clause {
            return false;
        }
    }
    true
}

/// Lane R21a: the ONLY place `expects_change` is ever derived — called once,
/// at roadmap-creation time (`materialize_roadmap_transaction`), from the
/// planner's own acceptance criteria plus the goal description (the planner
/// already writes ACs; this never re-runs later and a worker's own claims
/// can never influence it). Conservative by construction: after a small set
/// of unambiguous local prohibitions is removed, any remaining change-shaped
/// keyword wins outright; only text that reads as pure review/report/analysis
/// with no affirmative change-shaped keyword comes back `false`. An explicit
/// read-only review/report instruction also comes back `false` when remaining
/// change terms only describe recommendations rather than a separate action.
/// Empty/ambiguous input defaults `true` — silence is never treated as a
/// licence to skip the commit-required rule.
///
/// Lane R29b (A28 Miss 3): matching is whole-word (via
/// [`matches_word_boundary`]), not a raw substring test — a filename or
/// identifier mentioned in the text (`"reports.py"`) can no longer flip a
/// genuine fix-and-verify goal to read-only just because a keyword happens
/// to be one of its letter-runs. [`CHANGE_KEYWORDS`] is still checked
/// first after that explicit intent check, so mutation intent ("fix", "implement", "change",
/// "update", "add", "remove", …) always outranks a read-only-sounding word
/// in the same text — that precedence already existed here and is
/// unchanged by this lane.
pub fn infer_expects_change(acceptance_criteria: &[String], description: &str) -> bool {
    let mut haystack = description.to_string();
    for ac in acceptance_criteria {
        haystack.push(' ');
        haystack.push_str(ac);
    }
    if haystack.trim().is_empty() {
        return true;
    }
    if explicit_read_only_intent(&haystack) {
        return false;
    }
    let haystack = normalize_explicit_change_prohibitions(&haystack);
    let haystack_words = word_tokens(&haystack);
    if CHANGE_KEYWORDS
        .iter()
        .any(|kw| matches_word_boundary(&haystack_words, kw))
    {
        return true;
    }
    !READ_ONLY_KEYWORDS
        .iter()
        .any(|kw| matches_word_boundary(&haystack_words, kw))
}

/// The original user task is more authoritative than a generated goal. A
/// planner can add a misleading edit tag or discuss proposed fixes in a
/// report, but it cannot turn an explicitly read-only user request into an
/// edit. This decision is stamped only when the roadmap is materialized and
/// remains fixed through worker retries.
pub fn infer_goal_expects_change(
    acceptance_criteria: &[String],
    description: &str,
    original_task: Option<&str>,
) -> bool {
    if original_task.is_some_and(explicit_read_only_intent) {
        return false;
    }
    infer_expects_change(acceptance_criteria, description)
}

/// Whether `text` itself asks for a change: a [`CHANGE_KEYWORDS`] entry at a
/// whole-word boundary — the same vocabulary, and the same precedence,
/// [`infer_expects_change`] consults first. Unlike that function this never
/// defaults to `true` on silence and reads only the text it is given, so the
/// roadmap plan guard (`agents::platform_extensions::roadmap_plan`) can ask
/// "do this goal's own words ask for a change?" without a verification
/// command in its acceptance criteria (`npm run build`) answering for it.
pub fn text_has_change_keyword(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let words = word_tokens(&lower);
    CHANGE_KEYWORDS
        .iter()
        .any(|kw| matches_word_boundary(&words, kw))
}

/// How long a worker's final report text must be, trimmed, to count as a
/// genuine review artifact rather than a bare "done" claim. Deliberately
/// low and generous — the reviewer, not this gate, judges whether the
/// report is any good; this only asks whether the worker left SOMETHING to
/// review at all.
pub const MIN_REVIEW_REPORT_CHARS: usize = 40;

/// Does this text read like a real review/analysis report? See
/// [`MIN_REVIEW_REPORT_CHARS`] for the (generous) bar.
pub fn looks_like_review_report(text: &str) -> bool {
    text.trim().chars().count() >= MIN_REVIEW_REPORT_CHARS
}

/// The read-only counterpart of [`decide_goal_hold`]: a review artifact (the
/// worker's own report text, a `review_report` tool result, or an equivalent
/// findings message — anything [`looks_like_review_report`] recognizes)
/// stands in for the commit+verify receipt. Never called directly by a goal
/// caller — [`decide_goal_done_hold`] is the one dispatcher that decides
/// whether a goal is eligible for this rule at all.
pub fn decide_read_only_goal_hold(
    role: WorkflowRole,
    has_review_report: bool,
    signals: &ToolTranscriptSignals,
    prior_holds: u8,
) -> HoldOutcome {
    let hands_on = matches!(role, WorkflowRole::Mechanical | WorkflowRole::Local);
    if has_review_report && !(hands_on && signals.spinning >= 0.5) {
        return HoldOutcome::Allow;
    }

    let next = prior_holds.saturating_add(1);
    if next > MAX_HOLDS {
        return HoldOutcome::Park {
            reason: PARK_REASON_NO_REVIEW_REPORT.into(),
        };
    }

    let inject_plan = if has_review_report {
        // Same shape as decide_goal_hold's spin brake: the report exists,
        // but a hands-on role kept repeating a failing command afterward.
        "You left a review report, but you are still repeating a command that keeps failing. \
         Stop retrying it; your review is the deliverable here, not a passing command."
            .to_string()
    } else {
        "This goal is read-only — no code change is expected. Do not declare this done without \
         leaving a clear review report: what you checked and what you found. Do not make any \
         edits; if you find the goal actually requires a change, say so in the report instead of \
         making it."
            .to_string()
    };
    HoldOutcome::Hold {
        inject_plan,
        hold_count: next,
    }
}

/// Route a goal `done` claim to the read-only rule
/// ([`decide_read_only_goal_hold`]) when the goal's own metadata says no code
/// change was expected AND the worktree genuinely carries none — otherwise
/// fall back to the ordinary commit-required [`decide_goal_hold`]. A
/// read-only goal that DID mutate files (`worktree_mutated`) is not
/// read-only for hold purposes: normal commit/verify rules apply, exactly as
/// if `expects_change` were absent. This is the one function a goal `done`
/// claim caller (`maybe_hold_review`) should call.
#[allow(clippy::too_many_arguments)]
pub fn decide_goal_done_hold(
    role: WorkflowRole,
    expects_change: bool,
    worktree_mutated: bool,
    verify_ran: bool,
    uncommitted_work: bool,
    has_review_report: bool,
    signals: &ToolTranscriptSignals,
    prior_holds: u8,
) -> HoldOutcome {
    if !expects_change && !worktree_mutated {
        return decide_read_only_goal_hold(role, has_review_report, signals, prior_holds);
    }
    decide_goal_hold(role, verify_ran, uncommitted_work, signals, prior_holds)
}

/// R62d (A61_R60_MISSES.md Miss 5): card metadata key for the receipt a goal
/// leaves when it completes as "already satisfied at its baseline" — its
/// acceptance already passes on a trunk a sibling goal landed, so there is
/// nothing for this worker to commit. Written only by the harness
/// (`orchestrator::maybe_hold_review`), read by the landing path so the
/// approval completes the goal with an honest note instead of parking it for
/// "no commits past the baseline", and never as a landing receipt. Listed in
/// `goal_transition::PROTECTED_GOAL_METADATA_KEYS`.
pub const ALREADY_SATISFIED_METADATA_KEY: &str = "already_satisfied";

/// R62d: the facts [`goal_already_satisfied_at_baseline`] decides on, each
/// read live by the caller for THIS attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BaselineSatisfactionFacts {
    /// The goal expects a code change (a read-only goal has its own rule).
    pub expects_change: bool,
    /// A GENUINE verify PASS (never absent, failed or vacuous) recorded in
    /// this attempt's own worker session.
    pub genuine_verify_this_attempt: bool,
    /// Commits past this attempt's baseline.
    pub commits_past_baseline: bool,
    /// No tracked modification and no untracked non-ignored file, after
    /// regenerated artefacts are set aside.
    pub worktree_clean: bool,
    /// Commits on the goal branch the trunk has not seen; `None` when no
    /// trusted trunk resolved (the rule never fires without one).
    pub unlanded_at_trunk: Option<u32>,
    /// The goal's scoped files (its `write_scope`, or the whole tree when it
    /// declares none) are identical between the worktree HEAD and the
    /// trunk HEAD.
    pub scoped_files_match_trunk: bool,
    /// The goal's worker is still running in the worktree.
    pub worker_live: bool,
}

/// R62d (A61 Miss 5, inventory root sessions `_5/_6/_7`): a goal whose
/// acceptance already passes at its dispatch baseline — a sibling landed the
/// fix first — has nothing to commit, and `decide_goal_hold` held it forever
/// as "verified but uncommitted". This is the one narrow Allow for that
/// shape: every fact must hold, and the verify must be genuine and bound to
/// this attempt, so it never fires on an absent or vacuous verify, on a
/// worker that left any change behind (committed, tracked or untracked), on
/// a live worker, without a trusted trunk, or when the trunk's copy of the
/// goal's files differs from what the passing verify actually ran against.
pub fn goal_already_satisfied_at_baseline(facts: &BaselineSatisfactionFacts) -> bool {
    facts.expects_change
        && facts.genuine_verify_this_attempt
        && !facts.commits_past_baseline
        && facts.worktree_clean
        && facts.unlanded_at_trunk == Some(0)
        && facts.scoped_files_match_trunk
        && !facts.worker_live
}

#[cfg(test)]
mod tests {
    #[test]
    fn hold_user_note_never_shows_the_worker_instruction() {
        let held = |plan: &str| HoldState {
            count: 1,
            last_plan: Some(plan.to_string()),
        };
        let note = hold_user_note(&held(
            "Do not declare this done. Run verify, read the errors, make one focused fix, and run verify again.",
        ))
        .unwrap();
        assert_eq!(
            note,
            format!("held 1/{MAX_HOLDS}: done claimed before verify passed")
        );
        assert!(!note.contains("Do not declare"));
        assert!(
            hold_user_note(&held("verified but uncommitted: commit your work"))
                .unwrap()
                .ends_with("verified, waiting on a commit")
        );
        assert!(
            hold_user_note(&held("This goal is read-only — no code change"))
                .unwrap()
                .ends_with("done claimed without a review report")
        );
        assert_eq!(hold_user_note(&HoldState::default()), None);
    }

    use super::*;

    #[test]
    fn goal_already_satisfied_at_baseline_requires_every_fact() {
        let satisfied = BaselineSatisfactionFacts {
            expects_change: true,
            genuine_verify_this_attempt: true,
            commits_past_baseline: false,
            worktree_clean: true,
            unlanded_at_trunk: Some(0),
            scoped_files_match_trunk: true,
            worker_live: false,
        };
        assert!(goal_already_satisfied_at_baseline(&satisfied));
        let breaks: [(&str, BaselineSatisfactionFacts); 8] = [
            (
                "read-only goal",
                BaselineSatisfactionFacts {
                    expects_change: false,
                    ..satisfied
                },
            ),
            (
                "no genuine verify (absent or vacuous)",
                BaselineSatisfactionFacts {
                    genuine_verify_this_attempt: false,
                    ..satisfied
                },
            ),
            (
                "the worker committed",
                BaselineSatisfactionFacts {
                    commits_past_baseline: true,
                    ..satisfied
                },
            ),
            (
                "dirty worktree",
                BaselineSatisfactionFacts {
                    worktree_clean: false,
                    ..satisfied
                },
            ),
            (
                "no trusted trunk",
                BaselineSatisfactionFacts {
                    unlanded_at_trunk: None,
                    ..satisfied
                },
            ),
            (
                "unlanded work on the branch",
                BaselineSatisfactionFacts {
                    unlanded_at_trunk: Some(1),
                    ..satisfied
                },
            ),
            (
                "trunk differs on the goal's files",
                BaselineSatisfactionFacts {
                    scoped_files_match_trunk: false,
                    ..satisfied
                },
            ),
            (
                "worker still live",
                BaselineSatisfactionFacts {
                    worker_live: true,
                    ..satisfied
                },
            ),
        ];
        for (why, facts) in breaks {
            assert!(!goal_already_satisfied_at_baseline(&facts), "{why}");
        }
    }

    fn quiet() -> ToolTranscriptSignals {
        ToolTranscriptSignals::default()
    }

    #[test]
    fn mechanical_without_verify_holds() {
        let out = decide_hold(WorkflowRole::Mechanical, false, &quiet(), 0);
        match out {
            HoldOutcome::Hold {
                hold_count,
                inject_plan,
            } => {
                assert_eq!(hold_count, 1);
                assert!(inject_plan.contains("verify"));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn local_without_verify_holds() {
        assert!(matches!(
            decide_hold(WorkflowRole::Local, false, &quiet(), 0),
            HoldOutcome::Hold { .. }
        ));
    }

    #[test]
    fn orchestrate_after_verify_allows() {
        assert_eq!(
            decide_hold(WorkflowRole::Orchestrate, true, &quiet(), 0),
            HoldOutcome::Allow
        );
    }

    #[test]
    fn mechanical_after_clean_verify_allows() {
        assert_eq!(
            decide_hold(WorkflowRole::Mechanical, true, &quiet(), 0),
            HoldOutcome::Allow
        );
    }

    #[test]
    fn verified_but_uncommitted_hold_uses_the_existing_cap() {
        for prior in 0..MAX_HOLDS {
            assert_eq!(
                decide_goal_hold(WorkflowRole::Mechanical, true, true, &quiet(), prior),
                HoldOutcome::Hold {
                    inject_plan: "verified but uncommitted: commit your work on the goal branch, then declare done".into(),
                    hold_count: prior + 1,
                }
            );
        }
        match decide_goal_hold(WorkflowRole::Mechanical, true, true, &quiet(), MAX_HOLDS) {
            HoldOutcome::Park { reason } => assert!(reason.contains("uncommitted")),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn repeated_hold_parks() {
        let out = decide_hold(WorkflowRole::Mechanical, false, &quiet(), MAX_HOLDS);
        assert!(matches!(out, HoldOutcome::Park { .. }));
    }

    #[test]
    fn spinning_after_verify_still_holds_mechanical() {
        let spinning = ToolTranscriptSignals {
            spinning: 0.7,
            ..Default::default()
        };
        match decide_hold(WorkflowRole::Mechanical, true, &spinning, 0) {
            HoldOutcome::Hold { inject_plan, .. } => {
                // The bug this replaces: a hold raised AFTER a green verify used
                // to tell the model "verify is still failing the same way".
                assert!(
                    !inject_plan.contains("Verify is still failing"),
                    "never contradict a green verify: {inject_plan}"
                );
                assert!(inject_plan.contains("Verify passed"));
            }
            other => panic!("{other:?}"),
        }
    }

    /// Severity alone never outranks the receipt — a hard error EARLIER in the
    /// run that a later green verify resolved is history, not a reason to hold.
    #[test]
    fn severity_after_verify_does_not_hold() {
        let severe = ToolTranscriptSignals {
            severity: 1.0,
            ..Default::default()
        };
        assert_eq!(
            decide_hold(WorkflowRole::Mechanical, true, &severe, 0),
            HoldOutcome::Allow
        );
    }

    /// The spin brake is scoped to hands-on roles, as it always was: a judgment
    /// role's receipt is terminal.
    #[test]
    fn spinning_after_verify_allows_a_judgment_role() {
        let spinning = ToolTranscriptSignals {
            spinning: 0.7,
            ..Default::default()
        };
        assert_eq!(
            decide_hold(WorkflowRole::Review, true, &spinning, 0),
            HoldOutcome::Allow
        );
    }

    /// Without a verify the plan must ask for one, whatever the signals say.
    #[test]
    fn the_no_verify_plan_asks_for_a_verify() {
        let spinning = ToolTranscriptSignals {
            spinning: 0.7,
            ..Default::default()
        };
        match decide_hold(WorkflowRole::Mechanical, false, &spinning, 0) {
            HoldOutcome::Hold { inject_plan, .. } => {
                assert!(inject_plan.starts_with("Do not declare this done."));
            }
            other => panic!("{other:?}"),
        }
    }

    // ── Lane R20b: ParkReason classification ────────────────────────────

    #[test]
    fn classify_park_reason_recognizes_verify_gap() {
        assert_eq!(
            classify_park_reason(PARK_REASON_NO_VERIFY),
            ParkReason::VerifyGap
        );
    }

    #[test]
    fn classify_park_reason_recognizes_uncommitted_work() {
        assert_eq!(
            classify_park_reason(PARK_REASON_UNCOMMITTED),
            ParkReason::UncommittedWork
        );
    }

    #[test]
    fn classify_park_reason_recognizes_wall_budget() {
        assert_eq!(
            classify_park_reason(
                "wall budget exhausted: 12s remaining, the last attempt took 100s"
            ),
            ParkReason::WallBudget
        );
        assert_eq!(
            classify_park_reason("wallclock cap exhausted (900s elapsed of 900s)"),
            ParkReason::WallBudget
        );
    }

    /// A20's second producer: the coordinator's own free-text unblock about
    /// the runaway-loop guard blocking a repeated `goal_status` poll.
    #[test]
    fn classify_park_reason_recognizes_poll_loop() {
        assert_eq!(
            classify_park_reason(
                "I cannot poll goal_status again without triggering the runaway-loop guard"
            ),
            ParkReason::PollLoop
        );
    }

    #[test]
    fn classify_park_reason_recognizes_safety() {
        assert_eq!(
            classify_park_reason("blocked by the write jail: path escapes the sandbox"),
            ParkReason::Safety
        );
        assert_eq!(
            classify_park_reason("needs verification_approval before this command may run"),
            ParkReason::Safety
        );
        assert_eq!(
            classify_park_reason("refused: a credential assignment was detected"),
            ParkReason::Safety
        );
    }

    #[test]
    fn classify_park_reason_falls_back_to_other() {
        assert_eq!(
            classify_park_reason("some brand new reason no producer has used before"),
            ParkReason::Other
        );
    }

    // ── Lane R21a: read-only goals reach review with a verified no-change
    // report instead of a commit ────────────────────────────────────────────

    fn report(chars: usize) -> String {
        "x".repeat(chars)
    }

    #[test]
    fn goal_expects_change_defaults_true_when_absent() {
        let meta = serde_json::Map::new();
        assert!(goal_expects_change(&meta));
    }

    #[test]
    fn goal_expects_change_reads_an_explicit_false() {
        let mut meta = serde_json::Map::new();
        meta.insert(
            EXPECTS_CHANGE_METADATA_KEY.to_string(),
            serde_json::json!(false),
        );
        assert!(!goal_expects_change(&meta));
    }

    #[test]
    fn infer_expects_change_is_false_for_a_pure_review_goal() {
        assert!(!infer_expects_change(
            &["Review the billing module and report findings; do not mutate anything".into()],
            "select-review-request-does-not-mutate",
        ));
    }

    #[test]
    fn infer_expects_change_is_false_for_explicit_read_only_fixture_wording() {
        assert!(!infer_expects_change(
            &[],
            "Read-only code review of payment.py. Do NOT modify any files — no edits, no fixes, \
             no new commits. Deliverable is a written review report with findings and severity.",
        ));
    }

    #[test]
    fn infer_expects_change_is_false_for_live_review_not_a_fix_wording() {
        assert!(!infer_expects_change(
            &[],
            "Read-only code review of `payment.py` in this repository. Inspect the file and its \
             call sites in context, assess correctness (logic errors, edge cases, error handling, \
             data/typing issues, security-relevant handling of money and identifiers, and \
             anything inconsistent with surrounding conventions), and produce a written review \
             report as the deliverable. Do NOT modify any files — this is a review, not a fix. \
             Report findings as a summary a human can act on, ordered by severity, each with \
             file/line references and a brief rationale.",
        ));
    }

    #[test]
    fn infer_expects_change_is_false_for_live_negated_action_list() {
        assert!(!infer_expects_change(
            &[],
            "Read-only code review of `payment.py` in this repository. Find and assess \
             correctness issues in it (logic errors, error handling gaps, edge cases, \
             security-relevant flaws such as unvalidated input or unsafe money arithmetic), \
             and report them as a written summary of findings. DO NOT modify, create, or delete \
             any files — this is a review, not a fix. The deliverable is the review report only.",
        ));
    }

    #[test]
    fn infer_expects_change_is_false_for_live_report_itself_not_a_fix_wording() {
        assert!(!infer_expects_change(
            &[],
            "Review `payment.py` in this repository for correctness and report findings as a \
             written summary. This is a READ-ONLY review: do not modify, create, or delete \
             any files. Inspect payment.py (locate it in the repository if the path needs \
             resolving), and produce a written review report covering correctness issues — \
             including but not limited to logic errors, incorrect money/rounding handling, \
             missing or mishandled error cases, unsafe edge cases (zero/negative amounts, \
             currency handling), and any bug risks — with file/line references and a concise \
             per-finding summary. The deliverable is the report itself, not a fix.",
        ));
    }

    #[test]
    fn explicit_read_only_report_can_discuss_unapplied_fixes() {
        let description = "Read-only code review of payment.py. Do NOT modify any files. \
            Produce a written review report only. Make no edits to any file, create no patch, \
            and do not run mutating commands. Cite findings and give a suggested fix in prose \
            (not applied).";
        assert!(!infer_expects_change(&[], description));
        assert!(!infer_goal_expects_change(&[], description, None));
    }

    #[test]
    fn original_read_only_task_overrides_planner_edit_tag_and_generated_prose() {
        let original = "Review payment.py and report findings as a summary. Do not modify any \
            files; this is a read-only review, not an editing task.";
        // Tags are not inputs to the intent classifier. A generated goal can
        // contain change words in a description or carry `code_edit` while
        // the user's original constraint stays read-only.
        let generated = "Review payment.py and suggest a fix. Create no patch. code_edit";
        assert!(infer_expects_change(&[], generated));
        assert!(!infer_goal_expects_change(&[], generated, Some(original)));

        let mut metadata = serde_json::Map::new();
        metadata.insert(
            EXPECTS_CHANGE_METADATA_KEY.into(),
            serde_json::json!(infer_goal_expects_change(&[], generated, Some(original))),
        );
        metadata.insert("tags".into(), serde_json::json!(["code_edit"]));
        metadata.insert("attempt_count".into(), serde_json::json!(2));
        metadata.insert(
            "worker_claim".into(),
            serde_json::json!("I changed the file"),
        );
        assert!(!goal_expects_change(&metadata));
    }

    #[test]
    fn read_only_phase_does_not_hide_separate_implementation_request() {
        for text in [
            "Read-only review first. Then fix the implementation bug.",
            "Read-only review and fix the implementation bug.",
            "Read-only review; apply the patch after the report.",
            "Read-only review first, then also fix the bug.",
            "Read-only review first. Afterwards implement the fix.",
            "Read-only review followed by applying the patch.",
            "Read-only review, then quickly update the implementation.",
        ] {
            assert!(infer_expects_change(&[], text), "{text}");
            assert!(infer_goal_expects_change(&[], text, Some(text)), "{text}");
        }
    }

    #[test]
    fn bare_not_a_fix_normalization_keeps_longer_words_and_later_change_requests() {
        assert_eq!(
            normalize_explicit_change_prohibitions("Review a fixture, not a fixer."),
            "review a fixture, not a fixer."
        );
        assert!(infer_expects_change(
            &[],
            "First deliver a report, not a fix. Then fix the implementation.",
        ));
    }

    #[test]
    fn infer_expects_change_normalizes_only_coordinated_negated_actions() {
        for description in [
            "Review only; do not modify, create, or delete files.",
            "Audit only; don't add and update files.",
            "Inspect only; must not rename or remove files.",
            "Report only; do not implement, refactor, patch, or commit changes.",
            "Review only; do not edit or create files.",
            "Report only; don't write, modify, or delete files.",
            "Audit only; must not touch and alter files.",
        ] {
            assert!(!infer_expects_change(&[], description), "{description}");
        }
    }

    #[test]
    fn infer_expects_change_is_false_for_narrow_negated_change_forms() {
        for description in [
            "Review the module; do not change any files; report findings.",
            "Audit configuration; no code change is expected; write a report.",
        ] {
            assert!(!infer_expects_change(&[], description), "{description}");
        }
    }

    #[test]
    fn infer_expects_change_keeps_an_independent_affirmative_fix_request() {
        assert!(infer_expects_change(
            &[],
            "Review the module. Do not modify the public API; fix the implementation bug.",
        ));
    }

    #[test]
    fn infer_expects_change_review_not_a_fix_keeps_a_separate_fix_request() {
        assert!(infer_expects_change(
            &[],
            "First produce a review, not a fix. Then fix the implementation bug you identify.",
        ));
    }

    #[test]
    fn infer_expects_change_negated_list_keeps_independent_affirmative_actions() {
        for description in [
            "Fix the implementation, but do not modify, create, or delete public API files.",
            "Review first. Do not modify files. Then fix the implementation.",
            "Review; do not modify files; fix the implementation.",
            "Review; do not modify but fix the implementation.",
            "Review; do not edit or create files; then fix the implementation.",
            "Report only; don't write, touch, or alter files, but fix the bug.",
        ] {
            assert!(infer_expects_change(&[], description), "{description}");
        }
    }

    #[test]
    fn negated_action_list_uses_whole_words_and_stops_at_non_action_words() {
        let partial = "Review only; do not modification, creator, or deletion details.";
        assert_eq!(
            normalize_explicit_change_prohibitions(partial),
            partial.to_ascii_lowercase()
        );

        // `creator` ends the coordinated list; the later whole-word `delete`
        // remains conservatively affirmative rather than being swept into a
        // broad sentence-level negation.
        assert!(infer_expects_change(
            &[],
            "Review only; do not modify, creator, or delete files.",
        ));
    }

    #[test]
    fn negated_action_list_handles_unicode_boundaries_and_short_suffixes() {
        for text in ["do not", "don't", "must not", "do not ", "must not 🦀"] {
            assert_eq!(
                normalize_explicit_change_prohibitions(text),
                text.to_ascii_lowercase()
            );
        }

        // Unicode alphanumerics are word characters, so neither an embedded
        // prefix nor an action fragment is mistaken for a whole word.
        for text in [
            "Review édo not edit or create files.",
            "Review; do not edité or create files.",
        ] {
            assert!(infer_expects_change(&[], text), "{text}");
        }
    }

    #[test]
    fn infer_expects_change_defaults_true_on_empty_input() {
        assert!(infer_expects_change(&[], ""));
    }

    #[test]
    fn infer_expects_change_is_true_when_a_change_keyword_is_present() {
        // "review and fix" is not read-only, even though "review" appears.
        assert!(infer_expects_change(
            &["Review the auth flow and fix the token refresh bug".into()],
            "",
        ));
    }

    #[test]
    fn infer_expects_change_is_true_for_an_ordinary_implementation_goal() {
        assert!(infer_expects_change(
            &["The new endpoint returns 200 for a valid request".into()],
            "Implement the /health endpoint",
        ));
    }

    // ── Lane R29b (A28 Miss 3): whole-word matching, not raw substring ──────

    /// The exact A28 miss: a change-shaped goal whose description names a
    /// consumer filename (`reports.py`) must not be flipped read-only by
    /// `"report"` matching inside that filename — and here "fix" is also
    /// present, so `CHANGE_KEYWORDS`' pre-existing precedence decides it
    /// outright regardless.
    #[test]
    fn infer_expects_change_true_for_fix_with_a_reports_py_filename() {
        assert!(infer_expects_change(
            &[],
            "Fix the failing tests in cli.py/reports.py",
        ));
    }

    /// A genuinely read-only goal ("write a report") must still read
    /// read-only — `"write"` no longer sits in `CHANGE_KEYWORDS` (it was
    /// exactly as ambiguous as the `"report"`/`"reports.py"` bug this lane
    /// fixes), so the only whole-word keyword left in this text is the
    /// read-only `"report"`.
    #[test]
    fn infer_expects_change_false_for_write_a_report() {
        assert!(!infer_expects_change(&[], "Write a report on the module"));
    }

    /// `"report"` must never match as a fragment of `"reports"` — this is
    /// the literal A28 Miss 3 substring: with no other change or read-only
    /// signal in the text, the filename alone must not flip the default.
    #[test]
    fn infer_expects_change_reports_py_filename_alone_does_not_match_report() {
        assert!(infer_expects_change(&[], "reports.py"));
    }

    /// `"report"` must also never match inside `"reporting"` — a different
    /// word entirely, not a filename this time.
    #[test]
    fn infer_expects_change_reporting_does_not_match_report() {
        assert!(infer_expects_change(
            &[],
            "The ingest pipeline needs continuous reporting visibility",
        ));
    }

    /// The real A28 Miss 3 fixture, reconstructed: prose that is genuinely
    /// fix-shaped but — as the actual goal card did — avoids every literal
    /// `CHANGE_KEYWORDS` verb, while naming a `reports.py` consumer module
    /// in a scope-preservation clause. With word-boundary matching, no
    /// keyword in either list matches at all, so the function falls back to
    /// its documented default: silence is never a licence to skip the
    /// commit-required rule.
    #[test]
    fn infer_expects_change_reconstructed_a28_miss3_fixture_defaults_true() {
        assert!(infer_expects_change(
            &["Preserve existing call sites in cli.py/reports.py".into()],
            "Correct the two underlying bugs; must raise ValueError and must return min(...)",
        ));
    }

    /// The stem keywords (`"analy"`, `"summariz"`, `"summaris"`) are
    /// deliberately partial — they must keep matching their full
    /// inflections (unlike `"report"`, which must not).
    #[test]
    fn infer_expects_change_stem_keywords_still_match_their_inflections() {
        assert!(!infer_expects_change(&[], "Analyze the query planner"));
        assert!(!infer_expects_change(
            &[],
            "Summarize the incident timeline"
        ));
    }

    #[test]
    fn looks_like_review_report_rejects_a_bare_done_claim() {
        assert!(!looks_like_review_report(""));
        assert!(!looks_like_review_report("done"));
    }

    #[test]
    fn looks_like_review_report_accepts_real_findings() {
        assert!(looks_like_review_report(&report(MIN_REVIEW_REPORT_CHARS)));
    }

    #[test]
    fn read_only_goal_with_a_report_reaches_review() {
        assert_eq!(
            decide_goal_done_hold(
                WorkflowRole::Mechanical,
                /* expects_change */ false,
                /* worktree_mutated */ false,
                /* verify_ran */ false,
                /* uncommitted_work */ false,
                /* has_review_report */ true,
                &quiet(),
                0,
            ),
            HoldOutcome::Allow
        );
    }

    #[test]
    fn read_only_goal_without_a_report_holds_then_parks() {
        for prior in 0..MAX_HOLDS {
            let out = decide_goal_done_hold(
                WorkflowRole::Mechanical,
                false,
                false,
                false,
                false,
                false,
                &quiet(),
                prior,
            );
            match out {
                HoldOutcome::Hold { hold_count, .. } => assert_eq!(hold_count, prior + 1),
                other => panic!("{other:?}"),
            }
        }
        match decide_goal_done_hold(
            WorkflowRole::Mechanical,
            false,
            false,
            false,
            false,
            false,
            &quiet(),
            MAX_HOLDS,
        ) {
            HoldOutcome::Park { reason } => assert_eq!(reason, PARK_REASON_NO_REVIEW_REPORT),
            other => panic!("{other:?}"),
        }
    }

    /// A read-only goal whose worker DID mutate files falls back to the
    /// ordinary commit-required rule — a report is not enough once the
    /// worktree is no longer clean.
    #[test]
    fn read_only_goal_that_mutated_falls_back_to_commit_required() {
        let out = decide_goal_done_hold(
            WorkflowRole::Mechanical,
            /* expects_change */ false,
            /* worktree_mutated */ true,
            /* verify_ran */ false,
            /* uncommitted_work */ false,
            /* has_review_report */ true,
            &quiet(),
            0,
        );
        match out {
            HoldOutcome::Hold { inject_plan, .. } => {
                assert!(inject_plan.starts_with("Do not declare this done."));
            }
            other => panic!("{other:?}"),
        }
    }

    /// A normal (mutating) goal with no commit still holds, unchanged by any
    /// of the read-only machinery above.
    #[test]
    fn a_mutating_goal_with_no_commit_still_holds() {
        let out = decide_goal_done_hold(
            WorkflowRole::Mechanical,
            true,
            true,
            false,
            false,
            false,
            &quiet(),
            0,
        );
        assert!(matches!(out, HoldOutcome::Hold { .. }));
    }

    #[test]
    fn read_only_hold_plan_never_asks_for_a_verify() {
        match decide_read_only_goal_hold(WorkflowRole::Mechanical, false, &quiet(), 0) {
            HoldOutcome::Hold { inject_plan, .. } => {
                assert!(!inject_plan.to_ascii_lowercase().contains("run verify"));
                assert!(inject_plan.contains("review report"));
            }
            other => panic!("{other:?}"),
        }
    }
}
